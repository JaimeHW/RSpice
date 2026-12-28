//! DC Analysis - operating point and sweep
//!
//! This module provides DC analysis functions:
//! - Operating point (DC OP) calculation
//! - DC sweep for I-V curve generation

use super::core::{DcOpStartup, StartupVoltageHints};
use super::{Engine, SimulationError};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::circuit::DcVoltageDrops;
use crate::netlist::OutputAnalysisKind;
use crate::resource::{ResourceKind, ResourceLimitError};
use crate::solver::{SimulationResult, StaticMatrix};
use crate::{CircuitData, Netlist, Value};

mod parameter_sweep;
mod result;
mod saved;
pub use result::{DcSweepAxis, DcSweepResult};
use saved::{ResistorFields, SavedLayout};

/// Validated but unsolved DC state. Its owner retains the matching engine and
/// netlist. Consuming the state transfers the original allocation to the solver.
pub(crate) struct PreparedDcCircuit(Box<CircuitData>);

impl PreparedDcCircuit {
    pub(crate) fn build(
        engine: &Engine,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        let circuit = {
            let resolved = engine.resolved_for_netlist(netlist);
            let circuit = resolved.build_dc_mode_circuit_with_abort(netlist, abort)?;
            // Preflight also proves that the elaborated matrix can be built.
            super::BuiltTopology::of(&resolved, &circuit)?;
            Box::new(circuit)
        };
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Ok(Self(circuit))
    }

    pub(crate) fn solve(
        self,
        engine: &Engine,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        engine
            .solved_dc_op_with_startup_and_lifecycle_report_and_abort(
                netlist,
                DcOpStartup::Automatic { use_hints: true },
                None,
                None,
                Some(self.0),
                abort,
            )
            .map(|state| (state.result, state.report))
            .map_err(SimulationError::into_exhausted_circuit_error)
    }
}

const DC_SWEEP_CONTINUATION_MAX_SUBDIVISIONS: usize = 128;
const DC_SWEEP_RESULT_PREALLOC_LIMIT: usize = 4096;

/// One converged bias and the sub-ULP differences still visible to its
/// branch equations. Both belong to this exact set of source values.
#[derive(Clone, Copy)]
pub(in crate::engine) struct DcObservation<'a> {
    pub solution: &'a [Value],
    pub drops: &'a DcVoltageDrops,
}

/// Work run against a converged operating point before it is accepted: the
/// resolved engine, the circuit and matrix that solved it, and the complete
/// solution with its resolved voltage drops. It must leave the circuit's
/// operating-point state as it found it.
pub(in crate::engine) type DcOperatingPointLinearization<'a> =
    &'a mut dyn FnMut(
        &Engine,
        &mut CircuitData,
        &mut StaticMatrix,
        DcObservation<'_>,
    ) -> Result<(), SimulationError>;

/// A converged DC sweep point as a [`DcSweepLinearization`] is shown it: the
/// resolved engine and the deck that solved it, and whether that deck may
/// differ from the last one shown in more than the sources `moved` names.
/// Every point solved from a deck read for it may (a temperature, replayed
/// parameter or `RESTART=YES` point), as may the first point of each sweep.
/// Every later point of a source sweep continues the previous point's
/// circuit with only the swept source's value moved, a value the deck does
/// not carry; every later point of a parameter sweep whose parameter reaches
/// only root voltage sources is the first point's deck with those sources
/// read again at the point's value.
pub(in crate::engine) struct DcSweepPoint<'a> {
    pub engine: &'a Engine,
    pub deck: &'a Netlist,
    pub drops: &'a DcVoltageDrops,
    pub rebuilt: bool,
    /// The root sources this point's deck reads at its own value, where the
    /// last rebuilt deck read them at that deck's; empty for a rebuilt point.
    pub moved: &'a [String],
}

/// [`DcOperatingPointLinearization`] for each converged point of a DC sweep,
/// run before the point is accepted. A point with no unknowns has nothing to
/// linearize and is not shown.
pub(in crate::engine) type DcSweepLinearization<'a, 'f> = &'a mut DcSweepLinearizer<'f>;

/// The function a [`DcSweepLinearization`] borrows.
pub(in crate::engine) type DcSweepLinearizer<'f> = dyn FnMut(
        DcSweepPoint<'_>,
        &mut CircuitData,
        &mut StaticMatrix,
        &[Value],
    ) -> Result<(), SimulationError>
    + 'f;

/// One converged operating point together with the solver state that produced
/// it.
pub(in crate::engine) struct DcOperatingPointState {
    pub result: SimulationResult,
    pub drops: DcVoltageDrops,
    pub report: crate::circuit::DeviceOpReport,
    /// The complete MNA solution, including the device-internal unknowns past
    /// the public branch range, in the exact layout
    /// [`DcOpStartup::PreviousSolution`] accepts.
    pub solution: Vec<Value>,
}

/// Enumerate the sweep points a `.DC` spec expands to.
///
/// Bounded by the engine's retained-value limit, so an unbounded or hostile
/// sweep specification fails here rather than during the run.
pub fn bounded_dc_sweep_points(
    engine: &Engine,
    spec: &crate::netlist::DcSweepSpec,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, SimulationError> {
    spec.points_bounded_with_abort(engine.config.resource_limits.max_result_values, abort)
        .map_err(|error| {
            error.fold(
                || SimulationError::Aborted,
                |requested, limit| {
                    ResourceLimitError {
                        resource: ResourceKind::ResultValues,
                        requested,
                        limit,
                    }
                    .into()
                },
                || SimulationError::Circuit(error.to_string()),
            )
        })
}

/// What one `.DC` sweep variable sets at each point.
#[derive(Debug, Clone)]
pub(crate) enum DcSweepVariable {
    /// `TEMP`/`TEMPER`: the circuit temperature in degrees Celsius.
    Temperature,
    /// A numeric design parameter, or the device parameter a swept name
    /// stands for.
    Parameter(String),
    /// An independent source's DC value.
    Source(String),
}

/// One accepted point from a DC sweep, including the solved node/branch result
/// and the per-device operating-point report cached at that bias.
#[derive(Debug, Clone)]
pub struct DcSweepPointResult {
    pub sweep_value: Value,
    pub result: SimulationResult,
    pub device_op_report: crate::circuit::DeviceOpReport,
}

/// Global lifecycle and accepted Verilog-A state for one flattened public DC
/// sweep.  A nested sweep owns one instance of this context across every
/// rebuilt outer circuit, so `initial_step("dc")` and `final_step("dc")`
/// describe the complete public grid instead of each implementation-owned
/// circuit lifetime.
struct DcSweepLifecycle<'a> {
    /// Resolved values of only the parameters this sweep's checks read.
    bindings: &'a mut [(String, Vec<Value>)],
    next_public_point: usize,
    total_public_points: usize,
    accepted_state: Option<crate::circuit::VerilogADcAcceptedStateCarrier>,
    sweep_value: Value,
    pending_finish: Option<crate::ModelFinish>,
    finished: bool,
    /// What the rebuilt-circuit points vary, as a re-initialization warning
    /// names it: the swept parameter, `TEMP`, or the outer source.
    sweep_label: String,
    /// `RESTART=YES`: every point is an independent operating point.
    restart: bool,
    /// What the points' held equilibria say about the converters (S5(c)).
    held_findings: super::held_findings::SweptFindings,
    /// What each point keeps when the sweep honours the deck's save list.
    kept: Option<DcSweepKept>,
    /// A rebuilt deck can cross a resistor's nodal/branch boundary. Count
    /// representations per build, not per point on a fixed-source sweep.
    builds: usize,
    resistor_branches: std::collections::BTreeMap<String, usize>,
}

/// A source outside a DC sweep's first source: its points and how its value
/// reaches each outer point's deck.
struct DcOuterLevel {
    variable: DcSweepVariable,
    points: Vec<Value>,
}

/// Indexed API callers always retain the complete node and branch vectors.
/// Only a flat export may renumber them to just the authored operands.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::engine) enum DcRetention {
    Full,
    IndexedSaves,
    Export,
}

/// What a DC sweep keeps of each point when it honours the deck's save list:
/// the operating-point observables (`I(R1)`, `P(R1)`, `R1:R`) and device
/// values (`@m1[gm]`) the list names.
struct DcSweepKept {
    export: bool,
    saves: crate::netlist::SaveSet,
}

impl DcSweepKept {
    /// What `netlist`'s save list keeps of each point, or `None` when every
    /// point keeps everything.
    fn of(netlist: &Netlist, retention: DcRetention) -> Option<Self> {
        (retention != DcRetention::Full
            && netlist.control_script.is_none()
            && !netlist.reads_every_signal_of(crate::netlist::OutputAnalysisKind::Dc, "dc"))
        .then(|| Self {
            export: retention == DcRetention::Export
                && netlist.bias_files.saves.is_empty()
                && netlist.measurements.is_empty(),
            saves: netlist.saves.clone(),
        })
    }

    fn keep(&self, point: &mut DcSweepPointResult) {
        point
            .result
            .retain_dc_observables(|name| saved::keeps_observable(&self.saves, name));
        let saved = super::transient::SavedDeviceOps::new(&self.saves);
        point.device_op_report = super::transient::SavedDeviceOps::keep(
            Some(&saved),
            std::mem::take(&mut point.device_op_report),
        );
    }
}

impl<'a> DcSweepLifecycle<'a> {
    fn new(
        total_public_points: usize,
        bindings: &'a mut [(String, Vec<Value>)],
    ) -> Result<Self, SimulationError> {
        if total_public_points == 0 {
            return Err(SimulationError::Circuit(
                "DC sweep lifecycle requires at least one public point".to_string(),
            ));
        }
        Ok(Self {
            next_public_point: 0,
            bindings,
            total_public_points,
            accepted_state: None,
            sweep_value: 0.0,
            pending_finish: None,
            finished: false,
            sweep_label: String::new(),
            kept: None,
            builds: 0,
            resistor_branches: Default::default(),
            restart: false,
            held_findings: super::held_findings::SweptFindings::default(),
        })
    }

    /// Start the discrete half of this point's circuit and give it the
    /// previous point's held equilibrium (S6, S8).
    ///
    /// A continued point's circuit is rebuilt, so its modules queued their
    /// analog initialization calls again; those were delivered at the sweep's
    /// first point and are discarded. The carried equilibrium is installed iff
    /// the rebuilt digital structure is the carried one; otherwise this point
    /// keeps the LRM §8.4.1 initialization it just ran, and says so.
    #[cfg(feature = "veriloga")]
    fn start_mixed_point(&self, circuit: &mut CircuitData) -> Result<(), SimulationError> {
        if self.next_public_point != 0 {
            circuit
                .discard_mixed_initial_analog_tasks()
                .map_err(SimulationError::Circuit)?;
        }
        circuit.start_mixed_digital_execution()?;
        if let Some(state) = &self.accepted_state
            && let Some(instance) = circuit
                .restore_mixed_dc_accepted_state(state)
                .map_err(SimulationError::Circuit)?
        {
            log::warn!(
                "[mixed.dc] {} = {} changes the digital elaboration of '{instance}'; discrete \
                 state re-initialized at this point",
                if self.sweep_label.is_empty() {
                    "the swept value"
                } else {
                    self.sweep_label.as_str()
                },
                self.sweep_value,
            );
        }
        Ok(())
    }

    fn flags(&self) -> Result<(bool, bool), SimulationError> {
        if self.next_public_point >= self.total_public_points {
            return Err(SimulationError::Circuit(format!(
                "DC sweep lifecycle overflow: point {} exceeds declared total {}",
                self.next_public_point, self.total_public_points
            )));
        }
        Ok((
            self.next_public_point == 0,
            self.pending_finish.is_some() || self.next_public_point + 1 == self.total_public_points,
        ))
    }

    fn restore_accepted_state(&self, circuit: &mut CircuitData) -> Result<(), SimulationError> {
        match (&self.accepted_state, self.next_public_point) {
            (Some(state), _) => circuit
                .restore_veriloga_dc_accepted_state(state)
                .map_err(SimulationError::Circuit),
            (None, 0) => Ok(()),
            (None, point) => Err(SimulationError::Circuit(format!(
                "DC sweep point {point} has no accepted Verilog-A predecessor state"
            ))),
        }
    }

    fn restore_rebuilt_point_start(
        &mut self,
        circuit: &mut CircuitData,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        self.builds += 1;
        for name in &circuit.resistor_branches.names {
            *self.resistor_branches.entry(name.clone()).or_default() += 1;
        }
        if self.next_public_point == 0 {
            Engine::deliver_initial_analog_tasks(circuit, abort)?;
        }
        self.restore_accepted_state(circuit)
    }

    fn accept_public_point(
        &mut self,
        netlist: &Netlist,
        circuit: &mut CircuitData,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        circuit
            .accept_veriloga_analysis_point()
            .map_err(SimulationError::Circuit)?;
        Engine::publish_pending_model_finish(abort, self.pending_finish.take())?;
        self.finished = Engine::deliver_accepted_analog_tasks(
            circuit,
            abort,
            crate::ModelFinishPoint::DcSweep {
                value: self.sweep_value,
            },
        )?;
        for (index, (name, values)) in self.bindings.iter_mut().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let value = netlist.params.get(name).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "DC parameter '{name}' has no numeric binding at point {}",
                    self.next_public_point + 1
                ))
            })?;
            if values.len() == values.capacity() {
                values.try_reserve(1).map_err(|error| {
                    SimulationError::reserve_failed(values, 1, "DC verification parameters", error)
                })?;
            }
            values.push(value);
        }
        self.next_public_point += 1;
        // What an earlier circuit carried was used when this one started.
        // `carry_accepted_state` captures the new state before this circuit
        // is given up.
        self.accepted_state = None;
        Ok(())
    }

    /// Capture what `circuit` accepted at the latest point, for the sweep's
    /// next circuit to start from. Call it once per circuit, after its last
    /// public point: nothing reads the capture while the circuit is still
    /// being swept.
    fn carry_accepted_state(&mut self, circuit: &CircuitData) -> Result<(), SimulationError> {
        self.accepted_state = if !self.finished && self.next_public_point < self.total_public_points
        {
            Some(
                circuit
                    .capture_veriloga_dc_accepted_state()
                    .map_err(SimulationError::Circuit)?,
            )
        } else {
            None
        };
        Ok(())
    }

    fn finish(
        mut self,
        points: &mut [DcSweepPointResult],
        engine: &Engine,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        self.held_findings.report();
        if !self.finished && self.next_public_point != self.total_public_points {
            return Err(SimulationError::Circuit(format!(
                "DC sweep lifecycle accepted {} public point(s), expected {}",
                self.next_public_point, self.total_public_points
            )));
        }
        // Only a change of resistor representation is reconciled here.
        // Every such device already publishes its physical lead current in
        // either form. Keep its column in the same position throughout the
        // sweep, even when no branch unknown was needed at the first point.
        self.resistor_branches
            .retain(|_, count| *count != self.builds);
        if self.resistor_branches.is_empty() {
            return Ok(());
        }
        let columns = self
            .resistor_branches
            .keys()
            .filter_map(|name| {
                let signal = format!("I({name})");
                self.kept
                    .as_ref()
                    .is_none_or(|k| k.saves.selects(&signal))
                    .then_some((name, signal))
            })
            .collect::<Vec<_>>();
        let mut retained = 0usize;
        for point in points {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let result = &mut point.result;
            let mut index = 0;
            result.branch_currents.retain(|_| {
                let keep = !self
                    .resistor_branches
                    .contains_key(&result.branch_names[index]);
                index += 1;
                keep
            });
            result
                .branch_names
                .retain(|name| !self.resistor_branches.contains_key(name));
            for &(name, ref signal) in &columns {
                let current = result.try_dc_observable_named(signal).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "DC sweep point {} is missing resistor current {signal}",
                        point.sweep_value
                    ))
                })?;
                result.branch_names.push(name.clone());
                result.branch_currents.push(current);
            }
            retained = retained.saturating_add(dc_sweep_point_value_count(point));
            engine.ensure_result_values(retained)?;
        }
        Ok(())
    }
}

/// `prefix` + `name` + `suffix`, for the names a result publishes per device.
fn joined_name(prefix: &str, name: &str, suffix: &str) -> String {
    let mut joined = String::with_capacity(prefix.len() + name.len() + suffix.len());
    joined.push_str(prefix);
    joined.push_str(name);
    joined.push_str(suffix);
    joined
}

fn dc_result_value_count(
    result: &SimulationResult,
    device_op_report: &crate::circuit::DeviceOpReport,
) -> usize {
    Engine::simulation_result_value_count(result).saturating_add(
        device_op_report
            .entries
            .iter()
            .map(|entry| entry.params.len())
            .fold(0usize, usize::saturating_add),
    )
}

fn dc_sweep_point_value_count(point: &DcSweepPointResult) -> usize {
    dc_result_value_count(&point.result, &point.device_op_report).saturating_add(1)
}

/// The event-only classification of a built circuit, aligned with
/// `node_names_sorted()` — that is, `[i]` describes node `i + 1`.
///
/// One producer for the whole DC family: the pre-run card refusal and the
/// solved point's mask are the same question asked of the same circuit, and a
/// second derivation is a second answer waiting to disagree.
fn dc_event_only_nodes(
    circuit: &CircuitData,
    node_count: usize,
) -> Vec<Option<crate::analysis::transient::EventOnlyNetKind>> {
    (1..=node_count)
        .map(|node| circuit.event_only_net_kind(node))
        .collect()
}

/// The operating-point linearization of a sweep point the sweep solves as its
/// own operating point: the sweep's, shown that point's deck as rebuilt or,
/// given `moved`, as the last rebuilt deck with those sources moved.
#[allow(clippy::type_complexity)]
fn rebuilt_point<'a>(
    linearize: &'a mut Option<DcSweepLinearization<'_, '_>>,
    deck: &'a Netlist,
    moved: Option<&'a [String]>,
) -> Option<
    impl FnMut(
        &Engine,
        &mut CircuitData,
        &mut StaticMatrix,
        DcObservation<'_>,
    ) -> Result<(), SimulationError>
    + 'a,
> {
    let linearize = linearize.as_deref_mut()?;
    Some(
        move |engine: &Engine,
              circuit: &mut CircuitData,
              matrix: &mut StaticMatrix,
              DcObservation { solution, drops }: DcObservation<'_>| {
            linearize(
                DcSweepPoint {
                    engine,
                    deck,
                    drops,
                    rebuilt: moved.is_none(),
                    moved: moved.unwrap_or_default(),
                },
                circuit,
                matrix,
                solution,
            )
        },
    )
}

fn populate_public_dc_solution(
    circuit: &CircuitData,
    solution: &[Value],
    result: &mut SimulationResult,
) -> Result<(), SimulationError> {
    let node_count = circuit.num_nodes();
    let branch_count = circuit.num_branches();
    let public_value_count = node_count.checked_add(branch_count).ok_or_else(|| {
        SimulationError::Circuit(
            "DC public node/branch result size overflows the platform address space".to_string(),
        )
    })?;
    if solution.len() < public_value_count {
        return Err(SimulationError::Circuit(format!(
            "DC solver returned {} value(s), fewer than the {public_value_count} public node/branch unknown(s)",
            solution.len()
        )));
    }
    if result.node_voltages.len() != node_count.saturating_add(1)
        || result.branch_currents.len() != branch_count
    {
        return Err(SimulationError::Circuit(format!(
            "DC result storage has {} node voltage(s) and {} branch current(s), expected {} and {branch_count}",
            result.node_voltages.len(),
            result.branch_currents.len(),
            node_count.saturating_add(1)
        )));
    }

    result.node_voltages[1..].copy_from_slice(&solution[..node_count]);
    result
        .branch_currents
        .copy_from_slice(&solution[node_count..public_value_count]);
    // A net only the event domain resolves owns one of those rows, and the
    // assembly closed it with the identity equation `v = 0` to restore rank.
    // Copying it above copied a rank repair, not a level, so the same
    // classification the transient namespace is built from travels with the
    // values and says which slots are not voltages. It is read from the
    // circuit after the solve because the circuit is fully built by then,
    // ground remap included, and node ids mean what the names mean.
    result.set_event_only_nodes(
        std::iter::once(None)
            .chain(dc_event_only_nodes(circuit, node_count))
            .collect(),
    );
    // A Verilog-A instance's own unknowns hold node slots for the same reason
    // and are not nets either; the circuit says which ones by name.
    result.set_instance_unknowns(circuit.instance_unknown_kinds());
    // And a thermal net's value is a temperature, in kelvin.
    result.set_potential_units(circuit.potential_units());
    // Some devices own solver-only unknowns after the public branch range.
    // Those internal states remain available to device observation through
    // `solution`, but they are intentionally not exposed as branch currents.
    Ok(())
}

enum DcSweepSource {
    Parallel(Vec<Self>),
    Voltage {
        index: usize,
        original_value: Value,
        original_source_spec: Option<crate::netlist::SourceSpec>,
    },
    Current {
        index: usize,
        multiplier: Value,
        original_value: Value,
        original_source_spec: Option<crate::netlist::SourceSpec>,
    },
}

/// Resolve a Xyce device-parameter `.DC` source to the canonical override
/// spelling consumed by the engine's AST perturbation path.
///
/// Xyce accepts both a bare passive instance (for example `R1`) and an
/// explicit device parameter (`R1:R`).  The former means the element's
/// primary value parameter.  Keeping this resolution in the engine makes the
/// direct DC API and the regression wrapper agree on the same semantics.
pub fn canonical_device_parameter_sweep_source(
    netlist: &Netlist,
    source_name: &str,
) -> Option<String> {
    let source_name = source_name.trim();
    let (device_name, requested_parameter) = source_name
        .rsplit_once(':')
        .map_or((source_name, None), |(device, parameter)| {
            (device.trim(), Some(parameter.trim()))
        });
    if device_name.is_empty() || requested_parameter.is_some_and(str::is_empty) {
        return None;
    }

    let element = netlist
        .elements
        .iter()
        .find(|element| element.name.eq_ignore_ascii_case(device_name))?;
    let parameter = match &element.kind {
        crate::netlist::ElementKind::Resistor { .. } => {
            // Resistor models expose additional numeric instance parameters;
            // the generic STEP/DC perturbation path validates and applies
            // those parameters when the deck requests one explicitly.
            requested_parameter.unwrap_or("R")
        }
        crate::netlist::ElementKind::Capacitor { .. } => {
            let parameter = requested_parameter.unwrap_or("C");
            if [
                "C",
                "CAP",
                "VALUE",
                "CAPACITANCE",
                "IC",
                "L",
                "LENGTH",
                "W",
                "WIDTH",
                "M",
                "MULT",
                "SCALE",
                "TEMP",
                "DTEMP",
                "TC1",
                "TC2",
            ]
            .iter()
            .any(|alias| parameter.eq_ignore_ascii_case(alias))
            {
                parameter
            } else {
                return None;
            }
        }
        crate::netlist::ElementKind::Inductor { .. } => {
            let parameter = requested_parameter.unwrap_or("L");
            if [
                "L",
                "IND",
                "VALUE",
                "INDUCTANCE",
                "M",
                "MULT",
                "SCALE",
                "TEMP",
                "DTEMP",
                "TC1",
                "TC2",
            ]
            .iter()
            .any(|alias| parameter.eq_ignore_ascii_case(alias))
            {
                parameter
            } else {
                return None;
            }
        }
        crate::netlist::ElementKind::JilesAthertonInductor { .. } => {
            let parameter = requested_parameter.unwrap_or("L");
            if ["L", "VALUE", "INDUCTANCE"]
                .iter()
                .any(|alias| parameter.eq_ignore_ascii_case(alias))
            {
                parameter
            } else {
                return None;
            }
        }
        _ => return None,
    };

    Some(format!(
        "{}:{}",
        element.name,
        parameter.to_ascii_uppercase()
    ))
}

/// An analysis that solves only DC operating points, so a Xyce source is
/// loaded at its DC value throughout it.
fn is_dc_mode_analysis(analysis: &crate::netlist::AnalysisCommand) -> bool {
    use crate::netlist::AnalysisCommand;
    matches!(
        analysis,
        AnalysisCommand::Op
            | AnalysisCommand::Dc { .. }
            | AnalysisCommand::Sensitivity { .. }
            | AnalysisCommand::Tf { .. }
            | AnalysisCommand::DcMatch(_)
            | AnalysisCommand::Step(_)
            | AnalysisCommand::Temp { .. }
            | AnalysisCommand::MonteCarlo(_)
    )
}

/// Electrical values can differ from the coordinates printed for a
/// parameter sweep. Ordinary source sweeps share the same slice.
struct DcSourcePoints<'a> {
    name: &'a str,
    levels: &'a [Value],
    coordinates: &'a [Value],
}

fn checked_sweep_level(
    name: &str,
    level: Value,
    multiplier: Value,
) -> Result<Value, SimulationError> {
    let effective = level * multiplier;
    if !effective.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Source '{name}' has a non-finite effective DC value ({effective}) after scaling {level:e} by {multiplier:e}"
        )));
    }
    Ok(effective)
}

impl DcSweepSource {
    /// Capture all independent stamps of a swept card once, in circuit
    /// order. The usual single stamp needs no allocation.
    fn capture(mut stamps: impl Iterator<Item = Self>, parallel: bool) -> Option<Self> {
        let first = stamps.next()?;
        if parallel && let Some(next) = stamps.next() {
            let mut all = vec![first, next];
            all.extend(stamps);
            Some(Self::Parallel(all))
        } else {
            Some(first)
        }
    }

    fn set_value(&self, circuit: &mut CircuitData, value: Value) -> Result<(), SimulationError> {
        match self {
            Self::Parallel(sources) => {
                for source in sources {
                    source.set_value(circuit, value)?;
                }
            }
            Self::Voltage { index, .. } => {
                circuit.voltage_sources.dc_values[*index] =
                    checked_sweep_level(&circuit.voltage_sources.names[*index], value, 1.0)?;
            }
            Self::Current {
                index, multiplier, ..
            } => {
                circuit.current_sources.dc_values[*index] = checked_sweep_level(
                    &circuit.current_sources.names[*index],
                    value,
                    *multiplier,
                )?;
            }
        }
        Ok(())
    }

    fn restore(self, circuit: &mut CircuitData) {
        match self {
            Self::Parallel(sources) => {
                for source in sources {
                    source.restore(circuit);
                }
            }
            Self::Voltage {
                index,
                original_value,
                original_source_spec,
            } => {
                circuit.voltage_sources.dc_values[index] = original_value;
                circuit.voltage_sources.source_specs[index] = original_source_spec;
            }
            Self::Current {
                index,
                original_value,
                original_source_spec,
                ..
            } => {
                circuit.current_sources.dc_values[index] = original_value;
                circuit.current_sources.source_specs[index] = original_source_spec;
            }
        }
    }
}

/// One linear `.dc` sweep axis: where it starts, where it stops, and the
/// increment between points. Three bare `Value`s in that order are trivially
/// transposed at a call site.
#[derive(Clone, Copy)]
pub struct DcSweepRange {
    pub start: Value,
    pub stop: Value,
    pub step: Value,
}

/// One segment of a `.dc` sweep the substep solver is asked to cross: which
/// source moves, from where to where, and the solution it starts from.
#[derive(Clone, Copy)]
struct DcSweepSegment<'a> {
    sweep_source: &'a DcSweepSource,
    from_value: Value,
    to_value: Value,
    seed: &'a [Value],
}

/// How hard it is allowed to try: the minimum subdivision count, and whether
/// the first and last substeps must land exactly on the segment endpoints.
#[derive(Clone, Copy)]
struct DcSubstepPolicy {
    min_subdivisions: usize,
    target_initial_step: bool,
    target_final_step: bool,
}

impl Engine {
    /// Finalize the retained endpoint before advancing model state. Re-solving
    /// from the same accepted predecessor lets final_step change the equations
    /// without running event assignments or stateful operators twice.
    fn finalize_dc_sweep_candidate(
        &self,
        netlist: &Netlist,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        mut solution: Vec<Value>,
        lifecycle: &mut DcSweepLifecycle<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        // Nonempty circuits have just been observed at this exact solution.
        // Portless models still need an evaluation to execute their tasks.
        if solution.is_empty() {
            Self::evaluate_analog_candidate(circuit, matrix, &solution)?;
        }
        let was_final = lifecycle.flags()?.1;
        lifecycle.pending_finish = Self::candidate_equilibrium_finish(
            circuit,
            crate::ModelFinishPoint::DcSweep {
                value: lifecycle.sweep_value,
            },
        )?;
        if lifecycle.pending_finish.is_some() && !was_final {
            let (initial_step, final_step) = lifecycle.flags()?;
            circuit
                .prepare_veriloga_dc_analysis_point(initial_step, final_step)
                .map_err(SimulationError::Circuit)?;
            if !solution.is_empty() {
                solution = self.solve_dc_operating_point_with_startup_and_abort(
                    netlist,
                    circuit,
                    matrix,
                    DcOpStartup::PreviousSolution(&solution),
                    abort,
                )?;
                if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                    self.try_observe_dc_operating_point(circuit, matrix, &solution)?;
                }
            }
            if solution.is_empty() {
                Self::evaluate_analog_candidate(circuit, matrix, &solution)?;
            }
            // Validate the final candidate even when final_step removes the
            // expression that requested the original accepted-point finish.
            Self::candidate_equilibrium_finish(
                circuit,
                crate::ModelFinishPoint::DcSweep {
                    value: lifecycle.sweep_value,
                },
            )?;
        }
        Ok(solution)
    }

    /// Resolve a Xyce device-parameter `.DC` source to the canonical AST
    /// override spelling used by the engine and regression wrapper.
    pub fn canonical_device_parameter_sweep_source(
        netlist: &Netlist,
        source_name: &str,
    ) -> Option<String> {
        canonical_device_parameter_sweep_source(netlist, source_name)
    }

    /// Build the circuit a DC-mode analysis (`.OP`, `.DC`, `.SENS`) solves.
    ///
    /// Xyce loads a source's DC value there, and its transient function only
    /// in a transient, a harmonic balance, or an AC or noise analysis of a
    /// source given no DC value (N_DEV_Vsrc.C:773-793, N_DEV_ISRC.C:781-799;
    /// `.AC` and `.NOISE` set that flag for the whole deck,
    /// N_DEV_DeviceMgr.C:473,487). A source given only a PULSE, SIN, PWL,
    /// EXP, SFFM or PAT function therefore holds 0 in a Xyce deck whose
    /// analyses are all DC-mode. ngspice reads the function's t = 0 value for
    /// every operating point (vsrcload.c), as the builder does for the other
    /// dialects and for the transient and small-signal biases.
    fn build_dc_mode_circuit_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        let mut circuit = self.build_circuit_with_abort(netlist, abort)?;
        self.apply_dc_mode_sources(netlist, &mut circuit);
        // A DC analysis solves a line without series resistance on
        // its port currents.
        circuit.allocate_dc_line_branches();
        Ok(circuit)
    }

    fn apply_dc_mode_sources(&self, netlist: &Netlist, circuit: &mut CircuitData) {
        // A deck that names no analysis (an engine call such as run_dc_op on a
        // netlist without cards) states no DC-only intent, so its sources keep
        // their t = 0 values; Xyce itself refuses a deck with no analysis.
        if self.config.spice_dialect == crate::config::SpiceDialect::Xyce
            && !netlist.analyses.is_empty()
            && netlist.analyses.iter().all(is_dc_mode_analysis)
        {
            let hold_at_zero =
                |values: &mut [Value], specs: &[Option<crate::netlist::SourceSpec>]| {
                    for (value, spec) in values.iter_mut().zip(specs) {
                        if spec
                            .as_ref()
                            .is_some_and(|spec| !super::source_values::has_dc_value(spec))
                        {
                            *value = 0.0;
                        }
                    }
                };
            hold_at_zero(
                &mut circuit.voltage_sources.dc_values,
                &circuit.voltage_sources.source_specs,
            );
            hold_at_zero(
                &mut circuit.current_sources.dc_values,
                &circuit.current_sources.source_specs,
            );
        }
    }

    /// The override a `.DC` source that is no independent source, parameter
    /// or temperature sweeps: a device parameter (`R1`, `R1:R`) and a
    /// parameter of a top-level model card (`DMOD:IS`), which moves every
    /// instance bound to that model together.
    ///
    /// Xyce sets a sweep's name through `setParam` (N_ANP_SweepParam.C:541),
    /// which looks the name up as a device entity, instance or model alike
    /// (N_DEV_DeviceMgr.C:6566), and reprocesses a model's parameters after
    /// the change (N_DEV_DeviceMgr.C:6600). ngspice 46 refuses the sweep
    /// ("Voltage source, current source, or resistor named "dmod:is" is not
    /// in the circuit"), so its dialect keeps refusing it.
    ///
    /// A model parameter the card does not state is refused here, before any
    /// point solves, by the model's and the parameter's names: a name the card
    /// does not hold would otherwise sweep nothing and return a flat curve.
    fn dc_sweep_parameter_override(
        &self,
        netlist: &Netlist,
        source_name: &str,
    ) -> Result<Option<String>, SimulationError> {
        if let Some(device) = canonical_device_parameter_sweep_source(netlist, source_name) {
            return Ok(Some(device));
        }
        if self.config.spice_dialect == crate::config::SpiceDialect::Ngspice {
            return Ok(None);
        }
        let Some((model_name, parameter)) = source_name.trim().rsplit_once(':') else {
            return Ok(None);
        };
        let parameter = parameter.trim();
        if parameter.is_empty() {
            return Ok(None);
        }
        let Some(model) = netlist
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case(model_name.trim()))
        else {
            return Ok(None);
        };
        let stated = model
            .params
            .iter()
            .map(|(name, _)| name)
            .chain(model.expr_params.iter().map(|(name, _)| name))
            .any(|name| name.eq_ignore_ascii_case(parameter));
        // A parameter the card leaves out is swept from its default: the
        // sweep writes it onto the card at each point.
        if !stated
            && !model_parameter_has_default(model, parameter)
            && !netlist.is_functional_part_setting(model, parameter)
        {
            return Err(SimulationError::Circuit(format!(
                "Model {} has no parameter {} to sweep: its card does not state it, and the \
                 engine gives {} cards no default for it; state {} on the card to sweep it",
                model.name,
                parameter.to_ascii_uppercase(),
                model.model_type.to_ascii_uppercase(),
                parameter.to_ascii_uppercase(),
            )));
        }
        Ok(Some(format!(
            "{}:{}",
            model.name,
            parameter.to_ascii_uppercase()
        )))
    }

    /// Publish every quantity a DC output card can name at `solution`, and
    /// return the devices' operating-point report they were read from.
    fn populate_dc_observables(
        netlist: &Netlist,
        circuit: &mut CircuitData,
        solution: &[Value],
        drops: &DcVoltageDrops,
        result: &mut SimulationResult,
        saved: Option<&SavedLayout<'_>>,
    ) -> Result<crate::circuit::DeviceOpReport, SimulationError> {
        drops.publish(result, Some);
        let node_voltage = |node: usize| {
            if node == 0 {
                0.0
            } else {
                // A converged MNA solution contains one slot for every
                // non-ground circuit node. Callers construct the result only
                // after a successful solve of this exact circuit topology.
                solution[node - 1]
            }
        };

        // Every MNA branch unknown is an internal solution variable in Xyce.
        // Its exported solution name is the canonical instance name followed
        // by `_BRANCH`, independently of whether the owning element also has
        // a conventional I(...) accessor.
        for index in 0..result.branch_names.len().min(result.branch_currents.len()) {
            let name = &result.branch_names[index];
            let current = result.branch_currents[index];
            if !name.is_empty() {
                let internal_name = if name.to_ascii_uppercase().ends_with("_BRANCH") {
                    name.clone()
                } else {
                    format!("{name}_BRANCH")
                };
                result.push_dc_observable(format!("N({internal_name})"), current);
            }
        }

        // Generated Verilog-A internal nodes are device-owned vectors in
        // Xyce's `N(<instance>_<internal>)` namespace. Publish them as exact
        // observables rather than node aliases: an authored node with the
        // same spelling remains independently accessible through `V(...)`.
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices.iter() {
            for (internal_name, node) in device.internal_nodes() {
                result.push_dc_observable(
                    format!("N({}_{internal_name})", device.instance_name),
                    node_voltage(node),
                );
            }
        }

        // A runtime-compiled instance publishes the same observables under the
        // same spellings: the route a module takes is a build and caching
        // detail, and a probe a workbench wrote against one must not have to
        // be rewritten for the other. Its branch-current unknowns follow the
        // MNA branch convention above — the canonical name with `_BRANCH` —
        // even though this route carries them in the nodal prefix.
        #[cfg(feature = "veriloga")]
        match saved {
            Some(layout) => {
                for (name, node) in &layout.module_unknowns {
                    result.push_dc_observable(name.clone(), node_voltage(*node));
                }
            }
            None => {
                for (name, node) in saved::module_unknowns(circuit) {
                    result.push_dc_observable(name, node_voltage(node));
                }
            }
        }

        // A nodal resistor has no MNA branch unknown, so evaluate its lead
        // current directly from the converged terminal voltages and the
        // conductance actually installed in this circuit instance.
        ResistorFields::publish(
            saved.map(|layout| &layout.nodal),
            &circuit.resistors.names,
            result,
            |index| {
                let stamp = &circuit.resistors.stamps[index];
                let conductance = circuit.resistors.conductances[index];
                let voltage = drops.voltage(solution, stamp.pp.row, stamp.nn.row);
                let current = voltage * conductance;
                let power = voltage * current;
                // Parameter probes must describe the exact device installed in
                // this circuit, not re-evaluate its source expression after the
                // solve. Ordinary resistors retain their raw/base instance value
                // separately from the electrically effective conductance. Xyce
                // LEVEL=2 thermal resistors report the material resistance from
                // the accepted load.
                let reported_resistance = circuit
                    .resistors
                    .thermal
                    .get(index)
                    .and_then(Option::as_ref)
                    .map(|state| state.output_resistance)
                    .unwrap_or(circuit.resistors.reported_resistances[index]);
                [
                    reported_resistance,
                    circuit.dc_resistor_lead_current(
                        &circuit.resistors.names[index],
                        solution,
                        current,
                    ),
                    power,
                    power,
                ]
            },
        );

        // Zero and near-zero resistors use an explicit MNA branch. Preserve
        // the same positive-to-negative lead convention and use the actual
        // solved branch current rather than dividing by a tiny resistance.
        ResistorFields::publish(
            saved.map(|layout| &layout.branch),
            &circuit.resistor_branches.names,
            result,
            |index| {
                let voltage = drops.voltage(
                    solution,
                    circuit.resistor_branches.node_pos[index],
                    circuit.resistor_branches.node_neg[index],
                );
                let branch_ordinal = circuit.resistor_branches.branch_indices[index];
                // Explicit resistor branches are allocated after the node slots
                // and use the same one-based branch ordinal as every MNA branch.
                let current = solution[circuit.num_nodes() + branch_ordinal - 1];
                let power = voltage * current;
                [
                    circuit.resistor_branches.reported_resistances[index],
                    circuit.dc_resistor_lead_current(
                        &circuit.resistor_branches.names[index],
                        solution,
                        current,
                    ),
                    power,
                    power,
                ]
            },
        );

        // Native diodes are nodal nonlinear devices, so they do not allocate
        // an MNA branch unknown.  Their accepted lead current is nevertheless
        // a first-class Xyce observable and must be evaluated from the same
        // converged terminal voltage used by the device's constitutive law.
        // Keep the positive-to-negative anode/cathode convention consistent
        // with voltage-source and resistor I(...) observables.
        // A split RSW sidewall carries part of its owner's anode current, so
        // I(D) is the sum of both junctions and the sidewall has no I() of
        // its own.
        let diode_current = |diode: &crate::device::Diode| {
            if drops.get(diode.node_anode, diode.node_cathode).is_some() {
                // The accepted device state includes the actual drive the
                // Newton solver used, even below the terminal voltage ULP.
                return diode.op_values().1;
            }
            let voltage = node_voltage(diode.node_anode) - node_voltage(diode.node_cathode);
            diode.stamped_conduction_current(voltage)
        };
        let sidewalls = circuit.diodes.split_sidewall_indices();
        for (diode, sidewall) in circuit.diodes.devices.iter().zip(&sidewalls) {
            if diode.split_sidewall_owner().is_some() {
                continue;
            }
            let current = diode_current(diode)
                + sidewall.map_or(0.0, |index| diode_current(&circuit.diodes.devices[index]));
            result.push_dc_observable(format!("I({})", diode.name), current);
        }

        // Independent current sources are nodal devices and therefore do not
        // allocate an MNA branch unknown.  Xyce still exposes their accepted
        // lead current (and power) as device data, including when the source
        // itself is the active `.DC` sweep coordinate.  Publish the value
        // installed in this circuit point so `.PRINT DC I(I1)` is complete at
        // every row instead of disappearing merely because no branch unknown
        // exists in the solution vector.
        for index in 0..circuit.current_sources.names.len() {
            let name = &circuit.current_sources.names[index];
            let voltage = drops.voltage(
                solution,
                circuit.current_sources.node_pos[index],
                circuit.current_sources.node_neg[index],
            );
            let current = circuit.current_sources.dc_values[index];
            let power = voltage * current;
            result.push_dc_observable(format!("I({name})"), current);
            result.push_dc_observable(format!("P({name})"), power);
            result.push_dc_observable(format!("W({name})"), power);
        }

        // A solution-dependent resistor is stamped as a behavioral current
        // expression so its complete Jacobian participates in Newton solves.
        // Preserve the resistor lead-observable contract at the accepted
        // solution without mutating the circuit's expression state.
        for (index, source) in circuit
            .behavioral_sources
            .current_sources
            .iter()
            .enumerate()
        {
            if !source.has_two_terminal_observables() {
                continue;
            }
            let (voltage, current) = match circuit.dc_controlled_resistor_readout(index, drops) {
                Some(readout) => readout,
                None => {
                    let voltage = node_voltage(source.node_pos) - node_voltage(source.node_neg);
                    let current = source
                        .clone()
                        .evaluate(solution, 0.0)
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
                    (voltage, current)
                }
            };
            let power = voltage * current;
            let lead_current = circuit.dc_resistor_lead_current(&source.name, solution, current);
            result.push_dc_observable(format!("I({})", source.name), lead_current);
            result.push_dc_observable(format!("P({})", source.name), power);
            result.push_dc_observable(format!("W({})", source.name), power);
        }

        // Native Xyce memristor lead current and resistance are device outputs rather
        // than MNA branches. Evaluate both from the accepted state without
        // adding observation unknowns to the circuit matrix.
        for binding in &mut circuit.xyce_memristors {
            let v_pos = node_voltage(binding.node_pos);
            let v_neg = node_voltage(binding.node_neg);
            let x = node_voltage(binding.node_x);
            let cache = binding
                .device
                .evaluate(v_pos, v_neg, x, true)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "{} memristor '{}' DC output evaluation failed: {error}",
                        binding.device.family_name(),
                        binding.name
                    ))
                })?;
            let voltage = v_pos - v_neg;
            let power = voltage * cache.current;
            if let Some(resistance) = cache.resistance {
                binding.resistance_store = resistance;
            }
            result.push_dc_observable(format!("I({})", binding.name), cache.current);
            result.push_dc_observable(format!("P({})", binding.name), power);
            result.push_dc_observable(format!("W({})", binding.name), power);
            result.push_dc_observable(format!("N({}:R)", binding.name), binding.resistance_store);
        }

        // Static compact-model getters describe the installed device/model,
        // not a value reconstructed from the source card.  This distinction
        // matters when instance values inherit model expressions whose
        // parameter context changes between batch coordinates.  Publish the
        // effective BSIM3 geometry and the raw/defaulted BSIM4 body-network
        // model parameters from the canonical native device objects.
        for device in &circuit.bsim3v3.devices {
            result.push_dc_observable(format!("{}:L", device.name), device.core.geom.l);
            result.push_dc_observable(format!("{}:W", device.name), device.core.geom.w);
        }
        for device in &circuit.bsim4v8.devices {
            result.push_dc_observable(format!("{}:RBDB", device.name), device.core.model.rbdb);
            result.push_dc_observable(format!("{}:RBSB", device.name), device.core.model.rbsb);
            result.push_dc_observable(format!("{}:RBPS", device.name), device.core.model.rbps);
        }

        // A metered Verilog-A terminal publishes the current its meter
        // solved, under the instance's own spellings: `I(x1)` for the first
        // terminal of an instance with at most two, and `x1:ia` — what
        // `@x1[ia]` resolves through — for every metered terminal, with any
        // alias its card gives it (`d1:id`). Ahead of the report below, so a
        // generated instance's report of the same terminal does not shadow it.
        for meter in circuit.veriloga_terminal_meters() {
            let current = circuit
                .veriloga_terminal_meter_current(solution, meter)
                .map_err(SimulationError::Circuit)?;
            if meter.instance_current {
                result.push_dc_observable(format!("I({})", meter.instance), current);
            }
            for name in meter.parameter_names() {
                // A label is the meter's branch by another name: `x1:iout`
                // is a current, as `x1:out` is.
                if !name.eq_ignore_ascii_case(&meter.source) {
                    result.push_dc_observable(format!("I({name})"), current);
                }
                result.push_dc_observable(name, current);
            }
        }
        for (instance, power) in circuit
            .veriloga_instance_powers(solution)
            .map_err(SimulationError::Circuit)?
        {
            result.push_dc_observable(format!("P({instance})"), power);
            result.push_dc_observable(format!("W({instance})"), power);
        }

        // Publish every value in the canonical device operating-point report
        // through the same registry used by `.PRINT DC @device[param]` and
        // frontend `.SAVE` projection.  Keeping this on SimulationResult is
        // essential for sweeps: each row can own a different accepted device
        // state, and reconstructing a value later from the source netlist
        // would silently report the wrong coordinate.  Several device
        // families already publish selected static values above; avoid a
        // duplicate registry entry when their canonical spelling overlaps.
        // A module's quantities whose names differ only in case (`gm`, `GM`)
        // are each published.
        let report = circuit
            .device_op_report_for_solution(solution, drops, &|instance| {
                saved.is_none_or(|layout| layout.reads_module(instance))
            })
            .map_err(SimulationError::Circuit)?;
        for entry in &report.entries {
            let module_quantities: Vec<(&str, Value)> = entry
                .module
                .iter()
                .flat_map(|module| &module.quantities)
                .map(|quantity| (quantity.name.as_str(), quantity.value))
                .collect();
            let has_case_twin = |parameter: &str| {
                module_quantities
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case(parameter))
                    .nth(1)
                    .is_some()
            };
            let twins: Vec<bool> = module_quantities
                .iter()
                .map(|(name, _)| has_case_twin(name))
                .collect();
            let params = entry
                .params
                .iter()
                .map(|&(parameter, value)| (parameter, value, false));
            let quantities = module_quantities
                .into_iter()
                .zip(twins)
                .map(|((parameter, value), twin)| (parameter, value, twin));
            for (parameter, value, twin) in params.chain(quantities) {
                let name = format!("{}:{parameter}", entry.name);
                if twin || result.try_dc_observable_named(&name).is_none() {
                    result.push_dc_observable(name, value);
                }
            }
        }
        // A variable the deck spelled in another case than the module
        // declares it is published under the deck's spelling too.
        for reads in circuit.veriloga_variable_reads() {
            for (written, declared) in &reads.aliases {
                let declared = format!("{}:{declared}", reads.instance);
                if let Some(value) = result
                    .dc_observables
                    .iter()
                    .find_map(|(name, value)| (*name == declared).then_some(*value))
                {
                    result.push_dc_observable(format!("{}:{written}", reads.instance), value);
                }
            }
        }
        // A static instance parameter an output card names (`C1:C`, `M1:L`,
        // `@v1[dcv0]`) is read from the device installed at this point, so a
        // sweep or step of it reads the value that point solved with.
        for (device, parameter, value) in circuit.requested_static_instance_parameters(netlist) {
            let name = format!("{device}:{parameter}");
            if result.try_dc_observable_named(&name).is_none() {
                result.push_dc_observable(name, value);
            }
        }
        Ok(report)
    }

    /// The `device:param` values a `.PRINT DC` card reads at a converged bias
    /// (`R1:R`, `C1:C`, `M1:W`, `M1:GM`), for a small-signal analysis that
    /// prints them at its own operating point: the report a DC point
    /// publishes, without its node, branch and lead-current spellings.
    pub(in crate::engine) fn operating_point_device_parameters(
        netlist: &Netlist,
        circuit: &mut CircuitData,
        solution: &[Value],
    ) -> Result<Vec<(String, Value)>, SimulationError> {
        let mut result = SimulationResult::new(0, 0);
        Self::populate_dc_observables(
            netlist,
            circuit,
            solution,
            &Default::default(),
            &mut result,
            None,
        )?;
        Ok(result
            .dc_observables
            .into_iter()
            .filter(|(name, _)| name.contains(':') && !name.contains('('))
            .collect())
    }

    /// Refuse an authored `V()` operand naming an event-only net before a DC
    /// analysis solves anything.
    ///
    /// The transient owns the wording and the operand rules; this only asks
    /// the built circuit the same question its namespace build asks, under
    /// the analysis whose cards are being read. The name vector is built only
    /// when the deck actually has an event domain, because it is a clone of
    /// every node name in the circuit.
    fn refuse_authored_event_only_dc_voltages(
        netlist: &Netlist,
        circuit: &CircuitData,
        analysis: OutputAnalysisKind,
    ) -> Result<(), SimulationError> {
        if circuit.xspice_event_node_matrix_rows().next().is_none() {
            return Ok(());
        }
        let node_names = circuit.node_names_sorted();
        let event_only_nodes = dc_event_only_nodes(circuit, node_names.len());
        Self::refuse_authored_event_only_voltages(netlist, &node_names, &event_only_nodes, analysis)
    }

    fn build_empty_dc_result() -> SimulationResult {
        let mut result = SimulationResult::new(0, 0);
        result.node_names = vec!["0".to_string()];
        result
    }

    fn solve_nonlinear_dc_sweep_target_with_substeps(
        &self,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        segment: DcSweepSegment<'_>,
        policy: DcSubstepPolicy,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, usize), SimulationError> {
        let DcSubstepPolicy {
            min_subdivisions,
            target_initial_step,
            target_final_step,
        } = policy;
        let DcSweepSegment {
            sweep_source,
            from_value,
            to_value,
            seed,
        } = segment;
        let span = to_value - from_value;
        if !span.is_finite() || span == 0.0 {
            sweep_source.set_value(circuit, to_value)?;
            circuit
                .prepare_veriloga_dc_analysis_point(target_initial_step, target_final_step)
                .map_err(SimulationError::Circuit)?;
            return self
                .solve_nonlinear_with_guess_and_abort(circuit, matrix, Some(seed), abort)
                .map(|solution| (solution, 1));
        }

        let start_state = circuit.nonlinear_state_snapshot();
        let mut subdivisions = min_subdivisions.max(2).next_power_of_two();
        let mut last_error = None;

        while subdivisions <= DC_SWEEP_CONTINUATION_MAX_SUBDIVISIONS {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }

            circuit.restore_nonlinear_state(start_state.clone());
            sweep_source.set_value(circuit, from_value)?;
            let mut solution = seed.to_vec();
            let mut accepted = true;

            for step_idx in 1..=subdivisions {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let alpha = step_idx as Value / subdivisions as Value;
                sweep_source.set_value(circuit, from_value + alpha * span)?;
                let public_target = step_idx == subdivisions;
                circuit
                    .prepare_veriloga_dc_analysis_point(
                        public_target && target_initial_step,
                        public_target && target_final_step,
                    )
                    .map_err(SimulationError::Circuit)?;
                match self.solve_nonlinear_with_guess_and_abort(
                    circuit,
                    matrix,
                    Some(&solution),
                    abort,
                ) {
                    Ok(next_solution) => {
                        solution = next_solution;
                    }
                    Err(err) => {
                        last_error = Some(err);
                        accepted = false;
                        break;
                    }
                }
            }

            if accepted {
                return Ok((solution, subdivisions));
            }

            subdivisions *= 2;
        }

        circuit.restore_nonlinear_state(start_state);
        sweep_source.set_value(circuit, from_value)?;
        circuit
            .prepare_veriloga_dc_analysis_point(target_initial_step, target_final_step)
            .map_err(SimulationError::Circuit)?;
        Err(last_error.unwrap_or(SimulationError::ConvergenceFailed(
            self.config.max_iterations,
        )))
    }

    /// Run DC operating point analysis
    pub fn run_dc_op(&self, netlist: &Netlist) -> Result<SimulationResult, SimulationError> {
        self.run_dc_op_with_abort(netlist, &NoAbort)
    }

    /// Run a DC operating point with cooperative cancellation.
    pub fn run_dc_op_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        self.run_dc_op_with_report_and_abort(netlist, abort)
            .map(|(result, _)| result)
    }

    /// Run DC operating point analysis and return the per-device
    /// operating-point report alongside the node solution.
    ///
    /// The report carries each semiconductor device's bias point and
    /// small-signal parameters (id/gm/gds/region for MOSFETs, ic/beta/gm for
    /// BJTs, vd/id/gd for diodes) as cached by the converged Newton solve.
    pub fn run_dc_op_with_report(
        &self,
        netlist: &Netlist,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.run_dc_op_with_report_and_abort(netlist, &NoAbort)
    }

    /// Run a DC operating point and device report with cooperative cancellation.
    pub fn run_dc_op_with_report_and_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.run_dc_op_with_startup_report_and_abort(
            netlist,
            DcOpStartup::Automatic { use_hints: true },
            abort,
        )
    }

    /// Run an exact DC operating point with `.IC` node values held as hard
    /// equality constraints throughout the nonlinear solve.
    pub fn run_dc_op_forced_ic_with_report_and_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.run_dc_op_with_startup_report_and_abort(
            netlist,
            DcOpStartup::ForceInitialConditions,
            abort,
        )
    }

    /// Use a caller-retained complete MNA solution as the explicit seed. The
    /// seed is accepted only when its exact dimension matches this circuit;
    /// callers must additionally bind it to their immutable netlist identity.
    pub fn run_dc_op_with_previous_solution_and_report_and_abort(
        &self,
        netlist: &Netlist,
        previous_solution: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.run_dc_op_with_startup_report_and_abort(
            netlist,
            DcOpStartup::PreviousSolution(previous_solution),
            abort,
        )
    }

    /// Run from the exact all-zero MNA seed, bypassing automatic startup
    /// hints while retaining normal Newton convergence checks.
    pub fn run_dc_op_from_zero_with_report_and_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.run_dc_op_with_startup_report_and_abort(netlist, DcOpStartup::Zero, abort)
    }

    fn run_dc_op_with_startup_report_and_abort(
        &self,
        netlist: &Netlist,
        startup: DcOpStartup<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.run_dc_op_with_startup_and_lifecycle_report_and_abort(
            netlist, startup, None, None, abort,
        )
    }

    /// The operating point every public `.OP` entry and every sweep point
    /// funnels through, and therefore the boundary at which a rejectable
    /// iterate stops being one.
    /// See [`SimulationError::into_exhausted_circuit_error`].
    fn run_dc_op_with_startup_and_lifecycle_report_and_abort(
        &self,
        netlist: &Netlist,
        startup: DcOpStartup<'_>,
        lifecycle: Option<&mut DcSweepLifecycle<'_>>,
        linearize: Option<DcOperatingPointLinearization<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<(SimulationResult, crate::circuit::DeviceOpReport), SimulationError> {
        self.solved_dc_op_with_startup_and_lifecycle_report_and_abort(
            netlist, startup, lifecycle, linearize, None, abort,
        )
        .map(|state| (state.result, state.report))
        .map_err(SimulationError::into_exhausted_circuit_error)
    }

    /// [`Self::run_dc_op_with_abort`], with `linearize` run against the
    /// converged circuit before the point is accepted. A circuit with no
    /// unknowns has nothing to linearize, and `linearize` is not run.
    pub(in crate::engine) fn run_dc_op_with_linearization_and_abort(
        &self,
        netlist: &Netlist,
        linearize: DcOperatingPointLinearization<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<DcOperatingPointState, SimulationError> {
        self.solved_dc_op_with_startup_and_lifecycle_report_and_abort(
            netlist,
            DcOpStartup::Automatic { use_hints: true },
            None,
            Some(linearize),
            None,
            abort,
        )
        .map_err(SimulationError::into_exhausted_circuit_error)
    }

    /// An operating point that retains the solver state it converged to.
    ///
    /// The public entries above publish node voltages and public branch
    /// currents, which is less than the solve knows: a device owning an
    /// internal unknown keeps it past the public branch range. A caller that
    /// re-solves a slightly perturbed deck needs the complete vector, or its
    /// warm start seeds the internal unknowns with zero and asks the Newton
    /// iteration to rediscover them.
    pub(in crate::engine) fn run_dc_op_state_with_startup_and_abort(
        &self,
        netlist: &Netlist,
        startup: DcOpStartup<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<DcOperatingPointState, SimulationError> {
        self.solved_dc_op_with_startup_and_lifecycle_report_and_abort(
            netlist, startup, None, None, None, abort,
        )
        .map_err(SimulationError::into_exhausted_circuit_error)
    }

    /// A circuit built and prepared as a plain operating point prepares one,
    /// with its matrix linked, but not solved.
    ///
    /// For assembling the operating-point equations of a slightly different
    /// deck at a solution another circuit converged to (the `.sens` residual
    /// tangents). The preparation is the operating point's own sequence, so a
    /// mixed host runs its initial blocks and holds the state they leave,
    /// which the static probe then settles at the given solution exactly as
    /// the converged circuit's final assembly settled it.
    pub(in crate::engine) fn prepared_dc_probe_circuit(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(CircuitData, StaticMatrix), SimulationError> {
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let mut circuit = self.build_dc_mode_circuit_with_abort(netlist, abort)?;
        circuit
            .begin_veriloga_equilibrium_analysis(0)
            .map_err(SimulationError::Circuit)?;
        Self::deliver_initial_analog_tasks(&mut circuit, abort)?;
        #[cfg(feature = "veriloga")]
        circuit.start_mixed_digital_execution()?;
        circuit
            .prepare_veriloga_equilibrium_analysis_point(0, true, true)
            .map_err(SimulationError::Circuit)?;
        let matrix = self.build_matrix(&circuit)?;
        circuit.link_indices(&matrix);
        Ok((circuit, matrix))
    }

    fn solved_dc_op_with_startup_and_lifecycle_report_and_abort(
        &self,
        netlist: &Netlist,
        startup: DcOpStartup<'_>,
        mut lifecycle: Option<&mut DcSweepLifecycle<'_>>,
        linearize: Option<DcOperatingPointLinearization<'_>>,
        prepared: Option<Box<CircuitData>>,
        abort: &dyn AbortSignal,
    ) -> Result<DcOperatingPointState, SimulationError> {
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if lifecycle.is_none() {
            self.reset_convergence_quality();
        }
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        // Not a point of a sweep, nor the bias another analysis starts from.
        let stands_alone = lifecycle.is_none() && linearize.is_none();
        let engine = self.resolved_for_netlist(netlist);

        let mut circuit = if let Some(circuit) = prepared {
            engine.record_built_topology(netlist, &circuit);
            *circuit
        } else {
            engine.build_dc_mode_circuit_with_abort(netlist, abort)?
        };
        // An operating point publishes no voltage for a net only the event
        // domain resolves, so a card that named one asserted something this
        // run cannot honour. Refused here, before the solve, for the same
        // reason the transient refuses it before its first timepoint: the
        // alternative is answering with the placeholder row's zero. A sweep
        // point runs through its own entry below.
        Self::refuse_authored_event_only_dc_voltages(netlist, &circuit, OutputAnalysisKind::Op)?;
        let startup = if lifecycle.is_none() {
            engine.dialect_dc_op_startup(netlist, &circuit, startup)
        } else {
            startup
        };
        let force_initial_conditions = matches!(startup, DcOpStartup::ForceInitialConditions);
        let holds_initial_conditions = force_initial_conditions
            || matches!(startup, DcOpStartup::HoldInitialConditions { .. });

        let veriloga_analysis = if force_initial_conditions { 4 } else { 0 };
        if lifecycle
            .as_ref()
            .is_some_and(|state| state.next_public_point != 0)
        {
            circuit.prepare_veriloga_analysis_continuation(veriloga_analysis)
        } else {
            circuit.begin_veriloga_equilibrium_analysis(veriloga_analysis)
        }
        .map_err(SimulationError::Circuit)?;
        let (analysis_initial_step, analysis_final_step) = if let Some(state) = &mut lifecycle {
            Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Dc)?;
            state.restore_rebuilt_point_start(&mut circuit, abort)?;
            #[cfg(feature = "veriloga")]
            state.start_mixed_point(&mut circuit)?;
            state.flags()?
        } else {
            Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Op)?;
            Self::deliver_initial_analog_tasks(&mut circuit, abort)?;
            // A mixed deck's operating point is the transient's t = 0 startup
            // with the advance removed, and this is that startup: the same call
            // `run_tran_prepared` makes, at the same point in the same order —
            // after the analog initialization tasks, before the point is
            // prepared. It runs every module's initial blocks and leaves each
            // driver and bridge holding the value they set.
            //
            // Nothing after it advances time. The operating-point Newton
            // assembly stamps the hosts through
            // `CircuitData::stamp_mixed_operating_point`, which opens a *probe*
            // trial at t = 0: the shared queue is drained only to tick zero, so
            // a `#delay` or an `@(posedge)` scheduled for a later tick stays
            // pending, and a probe trial rolls back rather than committing one.
            // Those pending activations are discarded with the circuit when the
            // run ends, which is the whole of the difference between this and a
            // transient — an operating point is one point, and the deck asked
            // for no other.
            #[cfg(feature = "veriloga")]
            circuit.start_mixed_digital_execution()?;
            (true, true)
        };
        circuit
            .prepare_veriloga_equilibrium_analysis_point(
                veriloga_analysis,
                analysis_initial_step,
                analysis_final_step,
            )
            .map_err(SimulationError::Circuit)?;

        if circuit.matrix_size() == 0 {
            if force_initial_conditions {
                return Err(SimulationError::Circuit(
                    "forced .IC operating point requires at least one valid .IC node voltage"
                        .to_owned(),
                ));
            }
            let result = Self::build_empty_dc_result();
            let report = crate::circuit::DeviceOpReport::default();
            engine.ensure_result_values(dc_result_value_count(&result, &report))?;
            if circuit.has_any_veriloga_devices() {
                let mut matrix = Self::model_observation_matrix()?;
                circuit.link_indices(&matrix);
                if let Some(state) = lifecycle.as_mut() {
                    engine.finalize_dc_sweep_candidate(
                        netlist,
                        &mut circuit,
                        &mut matrix,
                        Vec::new(),
                        state,
                        abort,
                    )?;
                } else {
                    Self::evaluate_analog_candidate(&mut circuit, &mut matrix, &[])?;
                }
                // No matrix was stamped, but a portless mixed host still
                // needs its time-zero trial before tasks can be delivered.
                engine.hold_equilibrium(&mut circuit, &[])?;
            }
            if let Some(state) = lifecycle.as_mut() {
                state.accept_public_point(netlist, &mut circuit, abort)?;
                state.carry_accepted_state(&circuit)?;
            } else {
                circuit
                    .accept_veriloga_analysis_point()
                    .map_err(SimulationError::Circuit)?;
                Self::deliver_accepted_analog_tasks(
                    &mut circuit,
                    abort,
                    crate::ModelFinishPoint::OperatingPoint,
                )?;
            }
            return Ok(DcOperatingPointState {
                result,
                drops: DcVoltageDrops::default(),
                report,
                // A circuit with no unknowns has no solution vector, which is
                // the exact seed `DcOpStartup::PreviousSolution` accepts for
                // one.
                solution: Vec::new(),
            });
        }

        // Build matrix structure (done once)
        let matrix = engine.build_matrix(&circuit)?;

        // Link phase: bake CSC indices into device storage for O(1) stamping
        circuit.link_indices(&matrix);

        let mut matrix = matrix;

        abort.observe_phase(crate::abort_signal::EnginePhase::OperatingPoint);
        let operating_point_timer = engine.operating_point_timer();
        let solution = engine.solve_dc_operating_point_with_startup_and_abort(
            netlist,
            &mut circuit,
            &mut matrix,
            startup,
            abort,
        );
        engine.record_operating_point_time(operating_point_timer);
        abort.observe_phase(crate::abort_signal::EnginePhase::Analysis);
        // A loop through the mixed boundary with no consistent value is a
        // property of the deck, which no aid could have solved.
        #[cfg(feature = "veriloga")]
        let solution = solution.map_err(|error| {
            circuit.refuse_coupled_loop_without_fixed_point(
                error,
                if lifecycle.is_some() {
                    crate::identity::AnalysisKind::Dc
                } else {
                    crate::identity::AnalysisKind::Op
                },
                &matrix,
            )
        });
        let solution = solution?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let requires_nonlinear_observation =
            circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty();
        let solution = if !holds_initial_conditions && requires_nonlinear_observation {
            engine
                .dc_static_probe_polished_solution(&mut circuit, &mut matrix, &solution)
                .unwrap_or(solution)
        } else {
            solution
        };
        let public_size = circuit.matrix_size();
        let public_branches = circuit.num_branches();
        let mut solution = solution;
        if linearize.is_none() && !holds_initial_conditions {
            engine.correct_dc_link_currents(
                netlist,
                &mut circuit,
                &mut matrix,
                &mut solution,
                abort,
            )?;
        }
        // The initial solve and any link retry already settle the bias.
        // Only nonlinear polishing above can subsequently move it.
        if !holds_initial_conditions && requires_nonlinear_observation {
            engine.settle_and_check_dc_solution(&mut circuit, &mut matrix, &mut solution, abort)?;
        }
        if requires_nonlinear_observation {
            engine.try_observe_dc_operating_point(&mut circuit, &mut matrix, &solution)?;
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if let Some(message) = circuit.take_xspice_evaluation_error() {
            return Err(SimulationError::Circuit(format!(
                "Code-model evaluation failed: {message}"
            )));
        }
        let mut solution = if let Some(state) = lifecycle.as_mut() {
            engine.finalize_dc_sweep_candidate(
                netlist,
                &mut circuit,
                &mut matrix,
                solution,
                state,
                abort,
            )?
        } else {
            solution
        };
        let drops = circuit.dc_voltage_drops(&solution);
        if let Some(linearize) = linearize {
            linearize(
                &engine,
                &mut circuit,
                &mut matrix,
                DcObservation {
                    solution: &solution,
                    drops: &drops,
                },
            )?;
        }
        // The converged point is the held equilibrium (S1): kept, so a sweep's
        // next point starts from it, and checked for converter inputs sitting
        // on a decision boundary (S5(c)).
        let findings = engine.hold_equilibrium(&mut circuit, &solution)?;
        match lifecycle.as_mut() {
            Some(state) => state
                .held_findings
                .note(&circuit, state.sweep_value, findings),
            None => findings.report(&circuit, super::CapabilityAnalysis::Op, None),
        }

        // Build result
        let mut result = SimulationResult::new(circuit.num_nodes(), circuit.num_branches());

        // Populate node names from circuit (results include actual net names)
        let sorted_names = circuit.node_names_sorted();
        let branch_names = circuit.branch_names_sorted();
        result.node_names = std::iter::once("0".to_string()) // Ground is node 0
            .chain(sorted_names)
            .collect();
        result.branch_names = branch_names;
        result.branch_names.truncate(public_branches);

        populate_public_dc_solution(&circuit, &solution, &mut result)?;
        result.branch_currents.truncate(public_branches);
        let device_op_report = Self::populate_dc_observables(
            netlist,
            &mut circuit,
            &solution,
            &drops,
            &mut result,
            None,
        )?;
        if stands_alone {
            result.power = Some(super::transient::power_balance(
                &mut circuit,
                &solution,
                &device_op_report,
            ));
        }
        circuit.append_passive_names(&mut result.branch_names);
        circuit.project_dc_passive_currents(&solution, &mut result.branch_currents, &drops);
        engine.ensure_result_values(dc_result_value_count(&result, &device_op_report))?;
        if let Some(state) = lifecycle.as_mut() {
            state.accept_public_point(netlist, &mut circuit, abort)?;
            state.carry_accepted_state(&circuit)?;
        } else {
            circuit
                .accept_veriloga_analysis_point()
                .map_err(SimulationError::Circuit)?;
            Self::deliver_accepted_analog_tasks(
                &mut circuit,
                abort,
                crate::ModelFinishPoint::OperatingPoint,
            )?;
        }

        // The warm-start vector addresses the original elaborated layout.
        // The extra retry rows have no persistent state.
        solution.truncate(public_size);
        Ok(DcOperatingPointState {
            result,
            drops,
            report: device_op_report,
            solution,
        })
    }

    /// A controlled source can create a common mode that independent
    /// drives cannot predict. Repair a failing physical KCL check before
    /// publication. Only memoryless circuits can qualify. Current rows
    /// append after the original unknowns, so the old solution seeds the
    /// same operating point and all previously bound probes still refer
    /// to the same ordinals. The extra rows stay internal to the solver.
    fn correct_dc_link_currents(
        &self,
        netlist: &Netlist,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        solution: &mut Vec<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<bool, SimulationError> {
        if self.config.resolved_numerical_policy().nonlinear
            != crate::config::NonlinearPolicy::Native
        {
            return Ok(false);
        }
        let Some(audit) = circuit.recondition_dc_loads(
            solution,
            self.current_abstol(),
            self.config.resource_limits.max_matrix_unknowns,
            abort,
        )?
        else {
            return Ok(false);
        };
        *matrix = self.build_matrix(circuit)?;
        circuit.link_indices(matrix);
        solution.resize(circuit.matrix_size(), 0.);
        abort.observe_phase(crate::abort_signal::EnginePhase::OperatingPoint);
        let timer = self.operating_point_timer();
        let corrected = self.solve_dc_operating_point_with_startup_and_abort(
            netlist,
            circuit,
            matrix,
            DcOpStartup::PreviousSolution(solution),
            abort,
        );
        self.record_operating_point_time(timer);
        abort.observe_phase(crate::abort_signal::EnginePhase::Analysis);
        *solution = corrected?;
        audit.verify(circuit, solution)?;
        Ok(true)
    }

    /// Run DC sweep analysis
    ///
    /// Sweeps one source through a range of values, solving DC at each point.
    /// Returns a vector of (sweep_value, solution) pairs.
    pub fn run_dc_sweep(
        &self,
        netlist: &Netlist,
        source_name: &str,
        start: Value,
        stop: Value,
        step: Value,
    ) -> Result<Vec<(Value, SimulationResult)>, SimulationError> {
        self.run_dc_sweep_with_abort(netlist, source_name, start, stop, step, &NoAbort)
    }

    /// Two-source DC sweep: the first (inner) source sweeps fully at every
    /// value of the second (outer) source, ngspice-style; results are the
    /// inner sweeps concatenated in outer order, each point tagged with the
    /// inner sweep value. With no second sweep this is a plain DC sweep.
    ///
    /// The outer source must be a top-level independent source (or `TEMP`).
    pub fn run_dc_sweep2_with_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        range: DcSweepRange,
        sweep2: Option<&crate::netlist::DcSecondSweep>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(Value, SimulationResult)>, SimulationError> {
        self.run_dc_sweep2_with_report_and_abort(netlist, source_name, range, sweep2, abort)
            .map(|points| {
                points
                    .into_iter()
                    .map(|point| (point.sweep_value, point.result))
                    .collect()
            })
    }

    /// Two-source DC sweep that preserves per-point device operating reports.
    pub(crate) fn run_dc_sweep2_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        range: DcSweepRange,
        sweep2: Option<&crate::netlist::DcSecondSweep>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        let DcSweepRange { start, stop, step } = range;
        let primary = crate::netlist::DcSweepSpec::linear(start, stop, step);
        self.run_dc_sweep2_spec_with_report_and_abort(netlist, source_name, &primary, sweep2, abort)
    }

    /// Two-source DC sweep using the full `.DC` sweep specification for
    /// non-linear sweep modes such as LIST, DEC, and OCT.
    pub fn run_dc_sweep2_spec_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        primary: &crate::netlist::DcSweepSpec,
        sweep2: Option<&crate::netlist::DcSecondSweep>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        self.run_dc_sweep2_spec_with_linearization_and_abort(
            netlist,
            source_name,
            primary,
            sweep2.map_or(&[][..], std::slice::from_ref),
            None,
            DcRetention::Full,
            &mut [],
            abort,
        )
    }

    /// A DC sweep over any number of sources. `outer` lists the sources after
    /// the first, nearest it first: each one sweeps fully at every value of
    /// the next, so the last is the outermost. Points come in that order,
    /// the first source varying fastest, as Xyce and LTspice order them.
    pub fn run_nested_dc_sweep_spec_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        primary: &crate::netlist::DcSweepSpec,
        outer: &[crate::netlist::DcSecondSweep],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        self.run_dc_sweep2_spec_with_linearization_and_abort(
            netlist,
            source_name,
            primary,
            outer,
            None,
            DcRetention::Full,
            &mut [],
            abort,
        )
    }

    /// Run a DC sweep as [`Self::run_dc_sweep2_spec_with_report_and_abort`]
    /// does, keeping of each point only the operating-point observables and
    /// device values the deck's save list names, so a large circuit's sweep
    /// does not hold every device's lead currents, powers and parameters at
    /// every point. A deck with no save list, one saving everything, or one
    /// whose DC measurements, assertions or printed outputs read the sweep
    /// keeps them all.
    pub fn run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        primary: &crate::netlist::DcSweepSpec,
        sweep2: Option<&crate::netlist::DcSecondSweep>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        self.run_dc_sweep2_spec_with_linearization_and_abort(
            netlist,
            source_name,
            primary,
            sweep2.map_or(&[][..], std::slice::from_ref),
            None,
            DcRetention::IndexedSaves,
            &mut [],
            abort,
        )
    }

    /// [`Self::run_nested_dc_sweep_spec_with_report_and_abort`], keeping of
    /// each point only what the deck's save list names, as
    /// [`Self::run_dc_sweep2_spec_keeping_saves_with_report_and_abort`] does.
    pub fn run_nested_dc_sweep_spec_keeping_saves_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        primary: &crate::netlist::DcSweepSpec,
        outer: &[crate::netlist::DcSecondSweep],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        self.run_dc_sweep2_spec_with_linearization_and_abort(
            netlist,
            source_name,
            primary,
            outer,
            None,
            DcRetention::IndexedSaves,
            &mut [],
            abort,
        )
    }

    /// [`Self::run_nested_dc_sweep_spec_with_report_and_abort`], with
    /// `linearize` run against every converged point before it is accepted,
    /// and of each point only what the deck's save list names when
    /// a saved output mode is requested.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::engine) fn run_dc_sweep2_spec_with_linearization_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        primary: &crate::netlist::DcSweepSpec,
        outer: &[crate::netlist::DcSecondSweep],
        mut linearize: Option<DcSweepLinearization<'_, '_>>,
        retention: DcRetention,
        bindings: &mut [(String, Vec<Value>)],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        self.reset_convergence_quality();
        let Some(sweep2) = outer.first() else {
            return self.run_dc_sweep_spec_with_linearization_and_abort(
                netlist,
                source_name,
                primary,
                linearize,
                retention,
                bindings,
                abort,
            );
        };

        let engine = self.resolved_for_netlist(netlist);
        let outer_points = bounded_dc_sweep_points(&engine, &sweep2.spec(), abort)?;
        if outer_points.is_empty() {
            return Err(SimulationError::Circuit(
                "Invalid second-source sweep parameters".to_string(),
            ));
        }
        let inner_points = bounded_dc_sweep_points(&engine, primary, abort)?;
        if inner_points.is_empty() {
            return Err(SimulationError::Circuit(
                "Invalid primary sweep parameters".to_string(),
            ));
        }
        // Every source beyond the second holds each of its values for one
        // complete sweep of the sources inside it.
        let mut level_points = vec![outer_points];
        for sweep in &outer[1..] {
            let points = bounded_dc_sweep_points(&engine, &sweep.spec(), abort)?;
            if points.is_empty() {
                return Err(SimulationError::Circuit(format!(
                    "Invalid sweep parameters for DC source '{}'",
                    sweep.source
                )));
            }
            level_points.push(points);
        }
        let total_point_count = level_points
            .iter()
            .try_fold(inner_points.len(), |count, points| {
                count.checked_mul(points.len())
            })
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "Nested DC sweep point count overflows the platform address space".to_string(),
                )
            })?;
        let mut lifecycle = DcSweepLifecycle::new(total_point_count, bindings)?;
        lifecycle.kept = DcSweepKept::of(netlist, retention);
        lifecycle.restart = primary.restart;
        lifecycle.sweep_label = sweep2.source.clone();

        let primary_variable = self.dc_sweep_variable(netlist, source_name)?;
        let defer = netlist.source_text.is_some()
            && !matches!(primary_variable, DcSweepVariable::Source(_));
        let mut has_temperature = matches!(primary_variable, DcSweepVariable::Temperature);
        let mut levels = Vec::with_capacity(outer.len());
        for (sweep, points) in outer.iter().zip(level_points) {
            let variable = self.dc_sweep_variable(netlist, &sweep.source)?;
            if matches!(variable, DcSweepVariable::Temperature) {
                if has_temperature {
                    return Err(SimulationError::Circuit(
                        "A DC sweep can sweep the temperature only once".to_string(),
                    ));
                }
                has_temperature = true;
            }
            if let DcSweepVariable::Parameter(name) = &variable
                && !name.contains(':')
                && netlist.source_text.is_some()
                && !netlist.params.has_any_parameter_binding(name)
            {
                return Err(SimulationError::Circuit(format!(
                    "DC sweep parameter '{name}' is not bound to any netlist expression"
                )));
            }
            levels.push(DcOuterLevel { variable, points });
        }

        let outer_count = total_point_count / inner_points.len();
        let mut results = Vec::new();
        let mut retained_values = 0usize;
        let mut coordinate = vec![0usize; levels.len()];
        for _ in 0..outer_count {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (swept, outer_temperature) =
                engine.dc_outer_point_netlist(netlist, &levels, &coordinate, defer, abort)?;
            let outer_temperature_engine = match outer_temperature {
                Some(celsius) => Some(self.temperature_point_engine(&swept, celsius)?),
                None => None,
            };
            let inner = outer_temperature_engine
                .as_ref()
                .unwrap_or(self)
                .run_dc_sweep_points_with_lifecycle_and_abort(
                    &swept,
                    source_name,
                    &inner_points,
                    &mut lifecycle,
                    linearize.as_deref_mut(),
                    abort,
                )?;
            retained_values = inner.iter().fold(retained_values, |total, point| {
                total.saturating_add(dc_sweep_point_value_count(point))
            });
            engine.ensure_result_values(retained_values)?;
            results.extend(inner);
            if lifecycle.finished {
                break;
            }
            // The source nearest the first moves fastest.
            for (index, level) in coordinate.iter_mut().zip(&levels) {
                *index += 1;
                if *index < level.points.len() {
                    break;
                }
                *index = 0;
            }
        }
        lifecycle.finish(&mut results, &engine, abort)?;
        Ok(results)
    }

    /// Bind the entire outer coordinate together. An intermediate combination
    /// with some parameters still at their authored defaults need not be a
    /// valid circuit. A parameter or temperature sweep on the inside supplies
    /// the last binding at its own replay. An independent source on the inside
    /// needs the outer deck materialized here, once for the whole inner sweep.
    fn dc_outer_point_netlist(
        &self,
        netlist: &Netlist,
        levels: &[DcOuterLevel],
        coordinate: &[usize],
        defer: bool,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, Option<Value>), SimulationError> {
        let mut parameters = Vec::new();
        let mut devices = Vec::new();
        let mut temperature = None;
        for (level, &index) in levels.iter().zip(coordinate) {
            let value = level.points[index];
            match &level.variable {
                DcSweepVariable::Temperature => {
                    if !value.is_finite() || value <= -273.15 {
                        return Err(SimulationError::Circuit(
                            "Run temperature must be finite and above absolute zero".into(),
                        ));
                    }
                    temperature = Some(value);
                    parameters.push(("TEMP".to_owned(), value));
                }
                DcSweepVariable::Parameter(name) => {
                    if let Some((device, parameter)) = name.rsplit_once(':') {
                        devices.push((device.to_owned(), parameter.to_owned(), value));
                    } else {
                        parameters.push((name.to_ascii_uppercase(), value));
                    }
                }
                DcSweepVariable::Source(_) => {}
            }
        }
        let mut swept = if parameters.is_empty() {
            netlist.clone()
        } else if defer {
            let mut swept = netlist.clone();
            let mut retained = netlist.ast_overlay().parameters.clone();
            retained.extend(parameters);
            swept.retain_overlay_parameters(retained);
            swept
        } else {
            self.replay_sweep_parameters(netlist, &parameters, None, None, abort)?
                .0
        };
        if let Some(celsius) = temperature {
            super::step::apply_temperature_scalars(&mut swept, celsius);
        }
        // Device and source bindings override the evaluated cards. Applying
        // them must never trigger a separate parse with a partial coordinate.
        Self::apply_device_parameter_overrides_with_abort(&mut swept, &devices, abort)?;
        for (level, &index) in levels.iter().zip(coordinate).rev() {
            if let DcSweepVariable::Source(name) = &level.variable {
                Self::override_independent_source_dc(&mut swept, name, level.points[index])?;
            }
        }
        Ok((swept, temperature))
    }

    /// The engine that solves a temperature-sweep point. The swept value is the
    /// analysis variable, so it sets the circuit temperature even for a caller
    /// that resolved its configuration up front (the command line folds `.temp`
    /// and `--temp` in once); every other resolved policy is kept.
    pub(super) fn temperature_point_engine(
        &self,
        point: &Netlist,
        celsius: Value,
    ) -> Result<Self, SimulationError> {
        let config = self.frequency_row_config(point, Some(celsius), None);
        Ok(self.try_sweep_engine(config, Some(celsius + 273.15))?)
    }

    /// Set the DC operating value of one independent source.
    fn override_independent_source_dc(
        netlist: &mut Netlist,
        source_name: &str,
        value: Value,
    ) -> Result<(), SimulationError> {
        use crate::netlist::ElementKind;
        for element in &mut netlist.elements {
            if element.name.eq_ignore_ascii_case(source_name) {
                let multiplier = element.current_source_multiplier();
                return match &mut element.kind {
                    ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
                        spec.set_dc_value(checked_sweep_level(source_name, value, multiplier)?);
                        // The inner sweep can replay the root source. Keep this
                        // binding over the replay, including any source-only plan.
                        netlist.retain_device_parameter(
                            (source_name.to_ascii_uppercase(), "DC".into()),
                            value,
                        );
                        Ok(())
                    }
                    _ => Err(SimulationError::Circuit(format!(
                        "DC sweep source '{}' must be an independent source",
                        source_name
                    ))),
                };
            }
        }
        if source_name.contains('.') {
            // A subcircuit card is shared by every instance. Resolve the
            // flattened source at each build, including parameter replays.
            netlist.retain_flattened_dc_source(source_name.to_ascii_uppercase(), value);
            return Ok(());
        }
        Err(SimulationError::Circuit(format!(
            "DC sweep source not found: {}",
            source_name
        )))
    }

    pub fn run_dc_sweep_with_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        start: Value,
        stop: Value,
        step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(Value, SimulationResult)>, SimulationError> {
        self.run_dc_sweep_with_report_and_abort(netlist, source_name, start, stop, step, abort)
            .map(|points| {
                points
                    .into_iter()
                    .map(|point| (point.sweep_value, point.result))
                    .collect()
            })
    }

    /// Run a DC sweep and return per-point device operating reports alongside
    /// the solved node/branch vectors.
    pub fn run_dc_sweep_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        start: Value,
        stop: Value,
        step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        self.reset_convergence_quality();
        let spec = crate::netlist::DcSweepSpec::linear(start, stop, step);
        self.run_dc_sweep_spec_with_report_and_abort(netlist, source_name, &spec, abort)
    }

    /// Run a DC sweep from an already parsed sweep specification.
    pub(crate) fn run_dc_sweep_spec_with_report_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        spec: &crate::netlist::DcSweepSpec,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        self.run_dc_sweep_spec_with_linearization_and_abort(
            netlist,
            source_name,
            spec,
            None,
            DcRetention::Full,
            &mut [],
            abort,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_dc_sweep_spec_with_linearization_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        spec: &crate::netlist::DcSweepSpec,
        linearize: Option<DcSweepLinearization<'_, '_>>,
        retention: DcRetention,
        bindings: &mut [(String, Vec<Value>)],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        let run_scope = crate::abort_signal::ModelRunSignal::if_needed(abort);
        let abort: &dyn AbortSignal = run_scope.as_ref().map_or(abort, |scope| scope);
        Self::ensure_model_run_active(abort)?;
        let engine = self.resolved_for_netlist(netlist);
        let sweep_points = bounded_dc_sweep_points(&engine, spec, abort)?;
        if sweep_points.is_empty() {
            return Err(SimulationError::Circuit(
                "Invalid sweep parameters".to_string(),
            ));
        }
        let mut lifecycle = DcSweepLifecycle::new(sweep_points.len(), bindings)?;
        lifecycle.kept = DcSweepKept::of(netlist, retention);
        lifecycle.restart = spec.restart;
        let mut results = self.run_dc_sweep_points_with_lifecycle_and_abort(
            netlist,
            source_name,
            &sweep_points,
            &mut lifecycle,
            linearize,
            abort,
        )?;
        lifecycle.finish(&mut results, &engine, abort)?;
        Ok(results)
    }

    fn run_dc_sweep_points_with_lifecycle_and_abort(
        &self,
        netlist: &Netlist,
        source_name: &str,
        sweep_points: &[Value],
        lifecycle: &mut DcSweepLifecycle<'_>,
        mut linearize: Option<DcSweepLinearization<'_, '_>>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        if lifecycle.restart {
            return self.run_dc_restart_points(
                netlist,
                source_name,
                sweep_points,
                lifecycle,
                linearize,
                abort,
            );
        }

        if source_name.eq_ignore_ascii_case("TEMP") || source_name.eq_ignore_ascii_case("TEMPER") {
            let engine = self.resolved_for_netlist(netlist);
            lifecycle.sweep_label = "TEMP".to_owned();
            let mut results =
                Vec::with_capacity(sweep_points.len().min(DC_SWEEP_RESULT_PREALLOC_LIMIT));
            let mut retained_values = 0usize;
            for &sweep_value in sweep_points {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                // Replay the original seed at each temperature. A .DC point
                // is part of one run, unlike a separate .STEP trial.
                let (swept, _) = self.step_temperature_netlist(netlist, sweep_value, abort)?;
                let point_engine = self.temperature_point_engine(&swept, sweep_value)?;
                lifecycle.sweep_value = sweep_value;
                let (result, device_op_report) = point_engine
                    .run_dc_op_with_startup_and_lifecycle_report_and_abort(
                        &swept,
                        DcOpStartup::Automatic {
                            use_hints: lifecycle.next_public_point == 0,
                        },
                        Some(&mut *lifecycle),
                        rebuilt_point(&mut linearize, &swept, None)
                            .as_mut()
                            .map(|point| point as _),
                        abort,
                    )?;
                let mut point = DcSweepPointResult {
                    sweep_value,
                    result,
                    device_op_report,
                };
                if let Some(kept) = &lifecycle.kept {
                    kept.keep(&mut point);
                }
                retained_values =
                    retained_values.saturating_add(dc_sweep_point_value_count(&point));
                engine.ensure_result_values(retained_values)?;
                results.push(point);
                if lifecycle.finished {
                    break;
                }
            }
            return Ok(results);
        }

        if Self::netlist_has_numeric_parameter(netlist, source_name) {
            return self.run_dc_parameter_sweep_spec_with_report_and_abort(
                netlist,
                source_name,
                sweep_points,
                lifecycle,
                linearize,
                abort,
            );
        }

        if let Some(device_parameter) = self.dc_sweep_parameter_override(netlist, source_name)? {
            return self.run_dc_parameter_sweep_spec_with_report_and_abort(
                netlist,
                &device_parameter,
                sweep_points,
                lifecycle,
                linearize,
                abort,
            );
        }

        self.run_dc_source_points_with_lifecycle_and_abort(
            netlist,
            DcSourcePoints {
                name: source_name,
                levels: sweep_points,
                coordinates: sweep_points,
            },
            lifecycle,
            linearize,
            abort,
        )
    }

    fn run_dc_source_points_with_lifecycle_and_abort(
        &self,
        netlist: &Netlist,
        points: DcSourcePoints<'_>,
        lifecycle: &mut DcSweepLifecycle<'_>,
        mut linearize: Option<DcSweepLinearization<'_, '_>>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        let engine = self.resolved_for_netlist(netlist);
        let DcSourcePoints {
            name: source_name,
            levels: sweep_points,
            coordinates,
        } = points;
        debug_assert_eq!(coordinates.len(), sweep_points.len());
        // Choose the resistor layout once for all source values, before
        // resolving branch references and freezing the matrix structure.
        let built = engine.build_circuit_for_analysis(
            netlist,
            &[],
            None,
            None,
            Some(super::builder::BranchRequest::DcSweep(
                crate::circuit::DcSourceSweep::Single(source_name, sweep_points),
            )),
            abort,
        )?;
        let mut circuit = built.circuit;
        engine.apply_dc_mode_sources(netlist, &mut circuit);
        circuit.allocate_dc_line_branches();
        // Every point of this sweep publishes the same namespace, so a card
        // naming an event-only net is refused once, before the first point,
        // rather than once per point after the fact.
        Self::refuse_authored_event_only_dc_voltages(netlist, &circuit, OutputAnalysisKind::Dc)?;

        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Dc)?;
        if lifecycle.next_public_point == 0 {
            circuit.begin_veriloga_dc_analysis()
        } else {
            circuit.prepare_veriloga_analysis_continuation(0)
        }
        .map_err(SimulationError::Circuit)?;
        lifecycle.restore_rebuilt_point_start(&mut circuit, abort)?;
        // One start per sweep: every point after it continues from the
        // previous point's held equilibrium (S6). A continued two-source sweep
        // also takes the outer point's last equilibrium into this circuit.
        #[cfg(feature = "veriloga")]
        lifecycle.start_mixed_point(&mut circuit)?;

        // Find source index (case-insensitive comparison - SPICE standard)
        let source_name_upper = source_name.to_uppercase();
        let parallel = !built.parallel_sources.is_empty();
        let matches = |name: &str| {
            name.to_uppercase() == source_name_upper
                || (parallel
                    && built
                        .parallel_sources
                        .get(name)
                        .is_some_and(|owner| owner.to_uppercase() == source_name_upper))
        };
        // Retain each stamp's own multiplier and waveform for retry and restore.
        let voltage = &mut circuit.voltage_sources;
        let current = &mut circuit.current_sources;
        let selected = DcSweepSource::capture(
            voltage
                .names
                .iter()
                .enumerate()
                .filter(|(_, name)| matches(name))
                .map(|(index, _)| DcSweepSource::Voltage {
                    index,
                    original_value: voltage.dc_values[index],
                    original_source_spec: voltage.source_specs[index].take(),
                }),
            parallel,
        )
        .or_else(|| {
            DcSweepSource::capture(
                current
                    .names
                    .iter()
                    .enumerate()
                    .filter(|(_, name)| matches(name))
                    .map(|(index, _)| DcSweepSource::Current {
                        index,
                        multiplier: current.dc_multipliers.get(&index).copied().unwrap_or(1.0),
                        original_value: current.dc_values[index],
                        original_source_spec: current.source_specs[index].take(),
                    }),
                parallel,
            )
        });
        let sweep_source = if let Some(source) = selected {
            source
        } else if let Some(index) = {
            // An electronic load's setpoint is the private voltage source
            // that carries its value and waveform.
            let holder = format!("V{source_name_upper}#WAVE");
            circuit
                .voltage_sources
                .names
                .iter()
                .position(|n| n.to_uppercase() == holder)
        } {
            DcSweepSource::Voltage {
                index,
                original_value: circuit.voltage_sources.dc_values[index],
                original_source_spec: circuit.voltage_sources.source_specs[index].take(),
            }
        } else {
            return Err(SimulationError::Circuit(format!(
                "Source not found: {}",
                source_name
            )));
        };

        // Ground-only circuits can still have independent current sources.
        // Resolve the requested axis before publishing even an empty result.
        if circuit.matrix_size() == 0 {
            engine.ensure_result_shape(sweep_points.len(), 2)?;
            let mut results = Vec::with_capacity(sweep_points.len());
            let mut matrix = Self::model_observation_matrix()?;
            circuit.link_indices(&matrix);
            for (&level, &value) in sweep_points.iter().zip(coordinates) {
                sweep_source.set_value(&mut circuit, level)?;
                lifecycle.sweep_value = value;
                let (initial_step, final_step) = lifecycle.flags()?;
                circuit
                    .prepare_veriloga_dc_analysis_point(initial_step, final_step)
                    .map_err(SimulationError::Circuit)?;
                engine.finalize_dc_sweep_candidate(
                    netlist,
                    &mut circuit,
                    &mut matrix,
                    Vec::new(),
                    lifecycle,
                    abort,
                )?;
                lifecycle.accept_public_point(netlist, &mut circuit, abort)?;
                results.push(DcSweepPointResult {
                    sweep_value: value,
                    result: Self::build_empty_dc_result(),
                    device_op_report: crate::circuit::DeviceOpReport::default(),
                });
                if lifecycle.finished {
                    break;
                }
            }
            lifecycle.carry_accepted_state(&circuit)?;
            return Ok(results);
        }

        // Build matrix structure (done once)
        let matrix = engine.build_matrix(&circuit)?;
        circuit.link_indices(&matrix);
        let mut matrix = matrix;

        let sorted_node_names = circuit.node_names_sorted();
        let branch_names = circuit.branch_names_sorted();
        let projection = lifecycle
            .kept
            .as_ref()
            .filter(|kept| kept.export)
            .and_then(|_| {
                saved::SavedVoltages::resolve(&circuit, &sorted_node_names, &netlist.saves)
            });
        let mut saved = lifecycle
            .kept
            .as_ref()
            .filter(|_| projection.is_none())
            .map(|_| SavedLayout::new(&circuit, &netlist.saves));

        let node_hints = if lifecycle.next_public_point == 0 {
            self.collect_node_voltage_hints(netlist, &circuit)
        } else {
            StartupVoltageHints::default()
        };

        let sweep_result = (|| -> Result<Vec<DcSweepPointResult>, SimulationError> {
            let mut results =
                Vec::with_capacity(sweep_points.len().min(DC_SWEEP_RESULT_PREALLOC_LIMIT));
            let mut retained_values = 0usize;

            // Use previous solution as initial guess for next point.
            // For the first point, apply .NODESET/.IC hints if present.
            let mut prev_solution: Option<Vec<Value>> = None;
            // Only the first point solves the circuit as `netlist` built it.
            let mut rebuilt = true;
            let mut prev_sweep_value: Option<Value> = None;
            let mut dc_sweep_subdivisions = 2;

            for (&sweep_value, &coordinate) in sweep_points.iter().zip(coordinates) {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                lifecycle.sweep_value = coordinate;
                let (analysis_initial_step, analysis_final_step) = lifecycle.flags()?;
                circuit
                    .prepare_veriloga_dc_analysis_point(analysis_initial_step, analysis_final_step)
                    .map_err(SimulationError::Circuit)?;
                // Update source value.
                sweep_source.set_value(&mut circuit, sweep_value)?;
                engine.ensure_dc_paths_to_ground(&circuit)?;
                // This sweep solves its points itself, so it owes the
                // per-point reset the operating-point solve does.
                circuit.clear_xspice_evaluation_warning();

                // Solve DC at this point
                // Key optimization: use previous solution as initial guess for faster convergence
                let solution =
                    if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                        if let Some(seed) = prev_solution.as_deref() {
                            let previous_value = prev_sweep_value.unwrap_or(sweep_value);
                            let start_state = circuit.nonlinear_state_snapshot();
                            match engine.solve_nonlinear_with_guess_and_abort(
                                &mut circuit,
                                &mut matrix,
                                Some(seed),
                                abort,
                            ) {
                                Ok(solution) => {
                                    dc_sweep_subdivisions = 2;
                                    solution
                                }
                                Err(_) => {
                                    circuit.restore_nonlinear_state(start_state.clone());
                                    sweep_source.set_value(&mut circuit, previous_value)?;
                                    match engine.solve_nonlinear_dc_sweep_target_with_substeps(
                                        &mut circuit,
                                        &mut matrix,
                                        DcSweepSegment {
                                            sweep_source: &sweep_source,
                                            from_value: previous_value,
                                            to_value: sweep_value,
                                            seed,
                                        },
                                        DcSubstepPolicy {
                                            min_subdivisions: dc_sweep_subdivisions,
                                            target_initial_step: analysis_initial_step,
                                            target_final_step: analysis_final_step,
                                        },
                                        abort,
                                    ) {
                                        Ok((solution, subdivisions)) => {
                                            dc_sweep_subdivisions = subdivisions;
                                            solution
                                        }
                                        Err(substep_error) => {
                                            if abort.is_aborted() {
                                                return Err(substep_error);
                                            }

                                            circuit.restore_nonlinear_state(start_state);
                                            sweep_source.set_value(&mut circuit, sweep_value)?;
                                            // Startup hints belong only to the first public
                                            // point, including when continuation recovery
                                            // needs a fresh numerical guess later in the sweep.
                                            let fresh_attempt = engine
                                                .solve_nonlinear_with_node_hints_and_abort(
                                                    &mut circuit,
                                                    &mut matrix,
                                                    &StartupVoltageHints::default(),
                                                    abort,
                                                );
                                            if let Ok(solution) = fresh_attempt {
                                                dc_sweep_subdivisions = 2;
                                                solution
                                            } else {
                                                return Err(substep_error);
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            engine.solve_nonlinear_with_node_hints_and_abort(
                                &mut circuit,
                                &mut matrix,
                                &node_hints,
                                abort,
                            )?
                        }
                    } else {
                        if abort.is_aborted() {
                            return Err(SimulationError::Aborted);
                        }
                        engine.solve_linear_with_abort(&mut circuit, &mut matrix, abort)?
                    };
                let solution =
                    if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                        engine
                            .dc_static_probe_polished_solution(&mut circuit, &mut matrix, &solution)
                            .unwrap_or(solution)
                    } else {
                        solution
                    };
                let mut solution = solution;
                if linearize.is_none()
                    && engine.correct_dc_link_currents(
                        netlist,
                        &mut circuit,
                        &mut matrix,
                        &mut solution,
                        abort,
                    )?
                {
                    // Nodal resistor indices have changed. Resolve the saves
                    // again while preserving the sweep's public branch layout.
                    // Conditioning changes branch indices, never the node IDs.
                    if saved.is_some() {
                        saved = Some(SavedLayout::new(&circuit, &netlist.saves));
                    }
                }
                engine.settle_and_check_dc_solution(
                    &mut circuit,
                    &mut matrix,
                    &mut solution,
                    abort,
                )?;
                engine.settle_simprobes(
                    &mut circuit,
                    &mut matrix,
                    &mut solution,
                    Engine::try_observe_dc_operating_point,
                    |circuit, matrix, from| {
                        let solution = engine.solve_nonlinear_with_guess_and_abort(
                            circuit,
                            matrix,
                            Some(from),
                            abort,
                        )?;
                        let mut solution = engine
                            .dc_static_probe_polished_solution(circuit, matrix, &solution)
                            .unwrap_or(solution);
                        engine.settle_and_check_dc_solution(
                            circuit,
                            matrix,
                            &mut solution,
                            abort,
                        )?;
                        Ok(solution)
                    },
                )?;
                if circuit.has_nonlinear_devices() || !circuit.generic_switches.is_empty() {
                    engine.try_observe_dc_operating_point(&mut circuit, &mut matrix, &solution)?;
                }

                if let Some(message) = circuit.take_xspice_evaluation_error() {
                    return Err(SimulationError::Circuit(format!(
                        "Code-model evaluation failed: {message}"
                    )));
                }
                let solution = engine.finalize_dc_sweep_candidate(
                    netlist,
                    &mut circuit,
                    &mut matrix,
                    solution,
                    lifecycle,
                    abort,
                )?;
                let drops = if projection
                    .as_ref()
                    .is_none_or(|p| p.may_read_difference(&solution))
                {
                    circuit.dc_voltage_drops(&solution)
                } else {
                    Default::default()
                };
                if let Some(linearize) = linearize.as_deref_mut() {
                    linearize(
                        DcSweepPoint {
                            engine: &engine,
                            deck: netlist,
                            drops: &drops,
                            rebuilt,
                            moved: &[],
                        },
                        &mut circuit,
                        &mut matrix,
                        &solution,
                    )?;
                }
                rebuilt = false;
                // The point's held equilibrium, which the next point starts
                // from (S6).
                let findings = engine.hold_equilibrium(&mut circuit, &solution)?;
                lifecycle
                    .held_findings
                    .note(&circuit, lifecycle.sweep_value, findings);

                let (result, device_op_report) = if let Some(projection) = &projection {
                    (projection.project(&solution, &drops)?, Default::default())
                } else {
                    // Build result
                    let mut result =
                        SimulationResult::new(circuit.num_nodes(), circuit.num_branches());
                    result.node_names = std::iter::once("0".to_string())
                        .chain(sorted_node_names.iter().cloned())
                        .collect();
                    result.branch_names = branch_names.clone();
                    populate_public_dc_solution(&circuit, &solution, &mut result)?;
                    result.branch_currents.truncate(branch_names.len());
                    let device_op_report = Self::populate_dc_observables(
                        netlist,
                        &mut circuit,
                        &solution,
                        &drops,
                        &mut result,
                        saved.as_ref(),
                    )?;
                    circuit.append_passive_names(&mut result.branch_names);
                    circuit.project_dc_passive_currents(
                        &solution,
                        &mut result.branch_currents,
                        &drops,
                    );

                    (result, device_op_report)
                };

                let mut point = DcSweepPointResult {
                    sweep_value: coordinate,
                    result,
                    device_op_report,
                };
                if let Some(layout) = &mut saved {
                    layout.keep(&mut point);
                }
                retained_values =
                    retained_values.saturating_add(dc_sweep_point_value_count(&point));
                engine.ensure_result_values(retained_values)?;
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                lifecycle.accept_public_point(netlist, &mut circuit, abort)?;
                results.push(point);
                if lifecycle.finished {
                    break;
                }
                prev_solution = Some(solution);
                prev_sweep_value = Some(sweep_value);
            }
            lifecycle.carry_accepted_state(&circuit)?;

            Ok(results)
        })();

        sweep_source.restore(&mut circuit);
        #[cfg(feature = "veriloga")]
        let sweep_result = sweep_result.map_err(|error| {
            circuit.refuse_coupled_loop_without_fixed_point(
                error,
                crate::identity::AnalysisKind::Dc,
                &matrix,
            )
        });

        // The sweep solves its own points rather than going through the
        // operating-point funnel, so it carries the same boundary.
        sweep_result.map_err(SimulationError::into_exhausted_circuit_error)
    }

    /// `RESTART=YES`: every point is exactly the operating point a standalone
    /// `.op` solves on the deck with the swept value applied — initialization
    /// re-run, no analog seed, no carried discrete or Verilog-A state.
    fn run_dc_restart_points(
        &self,
        netlist: &Netlist,
        source_name: &str,
        sweep_points: &[Value],
        lifecycle: &mut DcSweepLifecycle<'_>,
        mut linearize: Option<DcSweepLinearization<'_, '_>>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        let variable = self.dc_sweep_variable(netlist, source_name)?;
        let mut results =
            Vec::with_capacity(sweep_points.len().min(DC_SWEEP_RESULT_PREALLOC_LIMIT));
        let mut retained_values = 0usize;
        for &sweep_value in sweep_points {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let (swept, temperature_engine) =
                self.dc_sweep_point(netlist, &variable, sweep_value, abort)?;
            lifecycle.sweep_value = sweep_value;
            let (result, device_op_report) = temperature_engine
                .as_ref()
                .unwrap_or(self)
                .run_dc_op_with_startup_and_lifecycle_report_and_abort(
                    &swept,
                    DcOpStartup::Automatic { use_hints: true },
                    None,
                    rebuilt_point(&mut linearize, &swept, None)
                        .as_mut()
                        .map(|point| point as _),
                    abort,
                )?;
            lifecycle.next_public_point += 1;
            let mut point = DcSweepPointResult {
                sweep_value,
                result,
                device_op_report,
            };
            if let Some(kept) = &lifecycle.kept {
                kept.keep(&mut point);
            }
            retained_values = retained_values.saturating_add(dc_sweep_point_value_count(&point));
            self.ensure_result_values(retained_values)?;
            results.push(point);
        }
        Ok(results)
    }

    /// What a `.DC` card's swept name sets: the circuit temperature, a
    /// numeric design or device parameter, or an independent source's DC
    /// value, in that order of precedence.
    pub(crate) fn dc_sweep_variable(
        &self,
        netlist: &Netlist,
        source_name: &str,
    ) -> Result<DcSweepVariable, SimulationError> {
        Ok(
            if source_name.eq_ignore_ascii_case("TEMP")
                || source_name.eq_ignore_ascii_case("TEMPER")
            {
                DcSweepVariable::Temperature
            } else if Self::netlist_has_numeric_parameter(netlist, source_name) {
                DcSweepVariable::Parameter(source_name.to_owned())
            } else if let Some(parameter) =
                self.dc_sweep_parameter_override(netlist, source_name)?
            {
                DcSweepVariable::Parameter(parameter)
            } else {
                DcSweepVariable::Source(source_name.to_owned())
            },
        )
    }

    /// The unit of the values a `.DC` card sweeps `source_name` over:
    /// degrees Celsius for the temperature, volts or amperes for an
    /// independent source. `None` for a parameter, of the design, a part or
    /// a model, whatever letter its name starts with.
    pub fn dc_sweep_unit(
        &self,
        netlist: &Netlist,
        source_name: &str,
    ) -> Result<Option<&'static str>, SimulationError> {
        Ok(match self.dc_sweep_variable(netlist, source_name)? {
            DcSweepVariable::Temperature => Some("\u{b0}C"),
            DcSweepVariable::Parameter(_) => None,
            DcSweepVariable::Source(name) => {
                let card = name.rsplit('.').next().unwrap_or_default();
                match card.as_bytes().first() {
                    Some(b'V' | b'v') => Some("V"),
                    Some(b'I' | b'i') => Some("A"),
                    _ => None,
                }
            }
        })
    }

    /// The deck one independent DC sweep point solves, and for a temperature
    /// point the engine that solves it at that temperature.
    pub(crate) fn dc_sweep_point(
        &self,
        netlist: &Netlist,
        variable: &DcSweepVariable,
        sweep_value: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, Option<Self>), SimulationError> {
        Ok(match variable {
            DcSweepVariable::Temperature => {
                let (swept, _) = self.step_temperature_netlist(netlist, sweep_value, abort)?;
                let engine = self.temperature_point_engine(&swept, sweep_value)?;
                (swept, Some(engine))
            }
            DcSweepVariable::Parameter(parameter) => (
                self.replay_sweep_parameters(
                    netlist,
                    &[(parameter.clone(), sweep_value)],
                    None,
                    None,
                    abort,
                )?
                .0,
                None,
            ),
            DcSweepVariable::Source(source_name) => {
                let mut swept = netlist.clone();
                Self::override_independent_source_dc(&mut swept, source_name, sweep_value)?;
                (swept, None)
            }
        })
    }

    fn run_dc_parameter_sweep_spec_with_report_and_abort(
        &self,
        netlist: &Netlist,
        param_name: &str,
        sweep_points: &[Value],
        lifecycle: &mut DcSweepLifecycle<'_>,
        mut linearize: Option<DcSweepLinearization<'_, '_>>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<DcSweepPointResult>, SimulationError> {
        lifecycle.sweep_label = format!("parameter '{param_name}'");
        let mut results =
            Vec::with_capacity(sweep_points.len().min(DC_SWEEP_RESULT_PREALLOC_LIMIT));
        let mut any_binding = false;
        let mut retained_values = 0usize;
        // The first point reads the deck while observing what the parameter
        // reaches; a plan it proves gives every later point's deck.
        let mut plan = None;

        for (index, &sweep_value) in sweep_points.iter().enumerate() {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let planned = if index == 0 {
                let (deck, bindings, found) =
                    self.dc_parameter_sweep_start(netlist, param_name, sweep_value, abort)?;
                if bindings > 0
                    && linearize.is_none()
                    && let Some(reuse) = &found
                    && let Some((name, levels)) = reuse.source_levels(sweep_points, abort)?
                {
                    return self.run_dc_source_points_with_lifecycle_and_abort(
                        &deck,
                        DcSourcePoints {
                            name,
                            levels: &levels,
                            coordinates: sweep_points,
                        },
                        lifecycle,
                        None,
                        abort,
                    );
                }
                plan = found;
                Some((deck, bindings))
            } else {
                // A point the plan cannot read is read from the deck, as is
                // every point after it.
                match plan.as_ref().map(|plan| plan.point(sweep_value)) {
                    Some(Ok(deck)) => Some((deck, 0)),
                    Some(Err(_)) => {
                        plan = None;
                        None
                    }
                    None => None,
                }
            };
            let (swept, bindings) = match planned {
                Some(planned) => planned,
                None => self.replay_sweep_parameters(
                    netlist,
                    &[(param_name.to_owned(), sweep_value)],
                    None,
                    None,
                    abort,
                )?,
            };
            any_binding |= bindings > 0;
            // A moved current source enters the equations the `.sens`
            // residuals are assembled from, so its point counts as rebuilt.
            let moved = plan
                .as_ref()
                .filter(|plan| index > 0 && !plan.moves_current_source())
                .map(|plan| plan.moved());
            lifecycle.sweep_value = sweep_value;
            let (result, device_op_report) = self
                .run_dc_op_with_startup_and_lifecycle_report_and_abort(
                    &swept,
                    DcOpStartup::Automatic {
                        use_hints: lifecycle.next_public_point == 0,
                    },
                    Some(&mut *lifecycle),
                    rebuilt_point(&mut linearize, &swept, moved)
                        .as_mut()
                        .map(|point| point as _),
                    abort,
                )
                .map_err(|error| match error {
                    error @ SimulationError::ModelFinished(_)
                    | error @ SimulationError::Aborted
                    | error @ SimulationError::ResourceLimit(_)
                    | error @ SimulationError::Configuration(_) => error,
                    error => SimulationError::Circuit(format!(
                        "DC parameter sweep {param_name} = {sweep_value} failed: {error}"
                    )),
                })?;
            let mut point = DcSweepPointResult {
                sweep_value,
                result,
                device_op_report,
            };
            if let Some(kept) = &lifecycle.kept {
                kept.keep(&mut point);
            }
            retained_values = retained_values.saturating_add(dc_sweep_point_value_count(&point));
            self.ensure_result_values(retained_values)?;
            results.push(point);
            if lifecycle.finished {
                break;
            }
        }

        if netlist.source_text.is_some() && !any_binding {
            return Err(SimulationError::Circuit(format!(
                "DC sweep parameter '{}' is not bound to any netlist expression",
                param_name
            )));
        }

        Ok(results)
    }

    fn netlist_has_numeric_parameter(netlist: &Netlist, param_name: &str) -> bool {
        netlist
            .params
            .all_params()
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(param_name))
    }
}

/// Whether a card of `model`'s device type that leaves `parameter` out runs
/// it at the engine's default: one of the parameters a new card of that type
/// starts with, at the level the type's defaults are for.
fn model_parameter_has_default(model: &crate::netlist::ModelDef, parameter: &str) -> bool {
    // A level the card reads from an expression is not known here.
    if model
        .expr_params
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("LEVEL"))
    {
        return false;
    }
    let level = match model
        .params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("LEVEL"))
    {
        None => None,
        Some((_, level)) if level.fract() == 0.0 && *level >= 0.0 => Some(*level as u32),
        Some(_) => return false,
    };
    crate::library::card_defaults(&model.model_type, level)
        .and_then(|defaults| defaults.parameter(parameter))
        .is_some_and(|default| default.default.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Netlist;
    use crate::engine::SpiceDialect;

    fn xyce_engine() -> Engine {
        Engine::new(
            crate::engine::SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce),
        )
    }

    fn assert_voltage(result: &SimulationResult, node: &str, expected: Value) {
        let actual = result
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("missing voltage for node {node}"));
        assert!(
            (actual - expected).abs() <= 1.0e-10,
            "expected V({node})={expected:.17e}, got {actual:.17e}"
        );
    }

    #[test]
    fn changing_a_prepared_bias_retries_links_that_fail_physical_kcl() {
        // The low-voltage build has no reason to allocate current rows.
        // Moving the source after that build makes the drops sub-ulp.
        let deck = Netlist::parse(
            "prepared bias\nV1 rail 0 1\nV2 in 0 1\nR1 rail x 1\nR2 x y 1\nR3 y z 1\n\
             B1 z 0 I=1n*V(in)\nB2 z 0 I=100\nI1 0 z 100\n.end",
        )
        .unwrap();
        let timings = std::sync::Arc::new(crate::config::PhaseTimings::default());
        let engine = Engine::new(crate::engine::SimulationConfig {
            phase_timings: Some(timings.clone()),
            ..Default::default()
        });
        let mut prepared = PreparedDcCircuit::build(&engine, &deck, &NoAbort).unwrap();
        assert_eq!(prepared.0.num_branches(), 2);
        prepared.0.voltage_sources.dc_values[0] = 1e8;
        let (op, _) = prepared.solve(&engine, &deck, &NoAbort).unwrap();
        assert_eq!(timings.take().operating_points, 2);
        assert!((op.branch_current_named("V1").unwrap() + 1e-9).abs() < 1e-13);
        for name in ["I(R1)", "I(R2)", "I(R3)"] {
            assert!(
                (op.try_dc_observable_named(name).unwrap() - 1e-9).abs() < 1e-13,
                "{name}"
            );
        }
    }

    /// QSPICE, LTspice and Xyce hold each `.IC` node through the operating
    /// point. Xyce pins it (AugmentLinSys_IC): 7.10 prints V(m) = 0.3 for the
    /// divider. QSPICE, which the default dialect follows, ties it through
    /// 1 mOhm to a source at its value: V(m) = 0.3000014 (LTspice's 2 mOhm,
    /// 0.3000028). For the diode, where it alone would settle at 0.476 V,
    /// QSPICE prints V(g) = 0.2500000010, the 1 uA feeding it through the tie;
    /// where only a capacitor and a current source meet the node, 0.250000001.
    /// ngspice reads `.IC` only for a transient, so its `.op` solves the
    /// divider.
    #[test]
    fn an_operating_point_holds_its_ic_nodes_unless_the_dialect_is_ngspice() {
        let divider = "ic divider\nV1 a 0 2\nR1 a m 1k\nR2 m 0 1k\n.ic v(m)=0.3\n.op\n.end\n";
        // The divider is 1 V behind 500 Ohm, tied through 1 mOhm to 0.3 V.
        let tied_divider = (2.0e-3 * 1.0 + 1.0e3 * 0.3) / (2.0e-3 + 1.0e3);
        for (deck, node, pinned, tied) in [
            (divider, "m", 0.3, tied_divider),
            (
                "ic diode\nI1 0 g 1u\nC1 g 0 1p\nD1 g 0 dm\n.model dm d is=1e-14\n\
                 .ic v(g)=0.25\n.op\n.end\n",
                "g",
                0.25,
                0.25 + 1.0e-6 / 1.0e3,
            ),
            (
                "ic floating\nI1 0 g 1u\nC1 g 0 1p\n.ic v(g)=0.25\n.op\n.end\n",
                "g",
                0.25,
                0.25 + 1.0e-6 / 1.0e3,
            ),
        ] {
            let netlist = Netlist::parse(deck).unwrap();
            for (engine, held) in [(Engine::default(), tied), (xyce_engine(), pinned)] {
                let result = engine
                    .run_dc_op(&netlist)
                    .unwrap_or_else(|error| panic!("{deck}: {error}"));
                assert_voltage(&result, node, held);
            }
        }
        let netlist = Netlist::parse(divider).unwrap();
        let result = Engine::new(
            crate::engine::SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
        )
        .run_dc_op(&netlist)
        .unwrap();
        assert_voltage(&result, "m", 1.0);
    }

    /// QSPICE ties a `.IC` node through 1 mOhm to a source at its value:
    /// `V1 a 0 1; R1 a b R; .ic v(b)=0` prints V(b) = 1/(1 + 1000 R), 0.5 at
    /// R = 1 mOhm, 9.99000999e-4 at 1 Ohm, 9.99999e-7 at 1k and
    /// 9.99999999e-10 at 1 MegOhm, and `.ic v(b)=0.5` at 1 Ohm prints
    /// 0.5004995005. Pinning it would print 0 and 0.5 at every R.
    #[test]
    fn the_default_dialect_ties_an_ic_node_through_qspice_s_one_milliohm() {
        for (resistance, held, expected) in [
            ("1m", 0.0, 0.5),
            ("1", 0.0, 1.0 / 1001.0),
            ("1k", 0.0, 1.0 / (1.0 + 1.0e6)),
            ("1meg", 0.0, 1.0 / (1.0 + 1.0e9)),
            ("1", 0.5, 501.0 / 1001.0),
        ] {
            let deck = format!(
                "ic tie\nV1 a 0 1\nR1 a b {resistance}\nR2 b 0 1e12\n.ic v(b)={held}\n.op\n.end\n"
            );
            let result = Engine::default()
                .run_dc_op(&Netlist::parse(&deck).unwrap())
                .unwrap_or_else(|error| panic!("{deck}: {error}"));
            let actual = result.try_voltage_named("b").expect("V(b)");
            assert!(
                (actual - expected).abs() <= 1.0e-9 * expected.abs(),
                "R1 = {resistance}, .ic v(b)={held}: V(b) = {actual:e}, QSPICE {expected:e}"
            );
        }
    }

    #[test]
    fn native_bsim_static_getters_publish_installed_dc_parameters() {
        let bsim3 = Netlist::parse(
            "BSIM3 installed parameter outputs\n\
             VDS d 0 0\n\
             VGS g 0 1\n\
             M3 d g 0 0 N3\n\
             .MODEL N3 NMOS LEVEL=9 L=0.35u W=10u\n\
             .DC VDS 0 0 1\n\
             .END\n",
        )
        .expect("BSIM3 parameter-output deck parses");
        let bsim3_result = &xyce_engine()
            .run_dc_sweep(&bsim3, "VDS", 0.0, 0.0, 1.0)
            .expect("BSIM3 parameter-output point solves")[0]
            .1;
        assert!(
            (bsim3_result
                .try_dc_observable_named("M3:L")
                .expect("M3:L observable")
                - 0.35e-6)
                .abs()
                <= 1.0e-21
        );
        assert!(
            (bsim3_result
                .try_dc_observable_named("m3:w")
                .expect("M3:W observable")
                - 10.0e-6)
                .abs()
                <= 1.0e-20
        );

        let bsim4 = Netlist::parse(
            "BSIM4 installed parameter outputs\n\
             VDS d 0 0\n\
             VGS g 0 1\n\
             VB b 0 0\n\
             M4 d g 0 b N4 L=0.09u W=10u NF=5\n\
             .MODEL N4 NMOS LEVEL=14 RBDB=14 RBSB=15 RBPS=16\n\
             .DC VDS 0 0 1\n\
             .END\n",
        )
        .expect("BSIM4 parameter-output deck parses");
        let bsim4_result = &xyce_engine()
            .run_dc_sweep(&bsim4, "VDS", 0.0, 0.0, 1.0)
            .expect("BSIM4 parameter-output point solves")[0]
            .1;
        assert_eq!(bsim4_result.try_dc_observable_named("M4:RBDB"), Some(14.0));
        assert_eq!(bsim4_result.try_dc_observable_named("m4:rbsb"), Some(15.0));
        assert_eq!(bsim4_result.try_dc_observable_named("M4:RBPS"), Some(16.0));
    }

    #[test]
    fn switch_initial_junction_state_controls_first_dc_jacobian_only() {
        fn deck(initial_state: &str) -> Netlist {
            Netlist::parse(&format!(
                "switch initial-junction regression\n\
                 V1 1 0 5\n\
                 S1 1 2 3 0 SW {initial_state}\n\
                 R1 2 0 100\n\
                 V2 3 0 1\n\
                 R2 3 0 100\n\
                 .MODEL SW VSWITCH(RON=1u ROFF=1MEG VON=1 VOFF=0)\n\
                 .DC V1 5 5 1\n\
                 .PRINT DC I(V1)\n\
                 .END\n"
            ))
            .expect("switch initial-junction deck parses")
        }

        let engine = xyce_engine();
        let no_initial_state = engine
            .run_dc_sweep(&deck(""), "V1", 5.0, 5.0, 1.0)
            .expect("unmarked switch sweep solves");
        assert_eq!(
            engine.convergence_quality().total_iterations,
            3,
            "an unmarked switch needs OFF load, ON correction, and confirmation"
        );

        let explicit_on = engine
            .run_dc_sweep(&deck("ON"), "V1", 5.0, 5.0, 1.0)
            .expect("explicit-ON switch sweep solves");
        assert_eq!(
            engine.convergence_quality().total_iterations,
            2,
            "the authored ON state must remove exactly the OFF-to-ON correction"
        );

        let no_initial_current = no_initial_state[0]
            .1
            .branch_current_named("V1")
            .expect("unmarked sweep retains I(V1)");
        let explicit_on_current = explicit_on[0]
            .1
            .branch_current_named("V1")
            .expect("explicit-ON sweep retains I(V1)");
        assert!(
            (no_initial_current - explicit_on_current).abs() <= 1.0e-15,
            "initial state may change startup work, not the converged DC point: \
             no-initial={no_initial_current:.17e}, ON={explicit_on_current:.17e}"
        );
        assert!(
            (explicit_on_current - -0.05).abs() <= 1.0e-9,
            "the final switch must be ON: I(V1)={explicit_on_current:.17e}"
        );
    }

    fn nonlinear_core_netlist(model_level: &str, analysis: &str) -> Netlist {
        Netlist::parse(&format!(
            "nonlinear core public result contract\n\
             V1 in 0 0\n\
             R1 in p 1k\n\
             R2 s 0 1k\n\
             L1 p 0 200\n\
             L2 s 0 100\n\
             K1 L1 L2 1 nlcore\n\
             .model nlcore core {model_level} gap=.1 path=1 area=.01\n\
             {analysis}\n\
             .end\n"
        ))
        .expect("nonlinear CORE deck parses")
    }

    fn assert_nonlinear_core_public_result(result: &SimulationResult) {
        assert_eq!(result.node_voltages.len(), 4);
        assert_eq!(result.node_names.len(), 4);
        assert_eq!(result.branch_currents.len(), 3);
        assert_eq!(result.branch_names.len(), 3);
        assert!(
            result
                .node_voltages
                .iter()
                .chain(&result.branch_currents)
                .all(|value| value.is_finite())
        );
    }

    #[test]
    fn dc_operating_point_excludes_private_nonlinear_core_states_from_public_results() {
        for model_level in ["", "level=2"] {
            let netlist = nonlinear_core_netlist(model_level, ".op");
            let result = xyce_engine()
                .run_dc_op(&netlist)
                .expect("nonlinear CORE operating point solves");
            assert_nonlinear_core_public_result(&result);
        }
    }

    #[test]
    fn dc_source_sweep_excludes_private_nonlinear_core_states_from_each_result() {
        let netlist = nonlinear_core_netlist("", ".dc V1 0 0 1");
        let points = xyce_engine()
            .run_dc_sweep(&netlist, "V1", 0.0, 0.0, 1.0)
            .expect("nonlinear CORE DC sweep solves");
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].0.to_bits(), 0.0f64.to_bits());
        assert_nonlinear_core_public_result(&points[0].1);
    }

    #[test]
    fn model_parameter_step_excludes_private_nonlinear_core_states_from_each_result() {
        let netlist = nonlinear_core_netlist("", ".step nlcore:area .05 .15 .05");
        let command = netlist
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                crate::netlist::AnalysisCommand::Step(command) => Some(command),
                _ => None,
            })
            .expect("deck retains its STEP command");
        assert_eq!(command.target, crate::netlist::StepTarget::Device);
        assert!(command.name.eq_ignore_ascii_case("nlcore"));
        assert!(
            command
                .param_name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("area"))
        );

        let expected = [0.05, 0.10, 0.15];
        let engine = xyce_engine();
        let points = engine
            .step_netlists_for_command(&netlist, command, &expected)
            .and_then(|runs| {
                runs.into_iter()
                    .map(|(value, run)| engine.run_dc_op(&run).map(|result| (value, result)))
                    .collect::<Result<Vec<_>, _>>()
            })
            .expect("nonlinear CORE model-parameter STEP solves");
        assert_eq!(points.len(), expected.len());
        for ((actual, result), expected) in points.iter().zip(expected) {
            assert_eq!(actual.to_bits(), expected.to_bits());
            assert_nonlinear_core_public_result(result);
        }
    }

    fn op_error(deck: &str) -> SimulationError {
        let netlist = Netlist::parse(deck).expect("deck parses");
        Engine::default()
            .run_dc_op(&netlist)
            .expect_err("operating point must be refused")
    }

    fn op_voltage(deck: &str, node: &str) -> Value {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("operating point must solve");
        result
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("missing voltage for node {node}"))
    }

    /// An ideal source pins its node: ngspice's MNA preorder pivots the node
    /// on the source's unit entry, and ngspice-46 prints v(out) = 1 exactly
    /// for `V1 out 0 1` beside `R1 out 0 990.7408325021204`. Pivoted on its
    /// own conductance, the node came out one bit short at these R.
    #[test]
    fn an_ideal_source_sets_its_node_voltage_exactly_beside_a_resistor() {
        for resistance in [
            "990.7408325021204",
            "622.6558914999225",
            "794.6031784345653",
            "739.4187775904509",
            "2.7713124781295746",
        ] {
            let deck = format!("pin\nV1 out 0 1\nR1 out 0 {resistance}\n.op\n.end\n");
            let voltage = op_voltage(&deck, "out");
            assert_eq!(
                voltage.to_bits(),
                1.0_f64.to_bits(),
                "R = {resistance}: V(out) = {voltage:e}"
            );
        }
    }

    /// A current source feeding a capacitor leaves the node's DC voltage set
    /// by nothing but the conditioning shunt, which reported a teravolt.
    #[test]
    fn operating_point_refuses_a_node_with_no_dc_path_to_ground() {
        let error = op_error(
            "current source into a node with no dc path\n\
             i1 0 out dc 1m\n\
             c1 out 0 1u\n\
             .op\n\
             .end\n",
        );
        assert_eq!(
            error.descriptor().code,
            crate::engine::SimulationErrorCode::CircuitError,
            "got {error}"
        );
        assert!(error.to_string().contains("OUT"), "got {error}");
    }

    /// Two opposed current sources on an otherwise unconnected node: KCL has
    /// no solution, and the shunt used to park the node at minus a teravolt.
    #[test]
    fn operating_point_refuses_opposed_current_sources_on_a_floating_node() {
        let error = op_error(
            "kcl-inconsistent current source pair\n\
             i1 0 a 1m\n\
             i2 a 0 2m\n\
             .op\n\
             .end\n",
        );
        assert_eq!(
            error.descriptor().code,
            crate::engine::SimulationErrorCode::CircuitError,
            "got {error}"
        );
        assert!(error.to_string().contains("A"), "got {error}");
    }

    /// The control: a real bleed resistor, however large, determines the node,
    /// so the same topology must still solve — and to Ohm's law, not to the
    /// shunt-perturbed value.
    #[test]
    fn operating_point_solves_through_a_one_gigaohm_bleed_resistor() {
        let voltage = op_voltage(
            "bleed resistor provides the dc path\n\
             i1 0 out dc 1m\n\
             c1 out 0 1u\n\
             r1 out 0 1g\n\
             .op\n\
             .end\n",
            "out",
        );
        assert!(
            (voltage - 1.0e6).abs() <= 10.0,
            "expected ~1e6 V across 1 GOhm, got {voltage:.17e}"
        );
    }

    #[test]
    fn linear_bias_preserves_a_weak_bridge_before_adding_gmin() {
        // With both 1-ohm links, I(R4) = -1/(2 + 5H/3) and Va = H I(R4)/3.
        for h in [1e16, 1e18, 1e20] {
            let deck = format!(
                "Weak bridge\nI1 a b 1\nR1 a b 1\nR2 a c {h:e}\nR3 b d {h:e}\n\
                 R4 c d 1\nR5 a 0 {h:e}\nR6 c 0 {h:e}\n.op\n.end\n"
            );
            let result = Engine::default()
                .run_dc_op(&Netlist::parse(&deck).unwrap())
                .unwrap();
            let current = -1. / (2. + 5. * h / 3.);
            let va = result.try_voltage_named("A").unwrap();
            let measured = result.branch_current_named("R4").unwrap();
            assert!((va - h * current / 3.).abs() < 1e-13, "H={h:e}, Va={va}");
            assert!(
                (measured / current - 1.).abs() < 1e-12,
                "H={h:e}, I={measured:e}"
            );
        }
    }

    /// `.OPTIONS RSHUNT` supplies the missing path as a real element, so the
    /// deck runs and lands on the value that shunt implies.
    #[test]
    fn rshunt_supplies_the_missing_dc_path_and_sets_the_bias() {
        let voltage = op_voltage(
            "rshunt makes the floating node solvable\n\
             i1 0 out dc 1m\n\
             c1 out 0 1u\n\
             .options rshunt=1e9\n\
             .op\n\
             .end\n",
            "out",
        );
        assert!(
            (voltage - 1.0e6).abs() <= 10.0,
            "expected 1 mA through the 1 GOhm shunt, got {voltage:.17e}"
        );
    }

    /// Nonlinear continuation must be untouched: a diode circuit needs GMIN
    /// and source stepping, and every node here has a DC path.
    #[test]
    fn nonlinear_continuation_still_solves_a_grounded_diode_circuit() {
        let voltage = op_voltage(
            "diode clamp\n\
             v1 in 0 dc 5\n\
             r1 in out 1k\n\
             d1 out 0 dmod\n\
             .model dmod d(is=1e-14 n=1)\n\
             .op\n\
             .end\n",
            "out",
        );
        assert!(
            (0.3..0.9).contains(&voltage),
            "expected a forward diode drop, got {voltage:.17e}"
        );
    }

    #[test]
    fn nested_dc_replays_source_and_scoped_parameters_at_each_coordinate() {
        use crate::netlist::{DcSecondSweep, DcSweepSpec};

        // Compare both continuation and independent points against expanded
        // OPs. The subcircuit's local loss must shadow the root's loss.
        let deck = |level: &str, scale: i32| {
            Netlist::parse(&format!(
                "nested divider\n.param loss=999 scale={scale} load={{2*scale}}\n\
                 V1 in 0 {level}\n\
                 .subckt divider a b params: loss=1000\n\
                 R1 a b {{loss}}\nR2 b 0 {{load}}\n.ends\n\
                 X1 in out divider\n.op\n.end\n"
            ))
            .unwrap()
        };
        let engine = Engine::default();
        let outer = DcSecondSweep::linear("V1".to_owned(), 2., 1., -1.);
        for restart in [false, true] {
            let mut inner = DcSweepSpec::linear(1000., 500., -500.);
            inner.restart = restart;
            let points = engine
                .run_dc_sweep2_spec_with_report_and_abort(
                    &deck("AC 1", 750),
                    "scale",
                    &inner,
                    Some(&outer),
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(points.len(), 4);
            for (point, (level, scale)) in
                points
                    .iter()
                    .zip([("2", 1000), ("2", 500), ("1", 1000), ("1", 500)])
            {
                let op = engine.run_dc_op(&deck(level, scale)).unwrap();
                assert_voltage(&point.result, "out", op.try_voltage_named("out").unwrap());
            }
        }
    }

    #[test]
    fn multiplied_dc_current_scales_the_authored_level_once_in_each_order() {
        use crate::netlist::{DcSecondSweep, DcSweepSpec};

        let deck = Netlist::parse(
            "current scale\n.param copies=3\nI1 0 a DC 2m AC 1m PWL(0 1m 1u 2m) M={copies}\n\
             R1 a 0 1k\n.end\n",
        )
        .unwrap();
        let engine = Engine::default();
        for (inner, outer, expected) in [
            ("I1", "copies", [-2., 2., -4., 4.]),
            ("copies", "I1", [-2., -4., 2., 4.]),
        ] {
            let axis = |name| {
                if name == "I1" {
                    (-0.001, 0.001, 0.002)
                } else {
                    (2., 4., 2.)
                }
            };
            let (a, b, c) = axis(inner);
            let mut spec = DcSweepSpec::linear(a, b, c);
            let (a, b, c) = axis(outer);
            for restart in [false, true] {
                spec.restart = restart;
                let points = engine
                    .run_dc_sweep2_spec_with_report_and_abort(
                        &deck,
                        inner,
                        &spec,
                        Some(&DcSecondSweep::linear(outer.into(), a, b, c)),
                        &NoAbort,
                    )
                    .unwrap();
                assert_eq!(points.len(), expected.len());
                for (point, target) in points.iter().zip(expected) {
                    assert_voltage(&point.result, "a", target);
                }
            }
        }
        assert_voltage(&engine.run_dc_op(&deck).unwrap(), "a", 6.);
        let ac = engine.run_ac(&deck, &[1000.]).unwrap();
        assert!((ac[0].voltages[0].norm() - 3.).abs() < 1e-10);
        let tran = engine.run_tran(&deck, 1e-6, 1e-8).unwrap();
        assert!(
            (tran
                .try_voltage_waveform_named("a")
                .unwrap()
                .last()
                .unwrap()
                - 6.)
                .abs()
                < 1e-8
        );
    }

    #[test]
    fn multiplied_dc_current_composes_hierarchy_and_respects_xyce() {
        let deck = Netlist::parse(
            "cell\n.subckt cell a\nI1 0 a DC 0 M=2\n.ends\nX1 a cell M=3\nR1 a 0 1k\n.end\n",
        )
        .unwrap();
        let points = Engine::default()
            .run_dc_sweep(&deck, "X1.I1", 0., 0.001, 0.001)
            .unwrap();
        assert_voltage(&points[1].1, "a", 6.);

        // A declared formal M is an ordinary parameter. Its value reaches
        // the source expression once, with no second physical X multiplier.
        let formal = Netlist::parse(
            "cell\n.subckt cell a params: M=1\nI1 0 a DC 0 M={M}\n.ends\n\
             X1 a cell M=3\nR1 a 0 1k\n.end\n",
        )
        .unwrap();
        let points = Engine::default()
            .run_dc_sweep(&formal, "X1.I1", 0., 0.001, 0.001)
            .unwrap();
        assert_voltage(&points[1].1, "a", 3.);

        let deck = Netlist::parse_with_options(
            "xyce\nI1 0 a 0 M=4\nR1 a 0 1k\n.end\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .unwrap();
        let points = xyce_engine()
            .run_dc_sweep(&deck, "I1", 0., 0.001, 0.001)
            .unwrap();
        assert_voltage(&points[1].1, "a", 1.);
    }

    #[test]
    fn nested_dc_temperature_preserves_the_trial_draw_in_both_orders() {
        use crate::netlist::{
            DcSecondSweep, DcSweepSpec, NetlistParseOptions, StatisticalParamMode,
        };

        let deck = |temperature, gain| {
            Netlist::parse_with_options(
                &format!(
                    "thermal source\n.options temp={temperature}\n\
                     .param gain={gain} draw={{aunif(1,.1)}}\n\
                     V1 out 0 {{gain*temper+draw}}\nR1 out 0 1k\n.end\n"
                ),
                NetlistParseOptions {
                    statistical_mode: StatisticalParamMode::Sample,
                    statistical_seed: Some(37),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let engine = Engine::default();
        for (inner, outer) in [("TEMP", "gain"), ("gain", "TEMPER")] {
            let thermal = inner == "TEMP";
            let (a, b) = if thermal { (20, 1) } else { (1, 20) };
            let mut spec = DcSweepSpec::linear(a as f64, a as f64 + 1., 1.);
            spec.restart = thermal;
            let points = engine
                .run_dc_sweep2_spec_with_report_and_abort(
                    &deck(10, 5),
                    inner,
                    &spec,
                    Some(&DcSecondSweep::linear(
                        outer.into(),
                        b as f64,
                        b as f64 + 1.,
                        1.,
                    )),
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(points.len(), 4);
            for (i, point) in points.iter().enumerate() {
                let (x, y) = (a + (i % 2) as i32, b + (i / 2) as i32);
                let op = engine
                    .run_dc_op(&if thermal { deck(x, y) } else { deck(y, x) })
                    .unwrap();
                assert_voltage(&point.result, "out", op.try_voltage_named("out").unwrap());
            }
        }
    }

    #[test]
    fn nested_dc_rejects_an_unbound_outer_axis() {
        let netlist =
            Netlist::parse("unbound outer\n.param a=1\nV1 out 0 {a}\nR1 out 0 1k\n.end\n").unwrap();
        let result = Engine::default().run_dc_sweep2_spec_with_report_and_abort(
            &netlist,
            "a",
            &crate::netlist::DcSweepSpec::linear(3., 4., 1.),
            Some(&crate::netlist::DcSecondSweep::linear(
                "missing".into(),
                1.,
                2.,
                1.,
            )),
            &NoAbort,
        );
        assert!(result.unwrap_err().to_string().contains("missing"));
    }

    #[test]
    fn nested_dc_never_evaluates_an_intermediate_parameter_pair() {
        let netlist = Netlist::parse(
            "two parameters\n.param a=1 b=2\nV1 out 0 {1/(b-a)}\nR1 out 0 1k\n.end\n",
        )
        .unwrap();
        let points = Engine::default()
            .run_dc_sweep2_spec_with_report_and_abort(
                &netlist,
                "a",
                &crate::netlist::DcSweepSpec::linear(3., 4., 1.),
                Some(&crate::netlist::DcSecondSweep::linear(
                    "b".into(),
                    1.,
                    2.,
                    1.,
                )),
                &NoAbort,
            )
            .unwrap();
        assert_eq!(points.len(), 4);
        for (point, target) in points.iter().zip([-0.5, -1. / 3., -1., -0.5]) {
            assert_voltage(&point.result, "out", target);
        }
    }

    #[test]
    fn passive_device_parameter_dc_sweep_uses_canonical_ast_overrides() {
        let netlist = Netlist::parse(
            "passive device parameter sweep\n\
             V1 in 0 10\n\
             R1 in out 1\n\
             R2 out 0 1\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        assert_eq!(
            Engine::canonical_device_parameter_sweep_source(&netlist, "R1"),
            Some("R1:R".to_string())
        );
        assert_eq!(
            Engine::canonical_device_parameter_sweep_source(&netlist, "r2:r"),
            Some("R2:R".to_string())
        );

        let points = xyce_engine()
            .run_dc_sweep2_spec_with_report_and_abort(
                &netlist,
                "R1:R",
                &crate::netlist::DcSweepSpec::linear(1.0, 3.0, 1.0),
                Some(&crate::netlist::DcSecondSweep::linear(
                    "R2:R".to_string(),
                    1.0,
                    2.0,
                    1.0,
                )),
                &NoAbort,
            )
            .expect("passive device sweep solves");

        assert_eq!(points.len(), 6);
        assert_voltage(&points[0].result, "out", 5.0);
        assert_voltage(&points[1].result, "out", 10.0 / 3.0);
        assert_voltage(&points[2].result, "out", 2.5);
        assert_voltage(&points[3].result, "out", 20.0 / 3.0);
        assert_voltage(&points[4].result, "out", 5.0);
        assert_voltage(&points[5].result, "out", 4.0);
    }

    #[test]
    fn xyce_operating_point_holds_a_transient_only_source_at_zero() {
        let devices = "transient-only sources\n\
             V1 1 0 PULSE(5 0 1u 1n 1n 1u 2u)\nR1 1 0 1k\n\
             V2 2 0 SIN(2 1 1k)\nR2 2 0 1k\n\
             V3 3 0 PWL(0 3 1u 0)\nR3 3 0 1k\n\
             V4 4 0 DC 1 PULSE(5 0 1u 1n 1n 1u 2u)\nR4 4 0 1k\n\
             I1 0 5 PULSE(1m 0 1u 1n 1n 1u 2u)\nR5 5 0 1k\n\
             V6 6 0 EXP(4 0 1u 1u 2u 1u)\nR6 6 0 1k\n";
        let op = Netlist::parse(&format!("{devices}.op\n.end\n")).expect("deck parses");
        // Xyce 7.10 prints V(1..6) = 0 0 0 1 0 0 for this `.OP`, and the same
        // on both points of `.DC VS 1 2 1`; ngspice reads the t = 0 values.
        let xyce = xyce_engine().run_dc_op(&op).expect("Xyce operating point");
        let ngspice = Engine::default()
            .run_dc_op(&op)
            .expect("ngspice operating point");
        for (node, xyce_value, ngspice_value) in [
            ("1", 0.0, 5.0),
            ("2", 0.0, 2.0),
            ("3", 0.0, 3.0),
            ("4", 1.0, 1.0),
            ("5", 0.0, 1.0),
            ("6", 0.0, 4.0),
        ] {
            assert_voltage(&xyce, node, xyce_value);
            assert_voltage(&ngspice, node, ngspice_value);
        }

        let dc = Netlist::parse(&format!(
            "{devices}VS 7 0 1\nR7 7 0 1k\n.dc VS 1 2 1\n.end\n"
        ))
        .expect("deck parses");
        let points = xyce_engine()
            .run_dc_sweep_spec_with_report_and_abort(
                &dc,
                "VS",
                &crate::netlist::DcSweepSpec::linear(1.0, 2.0, 1.0),
                &NoAbort,
            )
            .expect("Xyce DC sweep");
        assert_eq!(points.len(), 2);
        for point in &points {
            assert_voltage(&point.result, "1", 0.0);
            assert_voltage(&point.result, "4", 1.0);
            assert_voltage(&point.result, "5", 0.0);
        }

        // `.AC` loads a source given no DC value at its t = 0 value for the
        // whole deck (Xyce's AC bias of PULSE(5 ...) is 5 V).
        let ac =
            Netlist::parse(&format!("{devices}.ac lin 1 1k 1k\n.op\n.end\n")).expect("deck parses");
        let biased = xyce_engine()
            .run_dc_op(&ac)
            .expect("Xyce AC-deck operating point");
        assert_voltage(&biased, "1", 5.0);
    }

    /// A netlist with no analysis card states no DC-only intent: an engine
    /// call such as `run_dc_op` on it keeps a PWL source's t = 0 value in the
    /// Xyce dialect too, where `all()` over no analyses would otherwise call
    /// it all DC-mode and hold the source at 0.
    #[test]
    fn a_card_less_xyce_netlist_keeps_a_transient_source_at_its_t0_value() {
        let netlist = Netlist::parse("card-less\nV1 1 0 PWL(0 3 1u 0)\nR1 1 0 1k\n.end\n")
            .expect("deck parses");
        assert!(netlist.analyses.is_empty());
        let result = xyce_engine()
            .run_dc_op(&netlist)
            .expect("Xyce operating point");
        assert_voltage(&result, "1", 3.0);
    }

    #[test]
    fn xyce_dc_sweep_sets_a_model_card_parameter() {
        let netlist = Netlist::parse(
            "model parameter sweep\n\
             V1 1 0 DC 1\n\
             R1 1 2 1k\n\
             D1 2 0 DMOD\n\
             .model DMOD D IS=1e-14\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let sweep = crate::netlist::DcSweepSpec::linear(1e-14, 2e-14, 1e-14);
        let points = xyce_engine()
            .run_dc_sweep_spec_with_report_and_abort(&netlist, "dmod:is", &sweep, &NoAbort)
            .expect("Xyce sweeps a model parameter");

        // Xyce 7.10, .OPTIONS DEVICE TEMP=27.008580646619 TNOM=27.008580646619
        // to match the SI kT/q at 27 C. Its second point
        // stops 1.8e-6 V short of the root (the IS it solves is 1.99985e-14),
        // inside its Newton tolerance; RSpice solves the root.
        assert_eq!(points.len(), 2);
        for (point, expected) in points
            .iter()
            .zip([6.294409821228587e-01, 6.126602046208569e-01])
        {
            let actual = point
                .result
                .try_voltage_named("2")
                .expect("node 2 is published");
            assert!(
                (actual - expected).abs() <= 1e-5,
                "V(2) = {actual:.9e}, Xyce {expected:.9e}"
            );
        }

        // The default solver must follow the same 17 mV step in IS.
        let best = Engine::default()
            .run_dc_sweep_spec_with_report_and_abort(&netlist, "DMOD:IS", &sweep, &NoAbort)
            .expect("the default dialect sweeps a model parameter");
        for (point, xyce) in best.iter().zip(&points) {
            let (best, xyce) = (
                point.result.try_voltage_named("2").expect("node 2"),
                xyce.result.try_voltage_named("2").expect("node 2"),
            );
            assert!((best - xyce).abs() <= 1e-4, "{best} != {xyce}");
        }

        let ngspice = Engine::new(
            crate::engine::SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
        );
        let error = ngspice
            .run_dc_sweep_spec_with_report_and_abort(&netlist, "DMOD:IS", &sweep, &NoAbort)
            .expect_err("ngspice refuses a model parameter as a .DC source");
        assert!(
            error.to_string().contains("Source not found: DMOD:IS"),
            "{error}"
        );
    }

    #[test]
    fn bare_passive_device_dc_sweep_defaults_to_primary_value_parameter() {
        let netlist = Netlist::parse(
            "bare passive device parameter sweep\n\
             V1 in 0 10\n\
             R1 in out 1\n\
             R2 out 0 1\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let points = xyce_engine()
            .run_dc_sweep_spec_with_report_and_abort(
                &netlist,
                "R1",
                &crate::netlist::DcSweepSpec::linear(1.0, 2.0, 1.0),
                &NoAbort,
            )
            .expect("bare passive device sweep solves");

        assert_eq!(points.len(), 2);
        assert_voltage(&points[0].result, "out", 5.0);
        assert_voltage(&points[1].result, "out", 10.0 / 3.0);
    }

    #[test]
    fn forced_ic_fails_closed_for_an_empty_circuit() {
        let netlist = Netlist::parse("empty\n.op\n.end\n").expect("deck parses");
        let error = Engine::default()
            .run_dc_op_forced_ic_with_report_and_abort(&netlist, &NoAbort)
            .expect_err("force .IC must require an applied node voltage");
        assert!(
            error
                .to_string()
                .contains("requires at least one valid .IC node voltage"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn resolved_engine_preserves_explicit_temperature_over_deck_options() {
        let netlist = Netlist::parse(
            "authoritative temperature\n\
             V1 drive 0 1\n\
             R1 drive out 1k TC1=0.01\n\
             R2 out 0 1k\n\
             .options temp=25 tnom=25 reltol=1e-2\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let config = crate::engine::SimulationConfig {
            temperature: 125.0 + 273.15,
            tolerance: 1.0e-7,
            ..Default::default()
        };
        let engine = Engine::try_new_with_resolved_config(config).unwrap();
        let (result, _) = engine
            .run_dc_op_with_report_and_abort(&netlist, &NoAbort)
            .expect("explicit-temperature OP solves");
        assert_voltage(&result, "out", 1.0 / 3.0);
    }

    /// `.temp` is the classic spelling of the circuit temperature, and a deck
    /// that states one gets a different answer for every temperature-dependent
    /// device in it. Ignoring the card is therefore not a missing feature but
    /// a wrong answer returned without complaint, so these pin the physics and
    /// not just the parsed field.
    #[test]
    fn temp_directive_drives_diode_saturation_current() {
        // ngspice-46 oracle, converged: final point of `.dc v1 0 5 0.1` with
        // `.temp 85`. At 27 C the same deck answers 0.6929 V. Read the oracle
        // at tightened tolerances — ngspice seeds each sweep point from the
        // previous one and stops at RELTOL, which leaves its default-tolerance
        // answer 8e-6 V high and would swallow a real temperature error.
        let netlist = Netlist::parse(
            "diode forward transfer at 85c\n\
             v1 in 0 dc 0\n\
             r1 in anode 1k\n\
             d1 anode 0 dmod\n\
             .model dmod d(is=1e-14 n=1)\n\
             .temp 85\n\
             .dc v1 0 5 0.1\n\
             .end\n",
        )
        .expect("deck parses");
        let points = Engine::default()
            .run_dc_sweep_with_abort(&netlist, "v1", 0.0, 5.0, 0.1, &NoAbort)
            .expect("hot diode sweep solves");
        let (_, last) = points.last().expect("sweep produced points");
        let anode = last
            .try_voltage_named("anode")
            .expect("missing anode voltage");
        assert!(
            (anode - 5.966108e-01).abs() <= 1.0e-6,
            "expected the 85 C forward drop 5.966108e-01, got {anode:.7e}"
        );
    }

    #[test]
    fn temp_directive_drives_resistor_temperature_coefficients() {
        // R(T) = R0 * (1 + TC1*dT + TC2*dT^2) with dT = 85 - TNOM(27) = 58,
        // so the divider is exact in closed form: instance TC1 gives 1116 ohm
        // and the model card's TC1/TC2 pair gives 1149.64 ohm.
        for (deck, expected) in [
            (
                "resistor instance tc1 at 85c\n\
                 v1 in 0 dc 1\n\
                 r1 in out 1k tc1=0.002\n\
                 r2 out 0 1k\n\
                 .temp 85\n\
                 .op\n\
                 .end\n",
                1000.0 / (1116.0 + 1000.0),
            ),
            (
                "resistor model tc1/tc2 at 85c\n\
                 v1 in 0 dc 1\n\
                 r1 in out rmod 1k\n\
                 r2 out 0 1k\n\
                 .model rmod r(tc1=0.002 tc2=1e-5)\n\
                 .temp 85\n\
                 .op\n\
                 .end\n",
                1000.0 / (1149.64 + 1000.0),
            ),
        ] {
            let netlist = Netlist::parse(deck).expect("deck parses");
            let (result, _) = Engine::default()
                .run_dc_op_with_report_and_abort(&netlist, &NoAbort)
                .expect("hot divider solves");
            assert_voltage(&result, "out", expected);
        }
    }

    #[test]
    fn temp_directive_drives_behavioral_source_coefficients() {
        // ngspice's own `.temp` coverage is `regression/misc/asrc-tc-1.cir`,
        // which states this closed form and then checks it inside a `.control`
        // block — a block the conformance harness does not execute, which is
        // why that deck stayed green the whole time `.temp` was ignored.
        // dT = 127 - 27 = 100, so the coefficient scales the 100 V source by
        // 1 + 0.001*100. ngspice-46 answers 1.100000e+02.
        let netlist = Netlist::parse(
            "asrc temperature coefficient\n\
             v1 1 0 dc 100\n\
             b3 3 0 v=v(1) tc1=0.001\n\
             .temp 127\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let (result, _) = Engine::default()
            .run_dc_op_with_report_and_abort(&netlist, &NoAbort)
            .expect("hot behavioral source solves");
        assert_voltage(&result, "3", 110.0);
    }

    #[test]
    fn temp_directive_outranks_options_temp_at_the_engine() {
        // ngspice applies `.temp` after the deck is read, so it wins over
        // `.options temp` whichever card is written first.
        for deck in [
            "options first\n\
             v1 in 0 dc 1\n\
             r1 in out 1k tc1=0.002\n\
             r2 out 0 1k\n\
             .options temp=27\n\
             .temp 85\n\
             .op\n\
             .end\n",
            "temp first\n\
             v1 in 0 dc 1\n\
             r1 in out 1k tc1=0.002\n\
             r2 out 0 1k\n\
             .temp 85\n\
             .options temp=27\n\
             .op\n\
             .end\n",
        ] {
            let netlist = Netlist::parse(deck).expect("deck parses");
            let (result, _) = Engine::default()
                .run_dc_op_with_report_and_abort(&netlist, &NoAbort)
                .expect("mixed temperature deck solves");
            assert_voltage(&result, "out", 1000.0 / (1116.0 + 1000.0));
        }
    }

    #[test]
    fn explicit_temperature_still_outranks_the_temp_directive() {
        // A runner that sets a temperature is sweeping or overriding on
        // purpose; `.temp` is deck-level input and must not shadow it.
        let netlist = Netlist::parse(
            "explicit override\n\
             v1 in 0 dc 1\n\
             r1 in out 1k tc1=0.002\n\
             r2 out 0 1k\n\
             .temp 85\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let config = crate::engine::SimulationConfig {
            temperature: crate::constants::celsius_to_kelvin(27.0),
            ..Default::default()
        };
        let (result, _) = Engine::try_new_with_resolved_config(config)
            .expect("resolved config is valid")
            .run_dc_op_with_report_and_abort(&netlist, &NoAbort)
            .expect("overridden deck solves");
        assert_voltage(&result, "out", 0.5);
    }

    #[test]
    fn a_temperature_sweep_sets_the_circuit_temperature_of_a_resolved_engine() {
        // The command line resolves its configuration once; the swept TEMP is
        // still the temperature every point is solved at (ngspice, Xyce,
        // LTspice and QSPICE agree), primary or nested.
        let netlist = Netlist::parse(
            "resistor tc under a temperature sweep\n\
             v1 in 0 dc 1\n\
             r1 in out 1k tc1=0.002\n\
             r2 out 0 1k\n\
             .end\n",
        )
        .expect("deck parses");
        let config = crate::engine::SimulationConfig {
            temperature: crate::constants::celsius_to_kelvin(27.0),
            ..Default::default()
        };
        let engine =
            Engine::try_new_with_resolved_config(config).expect("resolved config is valid");
        let divider = |celsius: Value| 1.0 / (1.0 + (1.0 + 0.002 * (celsius - 27.0)));

        let points = engine
            .run_dc_sweep_with_abort(&netlist, "TEMP", -40.0, 125.0, 55.0, &NoAbort)
            .expect("temperature sweep solves");
        assert_eq!(points.len(), 4);
        for (celsius, result) in &points {
            assert_voltage(result, "out", divider(*celsius));
        }

        let outer = crate::netlist::DcSecondSweep::linear("TEMP".to_owned(), -40.0, 125.0, 165.0);
        let nested = engine
            .run_dc_sweep2_with_abort(
                &netlist,
                "v1",
                DcSweepRange {
                    start: 1.0,
                    stop: 1.0,
                    step: 1.0,
                },
                Some(&outer),
                &NoAbort,
            )
            .expect("nested temperature sweep solves");
        assert_eq!(nested.len(), 2);
        assert_voltage(&nested[0].1, "out", divider(-40.0));
        assert_voltage(&nested[1].1, "out", divider(125.0));
    }

    #[test]
    fn forced_ic_is_a_hard_constraint_and_skips_unconstrained_polish() {
        let netlist = Netlist::parse(
            "forced startup\n\
             V1 in 0 10\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .ic V(out)=2\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let (result, _) = Engine::default()
            .run_dc_op_forced_ic_with_report_and_abort(&netlist, &NoAbort)
            .expect("forced .IC solve succeeds");
        assert_voltage(&result, "out", 2.0);
    }

    #[test]
    fn forced_ic_can_anchor_a_current_driven_capacitive_node() {
        let netlist = Netlist::parse(
            "forced floating startup\n\
             I1 0 out 1m\n\
             C1 out 0 1u\n\
             .ic V(out)=2\n\
             .op\n\
             .end\n",
        )
        .expect("deck parses");
        let (result, _) = Engine::default()
            .run_dc_op_forced_ic_with_report_and_abort(&netlist, &NoAbort)
            .expect("the hard .IC equation must replace the floating-node KCL row");
        assert_voltage(&result, "out", 2.0);
    }

    #[test]
    fn previous_state_requires_the_complete_exact_mna_dimension() {
        let netlist =
            Netlist::parse("prior state\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n")
                .expect("deck parses");
        let error = Engine::default()
            .run_dc_op_with_previous_solution_and_report_and_abort(&netlist, &[0.5], &NoAbort)
            .expect_err("partial state must not be silently padded");
        assert!(
            error
                .to_string()
                .contains("incompatible with the current circuit"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn xyce_capacitor_ic_constrains_floating_terminal_during_dc_op() {
        let netlist = Netlist::parse(
            "floating capacitor IC constraint\n\
             V1 fixed 0 1\n\
             C1 fixed floating 1 IC=0\n\
             .OP\n\
             .END\n",
        )
        .expect("deck parses");
        let result = xyce_engine()
            .run_dc_op(&netlist)
            .expect("Xyce capacitor IC operating point solves");

        assert_voltage(&result, "fixed", 1.0);
        assert_voltage(&result, "floating", 1.0);
        assert_eq!(result.branch_names, ["V1", "C1"]);
        assert!(result.branch_current_named("C1").unwrap().abs() <= 1.0e-12);
    }

    #[test]
    fn xyce_capacitor_ic_supports_grounded_and_non_ground_constraints() {
        for (label, capacitor, expected) in [
            ("positive grounded", "C1 node 0 1 IC=2", 2.0),
            ("negative grounded", "C1 0 node 1 IC=2", -2.0),
            ("non-ground", "C1 fixed node 1 IC=2", 3.0),
        ] {
            let fixed_source = if label == "non-ground" {
                "V1 fixed 0 5\n"
            } else {
                ""
            };
            let deck =
                format!("{label} capacitor IC constraint\n{fixed_source}{capacitor}\n.OP\n.END\n");
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let result = xyce_engine()
                .run_dc_op(&netlist)
                .unwrap_or_else(|error| panic!("{label} constraint must solve: {error}"));
            assert_voltage(&result, "node", expected);
        }
    }

    #[test]
    fn capacitor_without_ic_keeps_ordinary_open_circuit_dc_behavior() {
        let netlist = Netlist::parse(
            "ordinary capacitor DC\n\
             V1 source 0 4\n\
             R1 source out 1k\n\
             C1 out 0 1u\n\
             .OP\n\
             .END\n",
        )
        .expect("deck parses");
        let engine = xyce_engine();
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        assert_eq!(circuit.num_branches(), 1, "C1 must not allocate a branch");
        assert_eq!(circuit.capacitors.ic_branch_indices, [None]);

        let result = engine
            .run_dc_op(&netlist)
            .expect("DC operating point solves");
        assert_voltage(&result, "out", 4.0);
    }

    #[test]
    fn xyce_rejects_f_and_h_control_by_capacitor_lead_current() {
        for control in ["F1 out 0 C1 1", "H1 out 0 C1 1"] {
            let deck = format!(
                "invalid capacitor current control\nC1 n 0 1 IC=1\nR1 n 0 1\n{control}\nR2 out 0 1\n.OP\n.END\n"
            );
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let error = xyce_engine()
                .run_dc_op(&netlist)
                .expect_err("Xyce F/H capacitor-current control must be rejected");
            assert!(
                error
                    .to_string()
                    .contains("require a voltage-source branch"),
                "unexpected rejection: {error}"
            );
        }
    }

    fn missing_pwl_path(name: &str) -> String {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "rspice-missing-{name}-{}-{unique}.csv",
                std::process::id()
            ))
            .to_string_lossy()
            .replace('\\', "/")
    }

    #[test]
    fn dc_op_rejects_missing_pwl_file_source() {
        let path = missing_pwl_path("dc");
        let deck = format!(
            "missing PWL file\n\
             V1 in 0 PWL FILE=\"{path}\"\n\
             R1 in 0 1k\n\
             .op\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let err = Engine::default()
            .run_dc_op(&netlist)
            .expect_err("missing PWL file must fail before DC solve");

        assert!(
            err.to_string().contains("failed to load PWL file"),
            "unexpected error: {err}"
        );
        assert!(err.to_string().contains(&path));
    }

    #[test]
    fn dc_op_stamps_solution_independent_behavioral_source_in_linear_solve() {
        let deck = "\
behavioral source linear dc
B1 out 0 V={5}
R1 out 0 1k
.op
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("dc operating point should solve");

        let actual = result
            .try_voltage_named("out")
            .expect("out node voltage is present");
        assert!(
            (actual - 5.0).abs() < 1.0e-12,
            "expected behavioral source to drive V(out)=5, got {actual}"
        );
    }

    #[test]
    fn replaceground_applies_inside_behavioral_voltage_probes() {
        let deck = "\
behavioral ground aliases
V1 one 0 2
R1 one out_gnd 0.5
B1 out_gnd 0 I={2*V(out_gnd,gNd)}
V2 two 0 2
R2 two out_ground 0.5
B2 out_ground 0 I={2*V(out_ground,GROUND)}
V3 three 0 2
R3 three out_bang 0.5
B3 out_bang 0 I={2*V(out_bang,gnd!)}
.PREPROCESS REPLACEGROUND TRUE
.op
.end
";
        let netlist = Netlist::parse(deck).expect("ground-alias behavioral deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("ground-alias behavioral deck solves");

        for node in ["out_gnd", "out_ground", "out_bang"] {
            let actual = result
                .try_voltage_named(node)
                .unwrap_or_else(|| panic!("{node} voltage is present"));
            assert!(
                (actual - 1.0).abs() < 1.0e-10,
                "expected {node}=1 V, got {actual}"
            );
        }
    }

    #[test]
    fn xspice_integrator_initial_condition_is_initialized_before_dc_op() {
        let deck = r#"
* xspice integrator initial condition
V1 in 0 0
A1 in out integrator out_ic=5 out_lower_limit=-10 out_upper_limit=10
Rload out 0 1k
.op
.end
"#;
        let netlist = Netlist::parse(deck).expect("deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("dc operating point should solve");
        let out_idx = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .unwrap_or_else(|| panic!("out node present in {:?}", result.node_names));

        assert!(
            (result.node_voltages[out_idx] - 5.0).abs() < 1e-9,
            "expected integrator out_ic=5 to drive V(out), got {}",
            result.node_voltages[out_idx]
        );
    }

    #[test]
    fn dc_sweep_supports_independent_current_sources() {
        let deck = "\
current source dc sweep
I1 in 0 0
R1 in 0 1k
.dc I1 -1m 1m 1m
.print dc V(in)
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let results = Engine::default()
            .run_dc_sweep(&netlist, "I1", -1.0e-3, 1.0e-3, 1.0e-3)
            .expect("current-source DC sweep solves");

        assert_eq!(results.len(), 3);
        for ((actual_sweep, result), (expected_sweep, expected_voltage)) in
            results
                .iter()
                .zip([(-1.0e-3, 1.0), (0.0, 0.0), (1.0e-3, -1.0)])
        {
            assert!(
                (actual_sweep - expected_sweep).abs() < 1.0e-15,
                "unexpected sweep point {actual_sweep}, expected {expected_sweep}"
            );
            let actual_voltage = result
                .try_voltage_named("in")
                .expect("swept node voltage is present");
            assert!(
                (actual_voltage - expected_voltage).abs() < 1.0e-9,
                "unexpected V(in) at I1={actual_sweep}: {actual_voltage}, expected {expected_voltage}"
            );
            let current = result
                .try_dc_observable_named("I(I1)")
                .expect("independent current-source lead current is observable");
            let power = result
                .try_dc_observable_named("P(i1)")
                .expect("independent current-source power is observable");
            let alias_power = result
                .try_dc_observable_named("W(I1)")
                .expect("independent current-source W() power alias is observable");
            assert!((current - actual_sweep).abs() < 1.0e-15);
            assert!((power - actual_voltage * actual_sweep).abs() < 1.0e-12);
            assert!((alias_power - power).abs() < 1.0e-15);
        }
    }

    #[test]
    fn dc_power_uses_the_resolved_voltage_with_and_without_a_controlled_resistor() {
        for load in ["", "Vx x 0 1\nR1 c d {1+V(x)}\n"] {
            let deck = Netlist::parse(&format!(
                "Device power\nV1 c d 1\nV2 d 0 1e18\nI1 d c 2\n{load}.end\n"
            ))
            .unwrap();
            let result = Engine::default().run_dc_op(&deck).unwrap();
            let read = |name| result.try_dc_observable_named(name).unwrap();
            assert_eq!(read("P(I1)"), -2.);
            assert_eq!(read("W(I1)"), -2.);
            if !load.is_empty() {
                assert!((read("I(R1)") - 0.5).abs() < 1e-12);
                assert!((read("P(R1)") - 0.5).abs() < 1e-12);
                assert!((result.branch_current_named("V1").unwrap() - 1.5).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn a_driven_floating_junction_matches_its_grounded_dc_and_ac_bias() {
        for (source, sign, common, saturation) in
            [("c d 0.2", -1., "1e18", "1n"), ("d c -1n", 1., "1k", "1m")]
        {
            let sample = |level: &str| {
                let netlist = Netlist::parse(&format!(
                    "Floating junction\nV1 {source} AC 1\nV2 d 0 {level}\nD1 c d DM\n\
                     .model DM D(IS={saturation} Cjo=1p TT=1n)\n.end\n"
                ))
                .unwrap();
                let engine = Engine::default();
                let (op, report) = engine.run_dc_op_with_report(&netlist).unwrap();
                let lead = op.try_dc_observable_named("I(D1)").unwrap();
                let drive = sign * op.branch_current_named("V1").unwrap();
                assert!(
                    lead > 0. && (lead / drive - 1.).abs() < 1e-10,
                    "{lead} vs {drive}"
                );
                let device = report
                    .entries
                    .iter()
                    .find(|d| d.name.eq_ignore_ascii_case("D1"))
                    .unwrap();
                let ac = engine.run_ac(&netlist, &[1e6]).unwrap();
                let v1 = ac[0]
                    .branch_names
                    .iter()
                    .position(|b| b.eq_ignore_ascii_case("V1"))
                    .unwrap();
                (device.params.clone(), ac[0].currents[v1])
            };
            let (ground, expected) = sample("0");
            let (floating, actual) = sample(common);
            assert_eq!(floating, ground);
            assert!((actual / expected - 1.).norm() < 1e-10);
        }
    }

    #[test]
    fn diode_junction_voltage_excludes_series_loss_while_power_includes_it() {
        for bias in [-0.2, 0.2] {
            let netlist = Netlist::parse(&format!(
                "Series loss\nV1 c 0 {bias}\nD1 c 0 DM\n.model DM D(IS=1n RS=1k)\n.end\n"
            ))
            .unwrap();
            let (op, report) = Engine::default().run_dc_op_with_report(&netlist).unwrap();
            let current = op.try_dc_observable_named("I(D1)").unwrap();
            let diode = report
                .entries
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case("D1"))
                .unwrap();
            let params = diode
                .params
                .iter()
                .copied()
                .collect::<std::collections::HashMap<_, _>>();
            assert!((params["vak_intrinsic"] - (bias - 1e3 * current)).abs() < 1e-12);
            assert!((params["power"] / (bias * current) - 1.).abs() < 1e-9);
        }
    }

    #[test]
    fn dc_sweep_reads_shunt_current_and_power_from_each_accepted_source() {
        for (drive, square) in [
            ("V1 c d DC 1 SIN(2 1 1k)", false),
            ("V1 x 0 1\nE1 c d x 0 1", false),
            ("V1 x 0 1\nH1 c d Vs 1\nVs x y 0\nRy y 0 1", false),
            ("V1 x 0 1\nB1 c d V={V(x)*V(x)}", true),
        ] {
            let netlist = Netlist::parse(&format!(
                "Shunt sweep\n{drive}\nV2 d 0 1e18\nR1 c d 1k\nC4 d c 1p Rpar=1\n.end\n"
            ))
            .unwrap();
            let sweep = Engine::default()
                .run_dc_sweep(&netlist, "V1", -1., 1., 1.)
                .unwrap();
            assert_eq!(sweep.len(), 3);
            for (x, result) in sweep {
                let drop = if square { x * x } else { x };
                let lead = result.branch_current_named("C4").unwrap();
                assert!((lead + drop).abs() < 1e-12, "{drive}, {x}: {lead}");
                let read = |name| result.try_dc_observable_named(name).unwrap();
                assert!((read("I(R1)") - drop * 1e-3).abs() < 1e-15);
                for name in ["P(R1)", "W(R1)"] {
                    assert!((read(name) - drop * drop * 1e-3).abs() < 1e-15);
                }
            }
        }
    }

    #[test]
    fn dc_resistor_branch_recovers_power_and_parallel_current_below_one_ulp() {
        let netlist = Netlist::parse(
            "Resistor drop\nI1 d c 1\nV2 d 0 1\nR1 c d 1e-18\nC4 c d 1p Rpar=1\n.end\n",
        )
        .unwrap();
        let result = Engine::default().run_dc_op(&netlist).unwrap();
        let power = result.try_dc_observable_named("P(R1)").unwrap();
        let current = result.branch_current_named("C4").unwrap();
        assert!((power / 1e-18 - 1.).abs() < 1e-12);
        assert!((current / 1e-18 - 1.).abs() < 1e-12);
    }

    #[test]
    fn dc_sweep_retains_resistor_lead_power_and_internal_branch_observables() {
        let deck = "\
DC observable retention
VSRC1 1a 0 1
RLOAD1A 1a 1b 0.1
RLOAD1B 1b 0 1
.dc VSRC1 1 5 1
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let results = Engine::default()
            .run_dc_sweep(&netlist, "VSRC1", 1.0, 5.0, 1.0)
            .expect("DC sweep solves");

        assert_eq!(results.len(), 5);
        for (sweep_value, result) in &results {
            let current = sweep_value / 1.1;
            let resistor_voltage = current * 0.1;
            let power = resistor_voltage * current;
            assert!(
                (result.try_dc_observable_named("I(rload1a)").unwrap() - current).abs() < 1e-12
            );
            assert!((result.try_dc_observable_named("P(RLOAD1A)").unwrap() - power).abs() < 1e-12);
            assert!((result.try_dc_observable_named("W(rLoAd1A)").unwrap() - power).abs() < 1e-12);
            assert!(
                (result.try_dc_observable_named("N(VSRC1_BRANCH)").unwrap() + current).abs()
                    < 1e-12
            );
        }
    }

    #[test]
    fn dc_resistor_parameter_observable_retains_raw_r_before_effective_scaling() {
        let deck = "\
raw resistor parameter observable
V1 in 0 1
RMix in 0 8 RMOD M=2 TEMP=37
.model RMOD R (R=3 TC1=0.1 TNOM=27)
.op
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = xyce_engine();
        let circuit = engine
            .build_circuit(&netlist)
            .expect("resistor circuit builds");
        let index = circuit
            .resistor_storage()
            .names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("RMix"))
            .expect("installed resistor is present");
        let electrical_resistance = circuit.resistor_storage().conductances[index].recip();
        assert_eq!(electrical_resistance.to_bits(), 24.0_f64.to_bits());
        assert_eq!(
            circuit.resistor_storage().reported_resistances[index].to_bits(),
            8.0_f64.to_bits()
        );

        let result = engine
            .run_dc_op(&netlist)
            .expect("resistor operating point solves");
        for spelling in ["RMix:R", "rmix:r", "RmIx:R"] {
            let reported = result
                .try_dc_observable_named(spelling)
                .unwrap_or_else(|| panic!("missing installed resistance observable {spelling}"));
            assert_eq!(
                reported.to_bits(),
                8.0_f64.to_bits(),
                "{spelling} must retain the raw instance R before electrical scaling"
            );
        }
        assert_eq!(
            result
                .dc_observables
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("RMix:R"))
                .count(),
            1,
            "one canonical installed-value snapshot must own the parameter probe"
        );
    }

    #[test]
    fn statistical_resistor_parameter_observable_is_stable_and_does_not_redraw() {
        let deck = "\
statistical installed resistor parameter observable
.options seed=37
V1 in 0 1
RSTAT in 0 {agauss(100,10,10)}
.op
.end
";
        let netlist = Netlist::parse(deck).expect("statistical deck parses");
        let engine = Engine::default();
        let circuit = engine
            .build_circuit(&netlist)
            .expect("statistical resistor circuit builds");
        let replay = crate::netlist::RandomState::new(37);
        let installed_resistance = 100.0 + replay.next_standard_normal();
        assert_eq!(
            circuit.resistor_storage().reported_resistances[0].to_bits(),
            installed_resistance.to_bits(),
            "the sampled f64 must be retained directly in device storage"
        );

        let result = engine
            .run_dc_op(&netlist)
            .expect("statistical resistor operating point solves");
        let first = result
            .try_dc_observable_named("RSTAT:R")
            .expect("statistical installed resistance is retained");
        let repeated = result
            .try_dc_observable_named("rstat:r")
            .expect("case-insensitive repeated lookup succeeds");
        assert_eq!(first.to_bits(), installed_resistance.to_bits());
        assert_eq!(repeated.to_bits(), first.to_bits());

        // Parsing leaves resistor expressions deferred. Circuit construction
        // consumes exactly one normal draw, and observation must consume none.
        let actual_next = netlist.params.random().next_standard_normal();
        let expected_next = replay.next_standard_normal();
        assert_eq!(
            actual_next.to_bits(),
            expected_next.to_bits(),
            "publishing or reading an installed parameter must not advance the statistical stream"
        );
    }

    #[test]
    fn nonzero_branch_form_resistor_reports_raw_instance_r() {
        let deck = "\
nonzero branch-form raw resistor parameter
.options device zeroresistancetol=1
V1 in 0 1
RTHRESH in 0 0.3 RMOD
.model RMOD R (R=2)
.op
.end
";
        let netlist = Netlist::parse(deck).expect("branch-form deck parses");
        let engine = xyce_engine();
        let circuit = engine
            .build_circuit(&netlist)
            .expect("nonzero branch-form resistor builds");
        assert!(
            circuit.resistor_storage().names.is_empty(),
            "the configured threshold must route this resistor through branch form"
        );
        assert_eq!(circuit.resistor_branches.names, ["RTHRESH"]);
        assert_eq!(
            circuit.resistor_branches.resistances[0].to_bits(),
            0.6_f64.to_bits(),
            "the branch equation must retain the electrically scaled resistance"
        );
        assert_eq!(
            circuit.resistor_branches.reported_resistances[0].to_bits(),
            0.3_f64.to_bits(),
            "the parameter probe must retain the unmultiplied instance R"
        );

        let result = engine
            .run_dc_op(&netlist)
            .expect("nonzero branch-form operating point solves");
        assert_eq!(
            result
                .try_dc_observable_named("rthresh:r")
                .expect("branch-form R parameter is retained")
                .to_bits(),
            0.3_f64.to_bits()
        );
        let current = result
            .try_dc_observable_named("I(RTHRESH)")
            .expect("branch-form current is retained");
        assert!((current - 1.0 / 0.6).abs() < 1.0e-12);
    }

    #[test]
    fn broad_statistical_resistor_observables_preserve_gaussian_moments() {
        use std::fmt::Write as _;

        const SAMPLE_COUNT: usize = 10_000;
        let mut deck = String::with_capacity(SAMPLE_COUNT * 48);
        deck.push_str(
            "broad statistical installed-value observables\n.options seed=1\nV1 in 0 1\n",
        );
        for index in 1..=SAMPLE_COUNT {
            let expression = if index % 2 == 0 {
                "agauss(100,10,10)"
            } else {
                "gauss(100,0.1,10)"
            };
            writeln!(deck, "R{index} in 0 {{{expression}}}")
                .expect("writing to a String cannot fail");
        }
        deck.push_str(".op\n.end\n");

        let netlist = Netlist::parse(&deck).expect("broad statistical deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("broad statistical operating point solves");

        // Welford's recurrence avoids subtracting two large, nearly equal
        // raw moments and matches the population standard deviation used by
        // the historical BUG_39 wrappers.
        let mut count = 0usize;
        let mut mean = 0.0;
        let mut second_moment = 0.0;
        for index in 1..=SAMPLE_COUNT {
            let value = result
                .try_dc_observable_named(&format!("r{index}:r"))
                .unwrap_or_else(|| panic!("missing installed observable R{index}:R"));
            assert!(value.is_finite(), "R{index}:R must be finite");
            count += 1;
            let delta = value - mean;
            mean += delta / count as Value;
            second_moment += delta * (value - mean);
        }
        let standard_deviation = (second_moment / count as Value).sqrt();
        assert_eq!(count, SAMPLE_COUNT);
        assert!(
            (mean - 100.0).abs() < 0.05,
            "Gaussian installed-value mean {mean} differs from 100"
        );
        assert!(
            (standard_deviation - 1.0).abs() < 0.05,
            "Gaussian installed-value standard deviation {standard_deviation} differs from 1"
        );
    }

    #[test]
    fn modeled_solution_dependent_resistor_uses_model_temperature_law_and_observables() {
        let deck = r#"modeled solution-dependent resistor
VCTRL ctrl 0 2
RCTRL ctrl 0 1
VIN in 0 1
RDYN in out {0.5*V(ctrl)} RMOD TC1=0.1 TC2=0.2
RLOAD out 0 2
.model RMOD R (TCE=3)
.op
.end
"#;
        let netlist = Netlist::parse(deck).expect("deck parses");
        let config = crate::engine::SimulationConfig {
            temperature: crate::constants::celsius_to_kelvin(37.0),
            ..Default::default()
        };
        let result = Engine::new(config)
            .run_dc_op(&netlist)
            .expect("modeled solution-dependent resistor solves");

        let resistance = 1.01_f64.powf(30.0);
        let expected_current = 1.0 / (resistance + 2.0);
        let expected_voltage = 2.0 * expected_current;
        let expected_power = resistance * expected_current * expected_current;

        assert!((result.try_voltage_named("out").unwrap() - expected_voltage).abs() < 1.0e-9);
        assert!(
            (result.try_dc_observable_named("I(RDYN)").unwrap() - expected_current).abs() < 1.0e-9
        );
        assert!(
            (result.try_dc_observable_named("P(rdyn)").unwrap() - expected_power).abs() < 1.0e-9
        );
        assert!(
            (result.try_dc_observable_named("W(RdYn)").unwrap() - expected_power).abs() < 1.0e-9
        );
    }

    #[test]
    fn parameter_dc_sweep_observables_use_each_rebuilt_circuit() {
        let deck = "\
parameter-dependent DC observable
.param RVAL=1
V1 in 0 4
R1 in 0 {RVAL}
.dc RVAL 1 4 1
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let results = Engine::default()
            .run_dc_sweep(&netlist, "RVAL", 1.0, 4.0, 1.0)
            .expect("parameter DC sweep solves");

        assert_eq!(results.len(), 4);
        for (resistance, result) in &results {
            let expected_current = 4.0 / resistance;
            let actual = result
                .try_dc_observable_named("I(R1)")
                .expect("per-point resistor current is retained");
            assert!(
                (actual - expected_current).abs() < 1e-12,
                "R={resistance}: expected I(R1)={expected_current}, got {actual}"
            );
        }
    }

    #[test]
    fn explicit_branch_resistor_observables_use_solved_lead_current() {
        let deck = "\
zero-resistance branch observable
V1 in 0 1
R1 in mid 1
RZERO mid 0 0
.op
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("zero-resistance branch circuit solves");

        let current = result
            .try_dc_observable_named("I(RZERO)")
            .expect("explicit resistor branch current is retained");
        let power = result
            .try_dc_observable_named("P(RZERO)")
            .expect("explicit resistor branch power is retained");
        let resistance = result
            .try_dc_observable_named("rzero:r")
            .expect("explicit resistor branch resistance is retained");
        assert!((current - 1.0).abs() < 1e-12, "expected 1 A, got {current}");
        assert!(power.abs() < 1e-12, "expected zero power, got {power}");
        assert_eq!(resistance.to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn xyce_thermal_resistor_observable_uses_reported_material_resistance() {
        let deck = "\
thermal reported resistance observable
V1 in 0 1
R1 in 0 RMOD L=2 A=1 M=2
.MODEL RMOD R (LEVEL=2 RESISTIVITY=1e-8 HEATCAPACITY=1)
.op
.end
";
        let netlist = Netlist::parse(deck).expect("thermal resistor deck parses");
        let result = xyce_engine()
            .run_dc_op(&netlist)
            .expect("thermal resistor operating point solves");
        let reported = result
            .try_dc_observable_named("r1:r")
            .expect("thermal reported resistance is retained");

        // The electrical branch is 1e-8 ohm after M=2; Xyce's R probe reports
        // the unmultiplied 2e-8-ohm material resistance used by that load.
        assert_eq!(reported.to_bits(), 2.0e-8_f64.to_bits());
        let current = result
            .try_dc_observable_named("I(R1)")
            .expect("thermal resistor current is retained");
        assert!(
            (current - 1.0e8).abs() <= 1.0e-6,
            "thermal electrical branch must retain its separately scaled resistance, got I={current}"
        );
    }

    #[test]
    fn dc_sweep_supports_nonlinear_independent_current_sources() {
        let deck = "\
current source nonlinear dc sweep
I1 in 0 0
D1 0 in DMOD
.model DMOD D(IS=1e-14 N=1)
.dc I1 1n 1u 4.995e-7
.print dc V(in)
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let results = Engine::default()
            .run_dc_sweep(&netlist, "I1", 1.0e-9, 1.0e-6, 4.995e-7)
            .expect("current-source nonlinear DC sweep solves");

        assert_eq!(results.len(), 3);
        let voltages = results
            .iter()
            .map(|(_, result)| result.try_voltage_named("in").expect("node is present"))
            .collect::<Vec<_>>();
        assert!(
            voltages.windows(2).all(|pair| pair[0] > pair[1]),
            "diode voltage should become more negative as source current increases: {voltages:?}"
        );
    }

    #[test]
    fn dc_sweep_reports_polished_high_current_diode_source_branch_current() {
        let deck = "\
high current diode branch current polish
.OPTIONS DEVICE TNOM=25 TEMP=25
VD 1 0 DC 0.05
D1 1 0 DXX
.MODEL DXX D (LEVEL=2 IS=1e-18 N=1)
.DC VD 1.2 1.2 1
.PRINT DC V(1) I(VD)
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let results = Engine::default()
            .run_dc_sweep(&netlist, "VD", 1.2, 1.2, 1.0)
            .expect("DC sweep solves");

        assert_eq!(results.len(), 1);
        let result = &results[0].1;
        let voltage = result
            .try_voltage_named("1")
            .expect("swept node voltage is present");
        assert!(
            (voltage - 1.2).abs() <= 1.0e-12,
            "expected ideal source to force V(1)=1.2, got {voltage}"
        );

        let vt = crate::constants::thermal_voltage(crate::constants::celsius_to_kelvin(25.0));
        let expected = -1.0e-18 * ((1.2 / vt).exp() - 1.0);
        let current = result
            .branch_current_named("VD")
            .expect("VD branch current is present");
        let rel = (current - expected).abs() / expected.abs();
        assert!(
            rel <= 5.0e-3,
            "expected diode source current near Shockley value {expected:.12e}, got {current:.12e} (rel={rel:.3e})"
        );

        let diode_current = result
            .try_dc_observable_named("I(D1)")
            .expect("native diode lead current is retained");
        assert!(
            diode_current.is_finite() && diode_current > 0.0,
            "expected a finite forward diode lead current, got {diode_current}"
        );
    }

    #[test]
    fn xyce_dc_sweep_preserves_the_nox_accepted_bjt_iterate() {
        let deck = "\
Xyce NOX accepted-iterate regression
VCC 4 0 DC 12
RC 3 4 2k
RB 4 5 377k
VMON1 5 1 0
VMON2 3 2 0
Q1 2 1 0 NBJT
.MODEL NBJT NPN (BF=100)
.OPTIONS DEVICE TEMP=15
.DC VCC 0 12 1
.END
";
        let netlist = Netlist::parse(deck).expect("Xyce BJT sweep parses");
        let mut engine = xyce_engine();
        engine.config.numerical_policy = Some(crate::config::NumericalPolicy::XYCE);
        let results = engine
            .run_dc_sweep(&netlist, "VCC", 0.0, 12.0, 1.0)
            .expect("Xyce BJT DC sweep solves");

        assert_eq!(results.len(), 13);
        let final_result = &results.last().expect("12 V point exists").1;
        // Xyce 7.10 with TEMP=15.0082375922814 and TNOM=27.008580646619,
        // scaling both absolute temperatures by (k/q)_SI / (k/q)_Xyce.
        // This preserves their ratio and matches both thermal voltages.
        let base_voltage = final_result
            .try_voltage_named("1")
            .expect("base voltage is retained");
        let collector_voltage = final_result
            .try_voltage_named("2")
            .expect("collector voltage is retained");
        assert!(
            (base_voltage - 8.176917419390355e-1).abs() <= 5.0e-10,
            "expected Xyce's accepted base-voltage iterate, got {base_voltage:.17e}"
        );
        assert!(
            (collector_voltage - 6.067739906143141).abs() <= 5.0e-10,
            "expected Xyce's accepted collector-voltage iterate, got {collector_voltage:.17e}"
        );
        assert!(
            (base_voltage - 8.176914914916084e-1).abs() > 1.0e-7,
            "Xyce mode must not replace the accepted NOX iterate with RSpice's native polish"
        );
    }

    #[test]
    fn dc_sweep_supports_dependent_parameter_sources() {
        let deck = "\
parameter dc sweep
.param testnorm={0.5K}
.param r1value={testnorm*2.0}
R2 1 0 7k
R1 1 2 {r1value}
V1 2 0 1000
.dc testnorm 0.5k 0.7k 0.1k
.print dc testnorm V(1)
.end
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let results = Engine::default()
            .run_dc_sweep(&netlist, "testnorm", 0.5e3, 0.7e3, 0.1e3)
            .expect("parameter DC sweep solves");

        assert_eq!(results.len(), 3);
        for ((actual_sweep, result), (expected_sweep, expected_voltage)) in results.iter().zip([
            (500.0, 875.0),
            (600.0, 853.6585365853658),
            (700.0, 833.3333333333334),
        ]) {
            assert!(
                (actual_sweep - expected_sweep).abs() < 1.0e-12,
                "unexpected sweep point {actual_sweep}, expected {expected_sweep}"
            );
            let actual_voltage = result
                .try_voltage_named("1")
                .expect("swept node voltage is present");
            assert!(
                (actual_voltage - expected_voltage).abs() < 1.0e-9,
                "unexpected V(1) at testnorm={actual_sweep}: {actual_voltage}, expected {expected_voltage}"
            );
        }
    }
}
