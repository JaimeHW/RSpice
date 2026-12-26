//! Verilog-A Device Integration
//!
//! This module provides integration between the rspice-veriloga compiler
//! and the rspice-core simulation engine. It re-exports the key types
//! and provides adapter methods for circuit simulation.
//!
//! # Feature Gating
//!
//! This module is only available when the `veriloga` feature is enabled.

// Re-export core types from rspice-veriloga
pub use rspice_veriloga::{
    CompileResult,
    CompilerOptions,
    // Compiler infrastructure
    VerilogACompiler as Compiler,
    // Compiled model
    codegen::CompiledModel,
    codegen::CompiledParameter,
    codegen::StampIndex,
    codegen::StampLocation,

    device::DeviceBuilder,
    device::FixedStampInputs,
    device::JacobianEntry,
    // One `ddt` operand's charge and accepted history, as the transient step
    // controller's charge-truncation walk consumes them.
    device::RuntimeDynamicCharge,

    // Device types
    device::VerilogADevice,
    device::VerilogADeviceCheckpoint,
    error::CompileError,

    // VM context for advanced usage
    vm::{VerilogAEvaluationMode, VmContext},
};

pub(crate) mod framed;

use crate::device::StampError;
use crate::{Complex64, Value};

/// The analog backend this build runs runtime-compiled Verilog-A on.
pub(crate) fn runtime_analog_backend() -> crate::backends::AnalogBackend {
    use crate::backends::AnalogBackend;
    use rspice_veriloga::device::RuntimeBackend;
    match VerilogADevice::RUNTIME_BACKEND {
        RuntimeBackend::NativeJit => AnalogBackend::NativeJit,
        RuntimeBackend::WasmJit => AnalogBackend::WasmJit,
        RuntimeBackend::Interpreter => AnalogBackend::Interpreter,
    }
}

/// Record, for the run on this thread, that a runtime module answered a
/// small-signal analysis on this build's runtime backend.
pub(crate) fn record_small_signal() {
    use crate::backends::ExecutionBackends;
    if !crate::backends::is_recording() {
        return;
    }
    crate::backends::record(&ExecutionBackends {
        small_signal: Some(runtime_analog_backend()),
        ..ExecutionBackends::default()
    });
}

/// One instance's terminal voltages at the iterate the solver handed it.
///
/// The iterate itself is finite — it is the module's own arithmetic that left
/// its domain — so these are the numbers a user needs to see to understand why
/// the evaluation failed.
fn terminal_iterate_summary(device: &VerilogADevice, circuit_voltages: &[Value]) -> String {
    let terminals = device
        .terminal_names()
        .iter()
        .enumerate()
        .map(|(terminal, name)| {
            // Device node ids are 1-based over the MNA solution; 0 is ground.
            let node = device.node_for_terminal(terminal);
            let voltage = if node == 0 {
                Some(0.0)
            } else {
                circuit_voltages.get(node - 1).copied()
            };
            match voltage {
                Some(voltage) => format!("{name}={voltage:.6e}"),
                None => format!("{name}=<unmapped>"),
            }
        })
        .collect::<Vec<_>>();
    format!("[{}]", terminals.join(", "))
}

/// Classify one stamping failure: a non-finite evaluation is a rejectable
/// trial, so the Newton loops can cut dt or step the sources instead of ending
/// the run. Every other fault is structural and keeps its wording.
///
/// `InvalidNumericResult` is the compiler's non-finite-arithmetic variant, and
/// only that. The refusals that share its shape without depending on the
/// iterate — a Zi layout the runtime will not execute, an index that rounds
/// outside the representable range — carry `InvalidRuntimeOperation` and fall
/// into the structural arm with everything else.
fn stamp_failure(
    device: &VerilogADevice,
    circuit_voltages: &[Value],
    error: &rspice_veriloga::vm::VmError,
) -> StampError {
    match error {
        rspice_veriloga::vm::VmError::Aborted => StampError::Aborted,
        rspice_veriloga::vm::VmError::InvalidNumericResult(detail) => StampError::nonfinite_trial(
            device.name.clone(),
            format!(
                "Verilog-A device '{}' produced a non-finite value at a trial iterate {}: {detail}",
                device.name,
                terminal_iterate_summary(device, circuit_voltages),
            ),
        ),
        other => StampError::Structural(format!(
            "Verilog-A device '{}' stamping failed: {other}",
            device.name
        )),
    }
}

/// Collection of Verilog-A devices in a circuit
///
/// This provides efficient storage and stamping for multiple Verilog-A devices.
#[derive(Debug, Default)]
pub struct VerilogADevices {
    /// Device instances
    devices: Instances,
    /// The linear model each device's latest limited Newton stamp of an
    /// operating point put on its terminal rows, one per device, while
    /// [`Self::newton_models_current`] says that stamp was the latest; the
    /// buffers are kept across other stamps so a Newton iteration allocates
    /// nothing.
    newton_models: Vec<TerminalCurrentModel>,
    /// Whether the latest stamp was a limited Newton stamp of an operating
    /// point, so [`Self::newton_models`] describes it.
    newton_models_current: bool,
    /// Whether the operating-point iterate solved from those stamps moves some
    /// terminal current by more than the tolerance allows.
    newton_currents_unsettled: bool,
    /// Whether the transient point being accepted lies on a corner of the
    /// circuit's sources; see [`Self::mark_pending_source_corner`].
    source_corner: (bool, bool),
    /// The instances with a `slew` operator, which follow the Newton solve of
    /// a time step iterate by iterate.
    rate_limited: Vec<usize>,
    /// Images done with, whose buffers the next ones to roll back to take
    /// over.
    spare: SpareImages,
    /// Of an image: where it goes when it is done with.
    returns_to: Option<SpareImages>,
    /// Of the image of an attempted time step
    /// ([`Self::refresh_attempt_image`]): which instances it holds, one after
    /// the other in [`Self::devices`]. `None` where it holds them all.
    held: Option<Vec<usize>>,
    /// The instances such an image was taken from, to check what it leaves
    /// out where it is put back.
    #[cfg(debug_assertions)]
    taken_from: Vec<VerilogADevice>,
}

/// The images of a collection that nothing will be rolled back to any more.
///
/// A solver holds several at a time, one inside the span of another, and puts
/// back only some of them. Each is taken from here before a new one is made,
/// and only what was taken from here comes back, so there are never more than
/// it held at once. A copy in the buffers of an
/// earlier image writes the few values that changed since, where a new one
/// allocates and writes every vector of every instance.
#[derive(Debug, Default, Clone)]
struct SpareImages(std::sync::Arc<std::sync::Mutex<Vec<VerilogADevices>>>);

impl SpareImages {
    fn images(&self) -> std::sync::MutexGuard<'_, Vec<VerilogADevices>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Drop for VerilogADevices {
    fn drop(&mut self) {
        if let Some(spare) = self.returns_to.take() {
            let image = std::mem::take(self);
            spare.images().push(image);
        }
    }
}

/// Field by field, so that [`Clone::clone_from`] reuses every buffer of every
/// instance: the transient stepper refreshes its rollback copy of the whole
/// collection once per step.
impl Clone for VerilogADevices {
    fn clone(&self) -> Self {
        let Self {
            devices,
            newton_models,
            newton_models_current,
            newton_currents_unsettled,
            source_corner,
            rate_limited,
            spare: _,
            returns_to: _,
            held,
            #[cfg(debug_assertions)]
            taken_from,
        } = self;
        Self {
            devices: devices.clone(),
            newton_models: newton_models.clone(),
            newton_models_current: *newton_models_current,
            newton_currents_unsettled: *newton_currents_unsettled,
            source_corner: *source_corner,
            rate_limited: rate_limited.clone(),
            spare: SpareImages::default(),
            returns_to: None,
            held: held.clone(),
            #[cfg(debug_assertions)]
            taken_from: taken_from.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            devices,
            newton_models,
            newton_models_current,
            newton_currents_unsettled,
            source_corner,
            rate_limited,
            spare: _,
            returns_to: _,
            held,
            #[cfg(debug_assertions)]
            taken_from,
        } = source;
        self.devices.clone_from(devices);
        self.held.clone_from(held);
        #[cfg(debug_assertions)]
        self.taken_from.clone_from(taken_from);
        // Models that describe no current stamp are never read.
        if *newton_models_current {
            self.newton_models.clone_from(newton_models);
        }
        self.newton_models_current = *newton_models_current;
        self.newton_currents_unsettled = *newton_currents_unsettled;
        self.source_corner = *source_corner;
        self.rate_limited.clone_from(rate_limited);
    }
}

/// The instances, readable freely and writable only through
/// [`Self::edit`], which forgets every small-signal linearization measured
/// from them: whatever the edit changes, a sweep never stamps a stale one.
#[derive(Debug, Default)]
struct Instances {
    devices: Vec<VerilogADevice>,
    small_signal: rspice_veriloga::small_signal::SmallSignalCache,
    noise: rspice_veriloga::small_signal::SmallSignalCache<
        Option<rspice_veriloga::small_signal::SmallSignalNoise>,
    >,
    stimulus: rspice_veriloga::small_signal::SmallSignalCache<
        Option<rspice_veriloga::small_signal::AcStimulus>,
    >,
    /// The analysis point every instance was last set to, until the next
    /// edit.
    point: Option<AnalysisPoint>,
    /// Where every instance was last evaluated, until the next edit.
    evaluated: LastEvaluation,
    fixed: FixedStamps,
    walks: std::sync::OnceLock<StepWalks>,
}

/// The instances the walks of a time step have something to do for, by the
/// place each has in the collection. What they are asked is a fact of their
/// module, so it holds until an instance is added or replaced.
#[derive(Debug)]
struct StepWalks {
    /// Those with an event, limiter, filter, delay, task or step request.
    waiting: Vec<usize>,
    /// Those accepting a step moves something on in.
    keeping: Vec<usize>,
    /// Those that integrate a charge or a flux.
    charged: Vec<usize>,
}

/// The stamps of the instances whose equations no unknown and no step changes
/// ([`VerilogADevice::stamp_is_fixed`]), each from one evaluation.
///
/// Such an instance is not evaluated at the points it is stamped or accepted
/// at: it holds nothing anything reads that depends on one. What makes a kept
/// stamp stale is listed at [`FixedStampInputs`]; they are compared after
/// every edit of an instance, before the next stamp.
#[derive(Debug, Default)]
struct FixedStamps {
    /// One per instance, `None` where every stamp is an evaluation.
    kept: Vec<Option<KeptStamp>>,
    matrix: Vec<(usize, usize, Value)>,
    sources: Vec<(usize, Value)>,
    /// Whether no instance was edited since `kept` was compared.
    compared: bool,
}

#[derive(Debug)]
struct KeptStamp {
    inputs: FixedStampInputs,
    matrix: std::ops::Range<usize>,
    sources: std::ops::Range<usize>,
}

/// The matrix entries `(row, column, value)` and the sources `(row, value)` of
/// one stamp.
type StampParts<'a> = (&'a [(usize, usize, Value)], &'a [(usize, Value)]);

impl FixedStamps {
    fn forget(&mut self) {
        self.kept.clear();
        self.matrix.clear();
        self.sources.clear();
        self.compared = false;
    }

    /// Bring `kept` up to date with `devices`, solved for `unknowns`.
    fn refresh(&mut self, devices: &mut [VerilogADevice], unknowns: usize) {
        if std::mem::replace(&mut self.compared, true) {
            return;
        }
        let stand = self.kept.len() == devices.len()
            && std::iter::zip(&self.kept, &*devices).all(|(kept, device)| match kept {
                Some(kept) => device.stamp_is_fixed() && device.stands_on(&kept.inputs),
                None => !device.stamp_is_fixed(),
            });
        if stand {
            return;
        }
        let mut last = std::mem::take(self);
        self.compared = true;
        let zero = vec![0.0; unknowns];
        for (index, device) in devices.iter_mut().enumerate() {
            if !device.stamp_is_fixed() {
                self.kept.push(None);
                continue;
            }
            let (matrix, sources) = (self.matrix.len(), self.sources.len());
            let stands = (last.kept.get_mut(index))
                .and_then(Option::take)
                .filter(|kept| device.stands_on(&kept.inputs));
            let inputs = if let Some(kept) = stands {
                self.matrix.extend_from_slice(&last.matrix[kept.matrix]);
                self.sources.extend_from_slice(&last.sources[kept.sources]);
                Some(kept.inputs)
            } else {
                // An instance with no value at zero is evaluated where it is
                // stamped, and what is wrong with it is told from there.
                device
                    .try_fixed_stamp(
                        &zero,
                        |row, column, value| self.matrix.push((row, column, value)),
                        |row, value| self.sources.push((row, value)),
                    )
                    .is_ok()
                    .then(|| device.fixed_stamp_inputs())
            };
            if inputs.is_none() {
                self.matrix.truncate(matrix);
                self.sources.truncate(sources);
            }
            self.kept.push(inputs.map(|inputs| KeptStamp {
                inputs,
                matrix: matrix..self.matrix.len(),
                sources: sources..self.sources.len(),
            }));
        }
    }

    /// The entries and sources kept for instance `index`.
    fn get(&self, index: usize) -> Option<StampParts<'_>> {
        let kept = self.kept.get(index)?.as_ref()?;
        Some((
            &self.matrix[kept.matrix.clone()],
            &self.sources[kept.sources.clone()],
        ))
    }
}

/// What an instance refused, with the instance's name.
type InstanceError = (String, rspice_veriloga::vm::VmError);

/// The solution every instance was last evaluated at.
///
/// A time step evaluates each instance at its solution to prove the residual,
/// again to look for events and finish requests, and again before it accepts
/// the state. Nothing is set in between, so the later two find what the first
/// left.
#[derive(Debug, Default)]
struct LastEvaluation {
    at: Vec<Value>,
    /// Whether every instance still is as that evaluation left it.
    stands: bool,
    /// The instances a further evaluation there would change
    /// ([`VerilogADevice::evaluation_repeats`]), which are evaluated again.
    unrepeatable: Vec<usize>,
}

impl LastEvaluation {
    fn stands_at(&self, solution: &[Value]) -> bool {
        self.stands
            && self.at.len() == solution.len()
            && std::iter::zip(&self.at, solution).all(|(at, value)| at.to_bits() == value.to_bits())
    }
}

/// What [`VerilogADevices::set_analysis_point`] sets on every instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AnalysisPoint {
    analysis: u8,
    phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    time: u64,
    initial_step: bool,
    final_step: bool,
}

impl std::ops::Deref for Instances {
    type Target = Vec<VerilogADevice>;

    fn deref(&self) -> &Self::Target {
        &self.devices
    }
}

impl Clone for Instances {
    fn clone(&self) -> Self {
        let Self {
            devices,
            small_signal,
            noise,
            stimulus,
            point,
            // A copy is evaluated on its own.
            evaluated: _,
            fixed: _,
            walks: _,
        } = self;
        Self {
            devices: devices.clone(),
            small_signal: small_signal.clone(),
            noise: noise.clone(),
            stimulus: stimulus.clone(),
            point: *point,
            evaluated: LastEvaluation::default(),
            fixed: FixedStamps::default(),
            walks: Default::default(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            devices,
            small_signal,
            noise,
            stimulus,
            point,
            evaluated: _,
            fixed: _,
            walks: _,
        } = source;
        self.devices.clone_from(devices);
        self.small_signal.clone_from(small_signal);
        self.noise.clone_from(noise);
        self.stimulus.clone_from(stimulus);
        self.point = *point;
        self.evaluated.stands = false;
        // The variables are the source's now, not those the evaluations of
        // the stamps kept here left.
        self.fixed.forget();
        self.walks.take();
    }
}

/// `devices` at the places `at`, which ascend.
fn at_places<'a>(
    devices: &'a mut [VerilogADevice],
    at: &'a [usize],
) -> impl Iterator<Item = &'a mut VerilogADevice> {
    let (mut rest, mut passed) = (devices.iter_mut(), 0);
    at.iter().filter_map(move |&place| {
        let device = rest.nth(place - passed);
        passed = place + 1;
        device
    })
}

impl Instances {
    /// The instances themselves, to add, remove or replace.
    fn members(&mut self) -> &mut Vec<VerilogADevice> {
        self.edit();
        self.walks.take();
        &mut self.devices
    }

    fn walks(&self) -> &StepWalks {
        let places = |asked: &dyn Fn(&VerilogADevice) -> bool| {
            (self.devices.iter().enumerate())
                .filter(|(_, device)| asked(device))
                .map(|(place, _)| place)
                .collect()
        };
        self.walks.get_or_init(|| StepWalks {
            waiting: places(&|device| !device.asks_nothing_of_a_step()),
            keeping: places(&VerilogADevice::keeps_accepted_state),
            charged: places(&|device| device.dynamic_charge_count() > 0),
        })
    }

    fn edit(&mut self) -> &mut [VerilogADevice] {
        self.fixed.compared = false;
        self.evaluating()
    }

    /// As [`Self::edit`], for a caller that only evaluates the instances or
    /// moves on what a `ddt` left: nothing a kept stamp is made from.
    fn evaluating(&mut self) -> &mut [VerilogADevice] {
        self.small_signal.forget();
        self.noise.forget();
        self.stimulus.forget();
        self.point = None;
        self.evaluated.stands = false;
        &mut self.devices
    }

    /// Every instance has just been evaluated at `solution`.
    fn note_evaluation(&mut self, solution: &[Value]) {
        let LastEvaluation {
            at,
            stands,
            unrepeatable,
        } = &mut self.evaluated;
        at.clear();
        at.extend_from_slice(solution);
        unrepeatable.clear();
        unrepeatable.extend(
            self.devices
                .iter()
                .enumerate()
                .filter(|(_, device)| !device.evaluation_repeats())
                .map(|(index, _)| index),
        );
        *stands = true;
    }

    /// Evaluate at `solution` every instance that is not already as an
    /// evaluation there leaves it. One whose stamp is kept has nothing to
    /// evaluate.
    fn evaluate(&mut self, solution: &[Value]) -> Result<(), InstanceError> {
        let evaluate = |device: &mut VerilogADevice| {
            device
                .try_stamp(solution, |_, _, _| {}, |_, _| {})
                .map_err(|error| (device.name.to_string(), error))
        };
        if !self.evaluated.stands_at(solution) {
            self.fixed.refresh(&mut self.devices, solution.len());
            self.evaluating();
            for (index, device) in self.devices.iter_mut().enumerate() {
                if self.fixed.get(index).is_none() {
                    evaluate(device)?;
                }
            }
            self.note_evaluation(solution);
            return Ok(());
        }
        #[cfg(debug_assertions)]
        for (index, device) in self.devices.iter().enumerate() {
            assert!(
                self.evaluated.unrepeatable.contains(&index)
                    || self.fixed.get(index).is_some()
                    || device.evaluation_stands(solution),
                "a second evaluation of '{}' at one point differs from the first",
                device.name
            );
        }
        // The rest are as they were, so the evaluation goes on standing.
        for &index in &self.evaluated.unrepeatable {
            evaluate(&mut self.devices[index])?;
        }
        Ok(())
    }
}

/// One device's limited Newton stamp as it bears on its terminal currents.
///
/// A terminal row's stamp is the device's own linearization: its conductances
/// times the stamp point, less the equivalent source, is the current the
/// device carried there, whatever the conductances are. The current the next
/// iterate predicts differs from it by the conductances times the step. The
/// iterate has settled the device when that predicted change is within
/// tolerance of the current, the test SPICE devices apply to their branch
/// currents. It is what keeps a solution off a Jacobian that disagrees with
/// the currents: Newton then steps to wherever that Jacobian says KCL holds,
/// which predicts a change as large as the current it fails to balance.
#[derive(Debug, Default)]
struct TerminalCurrentModel {
    /// Each terminal row with the current the device carried on it.
    rows: Vec<(usize, Value)>,
    /// Each conductance on a terminal row: its row's slot in `rows`, its
    /// column, its value and the column's value at the stamp point.
    conductances: Vec<(usize, usize, Value, Value)>,
    /// The stamp's raw matrix entries and sources, empty between stamps.
    entries: Vec<(usize, usize, Value)>,
    sources: Vec<(usize, Value)>,
}

impl Clone for TerminalCurrentModel {
    fn clone(&self) -> Self {
        let Self {
            rows,
            conductances,
            entries,
            sources,
        } = self;
        Self {
            rows: rows.clone(),
            conductances: conductances.clone(),
            entries: entries.clone(),
            sources: sources.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            rows,
            conductances,
            entries,
            sources,
        } = source;
        self.rows.clone_from(rows);
        self.conductances.clone_from(conductances);
        self.entries.clone_from(entries);
        self.sources.clone_from(sources);
    }
}

impl TerminalCurrentModel {
    /// Reduce the recorded stamp to the device's terminal rows at the point
    /// it was stamped at. `terminal_rows` are matrix rows (ground excluded).
    fn reduce(&mut self, terminal_rows: impl IntoIterator<Item = usize>, at: &[Value]) {
        self.rows.clear();
        self.conductances.clear();
        for row in terminal_rows {
            if !self.rows.iter().any(|&(known, _)| known == row) {
                self.rows.push((row, 0.0));
            }
        }
        for &(row, column, value) in &self.entries {
            let Some(slot) = self.rows.iter().position(|&(known, _)| known == row) else {
                continue;
            };
            let column_value = at.get(column).copied().unwrap_or(0.0);
            self.rows[slot].1 += value * column_value;
            self.conductances.push((slot, column, value, column_value));
        }
        for &(row, value) in &self.sources {
            if let Some(slot) = self.rows.iter().position(|&(known, _)| known == row) {
                self.rows[slot].1 -= value;
            }
        }
        self.entries.clear();
        self.sources.clear();
    }

    /// Whether moving to `solution` changes every terminal current by no more
    /// than the device tolerance allows.
    fn settled(
        &self,
        solution: &[Value],
        criteria: crate::device::NonlinearConvergenceCriteria,
    ) -> bool {
        let mut change = vec![0.0; self.rows.len()];
        for &(slot, column, value, column_value) in &self.conductances {
            let Some(&next) = solution.get(column) else {
                return false;
            };
            change[slot] += value * (next - column_value);
        }
        self.rows
            .iter()
            .zip(&change)
            .all(|(&(_, current), &change)| {
                let tolerance = criteria.current_tolerance()
                    + criteria.relative_tolerance() * current.abs().max((current + change).abs());
                change.abs() <= tolerance
            })
    }
}

impl VerilogADevices {
    /// Create an empty collection
    pub fn new() -> Self {
        Self::default()
    }

    /// An image of every instance to [`Self::roll_back`] to.
    pub(crate) fn rollback_image(&mut self) -> Self {
        let spare = self.spare.images().pop();
        let mut image = match spare {
            Some(mut image) => {
                image.clone_from(self);
                image
            }
            None => self.clone(),
        };
        image.returns_to = Some(self.spare.clone());
        image
    }

    /// Make `self` the image of `live` to [`Self::roll_back`] to while a time
    /// step is tried, in the buffers of the last one.
    ///
    /// It leaves out the instances a given-up attempt leaves nothing on
    /// ([`VerilogADevice::attempt_leaves_nothing`]). Such an image may be put
    /// back only before the attempt is accepted, and only on the instances it
    /// was taken from, which are then to be evaluated before anything reads
    /// their candidate. An image taken around a probe, whose instances go on
    /// to be accepted as they were, is [`Self::rollback_image`].
    pub(crate) fn refresh_attempt_image(&mut self, live: &Self) {
        if !live
            .devices
            .iter()
            .any(VerilogADevice::attempt_leaves_nothing)
        {
            self.clone_from(live);
            return;
        }
        self.newton_models_current = live.newton_models_current;
        if live.newton_models_current {
            self.newton_models.clone_from(&live.newton_models);
        }
        self.newton_currents_unsettled = live.newton_currents_unsettled;
        self.source_corner = live.source_corner;
        let held = self.held.get_or_insert_default();
        held.clear();
        let devices = self.devices.members();
        for (index, device) in live.devices.iter().enumerate() {
            if device.attempt_leaves_nothing() {
                continue;
            }
            match devices.get_mut(held.len()) {
                Some(image) => image.clone_from(device),
                None => devices.push(device.clone()),
            }
            held.push(index);
        }
        devices.truncate(held.len());
        #[cfg(debug_assertions)]
        self.taken_from.clone_from(&live.devices);
    }

    /// Return the instances to the image of an attempted step, which holds
    /// the instances `held`.
    fn give_up_attempt(&mut self, mut image: Self, held: &[usize]) {
        #[cfg(debug_assertions)]
        for (index, (live, before)) in self.devices.iter().zip(&image.taken_from).enumerate() {
            assert!(
                held.contains(&index) || live.accepted_state_is_that_of(before),
                "a time step that was given up changed the accepted state of '{}'",
                live.name
            );
        }
        let devices = self.devices.edit();
        for (image, &index) in image.devices.edit().iter_mut().zip(held) {
            let rejected = &mut devices[index];
            image.keep_debug_analog_tasks_of(rejected);
            // A solve goes on from the image, with the count of its iterates.
            image.continue_newton_solve_of(rejected);
            std::mem::swap(image, rejected);
        }
        self.newton_models_current = image.newton_models_current;
        std::mem::swap(&mut self.newton_models, &mut image.newton_models);
        self.newton_currents_unsettled = image.newton_currents_unsettled;
        self.source_corner = image.source_corner;
    }

    /// Return every instance to `image`.
    ///
    /// What it replaces goes to the spare images in the place of `image`, if
    /// `image` came from there. For a copy of one it does not: a transient
    /// rolls back to a copy at every rejected step, and would keep them all.
    pub(crate) fn roll_back(&mut self, mut image: Self) {
        if let Some(held) = image.held.take() {
            self.give_up_attempt(image, &held);
            return;
        }
        // What `$debug` and `$fdebug` wrote in the rejected attempt stays
        // written.
        for (image, rejected) in image.iter_mut().zip(self.iter_mut()) {
            image.keep_debug_analog_tasks_of(rejected);
        }
        // The solve goes on from the image, with the count of its iterates.
        for &index in &self.rate_limited {
            image.devices.devices[index].continue_newton_solve_of(&self.devices[index]);
        }
        let returns_to = image.returns_to.take();
        std::mem::swap(self, &mut image);
        std::mem::swap(&mut self.spare, &mut image.spare);
        image.returns_to = returns_to;
    }

    /// Add a device to the collection
    pub fn add(&mut self, device: VerilogADevice) {
        if device.limits_output_rate() {
            self.rate_limited.push(self.devices.len());
        }
        self.devices.members().push(device);
    }

    /// A step's solve begins; see [`rspice_veriloga_runtime::rate_limit`].
    pub(crate) fn begin_newton_solve(&mut self) {
        self.on_every_rate_limited(VerilogADevice::begin_newton_solve);
    }

    /// The linear system has been solved, so the next evaluation is another
    /// iterate, even at the same solution.
    pub(crate) fn next_newton_iterate(&mut self) {
        self.on_every_rate_limited(VerilogADevice::next_newton_iterate);
    }

    /// The step's solve is over. An evaluation on a line stands for no longer.
    pub(crate) fn end_newton_solve(&mut self) {
        let evaluation_stands =
            self.devices.evaluated.stands && !self.stands_on_a_rate_limit_line();
        self.on_every_rate_limited(VerilogADevice::end_newton_solve);
        self.devices.evaluated.stands = evaluation_stands;
    }

    /// Whether the last evaluation put the output of a `slew` on the line
    /// inside its window.
    pub(crate) fn stands_on_a_rate_limit_line(&self) -> bool {
        self.rate_limited
            .iter()
            .any(|&index| self.devices[index].stands_on_a_rate_limit_line())
    }

    /// Set where the instances with a `slew` operator stand in the solve. No
    /// accepted state changes, so no linearization measured from it does; the
    /// last evaluation answered for another iterate.
    fn on_every_rate_limited(&mut self, set: impl Fn(&mut VerilogADevice)) {
        for &index in &self.rate_limited {
            set(&mut self.devices.devices[index]);
            self.devices.evaluated.stands = false;
        }
    }

    /// Get the number of devices
    pub fn len(&self) -> usize {
        self.devices.len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Get a device by index
    pub fn get(&self, index: usize) -> Option<&VerilogADevice> {
        self.devices.get(index)
    }

    /// Get a mutable device by index
    pub fn get_mut(&mut self, index: usize) -> Option<&mut VerilogADevice> {
        self.devices.edit().get_mut(index)
    }

    /// Iterate over devices
    pub fn iter(&self) -> impl Iterator<Item = &VerilogADevice> {
        self.devices.iter()
    }

    /// Iterate mutably over devices
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut VerilogADevice> {
        self.devices.edit().iter_mut()
    }

    /// Set every instance to the frozen-time analysis point `analysis` at
    /// `time`, with a zero timestep, in `phase`.
    ///
    /// Setting the point the instances already hold changes nothing, so a
    /// frequency sweep that sets it before every point keeps the
    /// linearizations it measured at the first.
    pub(crate) fn set_analysis_point(
        &mut self,
        analysis: u8,
        phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
        time: Value,
        initial_step: bool,
        final_step: bool,
    ) -> Result<(), String> {
        let point = AnalysisPoint {
            analysis,
            phase,
            time: time.to_bits(),
            initial_step,
            final_step,
        };
        if self.devices.point == Some(point) {
            return Ok(());
        }
        for device in self.devices.edit() {
            let instance = device.name.clone();
            device.try_set_analysis_type(analysis).map_err(|error| {
                format!("Verilog-A device '{instance}' equilibrium analysis setup failed: {error}")
            })?;
            device.try_set_analysis_phase(phase).map_err(|error| {
                format!("Verilog-A device '{instance}' analysis phase setup failed: {error}")
            })?;
            device.try_set_time(time).map_err(|error| {
                format!("Verilog-A device '{instance}' equilibrium time setup failed: {error}")
            })?;
            device.try_set_timestep(0.0).map_err(|error| {
                format!("Verilog-A device '{instance}' equilibrium timestep setup failed: {error}")
            })?;
            device
                .try_set_analysis_step(initial_step, final_step)
                .map_err(|error| {
                    format!(
                        "Verilog-A device '{instance}' equilibrium analysis-step setup failed: {error}"
                    )
                })?;
        }
        self.devices.point = Some(point);
        Ok(())
    }

    pub(crate) fn checkpoint_states(&self) -> Result<Vec<VerilogADeviceCheckpoint>, String> {
        self.devices
            .iter()
            .map(|device| {
                device.checkpoint_state().map_err(|error| {
                    format!(
                        "Verilog-A device '{}' checkpoint capture failed: {error}",
                        device.name
                    )
                })
            })
            .collect()
    }

    pub(crate) fn validate_checkpoint_states(
        &self,
        states: &[VerilogADeviceCheckpoint],
    ) -> Result<(), String> {
        if states.len() != self.devices.len() {
            return Err(format!(
                "runtime Verilog-A checkpoint shape mismatch: captured {}, circuit has {}",
                states.len(),
                self.devices.len()
            ));
        }
        for (index, (device, state)) in self.devices.iter().zip(states).enumerate() {
            device.validate_checkpoint_state(state).map_err(|error| {
                format!(
                    "runtime Verilog-A checkpoint instance {index} ('{}') is invalid: {error}",
                    device.name
                )
            })?;
        }
        Ok(())
    }

    /// A copy of these devices in the states a checkpoint captured, to measure
    /// them there. The files the checkpoint names are left alone.
    pub(crate) fn at_checkpoint(
        &self,
        states: &[VerilogADeviceCheckpoint],
    ) -> Result<Self, String> {
        self.validate_checkpoint_states(states)?;
        let mut copy = self.clone();
        for (device, state) in copy.devices.edit().iter_mut().zip(states) {
            device.apply_validated_checkpoint_state(state);
        }
        Ok(copy)
    }

    pub(crate) fn restore_checkpoint_states(
        &mut self,
        states: &[VerilogADeviceCheckpoint],
    ) -> Result<(), String> {
        self.validate_checkpoint_states(states)?;
        for (device, state) in self.devices.edit().iter_mut().zip(states) {
            device.apply_validated_checkpoint_state(state);
            device.restore_checkpoint_files(state).map_err(|error| {
                format!(
                    "runtime Verilog-A checkpoint of '{}' cannot reopen its files: {error}",
                    device.name
                )
            })?;
        }
        Ok(())
    }

    /// Whether any instance holds an `absdelay`, which the corners of the
    /// circuit's sources matter to.
    pub(crate) fn has_delays(&self) -> bool {
        self.devices.iter().any(VerilogADevice::has_delays)
    }

    /// Say whether the transient point about to be accepted lies on a corner
    /// of the circuit's sources.
    pub(crate) fn set_source_corner(&mut self, source: bool, arrival: bool) {
        self.source_corner = (source, arrival);
    }

    pub(crate) fn delay_corners(&self) -> (bool, bool) {
        self.source_corner
    }

    /// Mark the candidate after the last evaluation but before validation.
    /// The mixed hosts need the same clocks until the entire barrier commits.
    pub(crate) fn mark_pending_source_corner(&mut self) -> Result<(), String> {
        let (source, arrival) = self.source_corner;
        if source || arrival {
            for device in self.devices.edit() {
                device
                    .stage_delay_corners(source, arrival)
                    .map_err(|error| format!("Verilog-A delay in '{}': {error}", device.name))?;
            }
        }
        Ok(())
    }

    pub(crate) fn validate_timestep_acceptance(&self) -> Result<(), String> {
        for &place in &self.devices.walks().keeping {
            let device = &self.devices[place];
            device.validate_advance_state().map_err(|error| {
                format!(
                    "Verilog-A device '{}' timestep acceptance failed: {error}",
                    device.name
                )
            })?;
        }
        Ok(())
    }

    /// Publish devices whose continuation state and static activation were
    /// prepared without mutating this live collection.
    pub(crate) fn install_prepared_analysis_continuation(&mut self, devices: Vec<VerilogADevice>) {
        debug_assert_eq!(devices.len(), self.devices.len());
        *self.devices.members() = devices;
    }

    pub(crate) fn apply_validated_timestep_acceptance(&mut self) {
        self.source_corner = (false, false);
        self.devices.walks();
        self.devices.evaluating();
        let Instances { devices, walks, .. } = &mut self.devices;
        for device in at_places(
            devices,
            walks.get().map_or(&[][..], |walks| &walks.keeping[..]),
        ) {
            device.apply_validated_advance_state();
        }
    }

    /// Set temperature for all devices
    pub fn set_temperature(&mut self, temp_k: Value) {
        for device in self.devices.edit() {
            device.set_temperature(temp_k);
        }
    }

    /// Set time for all devices (transient analysis)
    pub fn set_time(&mut self, time: Value) {
        for device in self.devices.edit() {
            device.set_time(time);
        }
    }

    /// Start an operating point's initial-junction load: every named limiter
    /// that has never run starts from its algorithm's starting value.
    pub(crate) fn begin_initial_junction_limiting(&mut self) {
        for device in self.devices.edit() {
            device.begin_initial_junction_limiting();
        }
    }

    /// Evaluate every instance at `solution` without stamping it.
    pub(crate) fn evaluate_at(&mut self, solution: &[Value]) -> Result<(), InstanceError> {
        self.devices.evaluate(solution)
    }

    /// Publish the module variables of instance `index` at its last
    /// evaluation. The pass computes what the evaluation left out and
    /// changes nothing the evaluation found, so that one goes on standing.
    pub(crate) fn observe_variables(
        &mut self,
        index: usize,
        artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
    ) -> Result<&VerilogADevice, InstanceError> {
        let device = &mut self.devices.devices[index];
        match device.observe_variables(artifact) {
            Ok(()) => Ok(device),
            Err(error) => Err((device.name.to_string(), error)),
        }
    }

    /// The instances whose module integrates a charge or a flux, for the
    /// circuit to move on what each integral holds of the solved balance.
    pub(crate) fn iter_charged_mut(&mut self) -> impl Iterator<Item = &mut VerilogADevice> {
        self.devices.evaluating();
        self.devices.walks();
        let Instances { devices, walks, .. } = &mut self.devices;
        at_places(
            devices,
            walks.get().map_or(&[][..], |walks| &walks.charged[..]),
        )
    }

    pub(crate) fn iter_charged(&self) -> impl Iterator<Item = &VerilogADevice> {
        (self.devices.walks().charged.iter()).map(|&place| &self.devices[place])
    }

    /// The instances whose module may have an event, a delay, a task or a
    /// request for the time step: all a walk that looks for one has to ask.
    pub(crate) fn iter_waiting(&self) -> impl Iterator<Item = &VerilogADevice> {
        (self.devices.walks().waiting.iter()).map(|&place| &self.devices[place])
    }

    /// As [`Self::iter_waiting`]. Where there is none, nothing is edited.
    pub(crate) fn iter_waiting_mut(&mut self) -> impl Iterator<Item = &mut VerilogADevice> {
        if !self.devices.walks().waiting.is_empty() {
            self.devices.edit();
        }
        let Instances { devices, walks, .. } = &mut self.devices;
        at_places(
            devices,
            walks.get().map_or(&[][..], |walks| &walks.waiting[..]),
        )
    }

    /// Update voltages for all devices
    pub fn update_all_voltages(&mut self, circuit_voltages: &[Value]) {
        // Evaluated there, every instance holds these voltages already.
        if self.devices.evaluated.stands_at(circuit_voltages) {
            return;
        }
        self.devices
            .fixed
            .refresh(&mut self.devices.devices, circuit_voltages.len());
        self.devices.evaluating();
        for (index, device) in self.devices.devices.iter_mut().enumerate() {
            // An evaluation of such a module loads the unknowns itself, and
            // nothing asks it for them in between.
            let next_loads = device.asks_nothing_of_a_step() && device.takes_time_step();
            if !next_loads && self.devices.fixed.get(index).is_none() {
                device.update_all_voltages(circuit_voltages);
            }
        }
    }

    /// Stamp every device with an explicit named-limiter evaluation policy.
    pub fn try_stamp_all_with_mode<M, R>(
        &mut self,
        circuit_voltages: &[Value],
        mut matrix_add: M,
        mut rhs_add: R,
        mode: VerilogAEvaluationMode,
    ) -> Result<(), StampError>
    where
        M: FnMut(usize, usize, Value),
        R: FnMut(usize, Value),
    {
        self.newton_currents_unsettled = false;
        // Only an operating point is judged by its terminal currents
        // ([`Self::settle_newton_currents`]); a time step has a residual
        // proof of its own, and its stamps are not recorded.
        self.newton_models_current = mode == VerilogAEvaluationMode::NewtonLimited
            && self
                .devices
                .first()
                .is_some_and(|device| !device.takes_time_step());
        if !self.newton_models_current {
            let instances = &mut self.devices;
            instances.evaluating();
            instances
                .fixed
                .refresh(&mut instances.devices, circuit_voltages.len());
            for (index, device) in instances.devices.iter_mut().enumerate() {
                if let Some((matrix, sources)) = instances.fixed.get(index) {
                    #[cfg(debug_assertions)]
                    if let Some(difference) =
                        device.fixed_stamp_disagreement(circuit_voltages, matrix, sources)
                    {
                        panic!(
                            "the stamp kept for '{}' is stale: {difference}",
                            device.name
                        );
                    }
                    for &(row, column, value) in matrix {
                        matrix_add(row, column, value);
                    }
                    for &(row, value) in sources {
                        rhs_add(row, value);
                    }
                    continue;
                }
                device
                    .try_stamp_with_mode(circuit_voltages, &mut matrix_add, &mut rhs_add, mode)
                    .map_err(|error| stamp_failure(device, circuit_voltages, &error))?;
            }
            // The static probe evaluates copies.
            if mode != VerilogAEvaluationMode::StaticDaeProbe {
                self.devices.note_evaluation(circuit_voltages);
            }
            return Ok(());
        }
        self.newton_models
            .resize_with(self.devices.len(), TerminalCurrentModel::default);
        for (device, model) in self.devices.edit().iter_mut().zip(&mut self.newton_models) {
            let TerminalCurrentModel {
                entries, sources, ..
            } = model;
            // A failed stamp leaves its entries behind; they are not this one's.
            entries.clear();
            sources.clear();
            device
                .try_stamp_with_mode(
                    circuit_voltages,
                    |row, column, value| {
                        entries.push((row, column, value));
                        matrix_add(row, column, value);
                    },
                    |row, value| {
                        sources.push((row, value));
                        rhs_add(row, value);
                    },
                    mode,
                )
                .map_err(|error| stamp_failure(device, circuit_voltages, &error))?;
            let terminal_rows = (0..device.num_terminals())
                .filter_map(|terminal| device.node_for_terminal(terminal).checked_sub(1));
            model.reduce(terminal_rows, circuit_voltages);
        }
        Ok(())
    }

    /// Each instance's small-signal linearization at `operating_point`, for
    /// the analysis whose runtime code is `analysis`.
    ///
    /// Measured from a copy of each instance on the first ask and kept until
    /// an instance changes, so a frequency sweep measures once and every
    /// point after the first only scales and adds.
    pub(crate) fn small_signal_models(
        &self,
        analysis: u8,
        operating_point: &[Value],
    ) -> Result<std::sync::Arc<[rspice_veriloga::small_signal::SmallSignalModel]>, String> {
        self.devices
            .small_signal
            .get_or_measure(analysis, 0, 0.0, operating_point, || {
                if !self.devices.is_empty() {
                    record_small_signal();
                }
                self.devices
                    .iter()
                    .map(|device| {
                        let mut linearized = device.clone();
                        linearized.try_set_analysis_type(analysis).map_err(|error| {
                            format!(
                                "Verilog-A device '{}' small-signal analysis setup failed: {error}",
                                device.name
                            )
                        })?;
                        linearized
                            .try_small_signal_model(operating_point)
                            .map_err(|error| {
                                format!(
                                    "Verilog-A device '{}' small-signal stamping failed: {error}",
                                    device.name
                                )
                            })
                    })
                    .collect()
            })
    }

    /// Whether any instance drives an `ac_stim`.
    pub(crate) fn has_ac_stimulus(&self) -> bool {
        self.devices.iter().any(VerilogADevice::has_ac_stimulus)
    }

    /// Add each instance's `ac_stim` injections at `frequency_hz` to `rhs`.
    ///
    /// Measured once per operating point, like the noise processes, so every
    /// frequency after the first only scales and adds.
    pub(crate) fn add_ac_stimulus(
        &self,
        operating_point: &[Value],
        frequency_hz: f64,
        rhs: &mut [Complex64],
    ) -> Result<(), String> {
        let failed = |device: &VerilogADevice, error: &dyn std::fmt::Display| {
            format!(
                "Verilog-A device '{}' could not drive its ac_stim: {error}",
                device.name
            )
        };
        let stimuli = self
            .devices
            .stimulus
            .get_or_measure(1, 0, 0.0, operating_point, || {
                self.devices
                    .iter()
                    .map(|device| {
                        if !device.has_ac_stimulus() {
                            return Ok(None);
                        }
                        let mut measured = device.clone();
                        measured
                            .try_set_analysis_type(1)
                            .and_then(|()| measured.try_ac_stimulus(operating_point))
                            .map(Some)
                            .map_err(|error| failed(device, &error))
                    })
                    .collect()
            })?;
        for (device, stimulus) in self.devices.iter().zip(stimuli.iter()) {
            let Some(stimulus) = stimulus else {
                continue;
            };
            let injections = stimulus
                .injections_at(frequency_hz)
                .map_err(|error| failed(device, &error))?;
            for injection in injections {
                for (node, gain) in [
                    (injection.node_pos, injection.gain),
                    (injection.node_neg, -injection.gain),
                ] {
                    if node == 0 {
                        continue;
                    }
                    let entry = rhs.get_mut(node - 1).ok_or_else(|| {
                        failed(device, &"its injection lies outside the solved system")
                    })?;
                    *entry += gain;
                }
            }
        }
        Ok(())
    }

    /// Each instance's noise processes at `operating_point`, as `measure`
    /// measures them (`None` for an instance with none to report).
    ///
    /// Measured on the first ask and kept until an instance changes, so a
    /// noise sweep measures once and evaluates every frequency in closed
    /// form.
    pub(crate) fn noise_models<E>(
        &self,
        operating_point: &[Value],
        measure: impl FnMut(
            &VerilogADevice,
        )
            -> Result<Option<rspice_veriloga::small_signal::SmallSignalNoise>, E>,
    ) -> Result<std::sync::Arc<[Option<rspice_veriloga::small_signal::SmallSignalNoise>]>, E> {
        self.devices
            .noise
            .get_or_measure(3, 0, 0.0, operating_point, || {
                self.devices.iter().map(measure).collect()
            })
    }

    /// Judge the operating-point iterate `solution` solved from the latest
    /// limited Newton stamps by the terminal currents those stamps predict
    /// for it; [`Self::all_converged`] reports the verdict until the next
    /// stamp.
    pub(crate) fn settle_newton_currents(
        &mut self,
        solution: &[Value],
        criteria: crate::device::NonlinearConvergenceCriteria,
    ) {
        self.newton_currents_unsettled = self.newton_models_current
            && !self
                .newton_models
                .iter()
                .all(|model| model.settled(solution, criteria));
    }

    /// Whether every device's named limiters accepted their proposal during
    /// the latest limited Newton stamp, and the operating-point iterate
    /// solved from it settled every terminal current.
    #[inline]
    pub fn all_converged(&self) -> bool {
        !self.newton_currents_unsettled
            && self.devices.iter().all(VerilogADevice::limiter_converged)
    }
}

#[cfg(all(test, feature = "veriloga", not(feature = "veriloga-native")))]
mod checkpoint_tests {
    use super::{Compiler, VerilogADevice, VerilogADevices};

    /// The classification the Newton loops read has to survive the trip
    /// through `SimulationError::Circuit`, and it must carry the iterate: a
    /// bare "invalid numeric result" tells nobody which instance overshot.
    #[test]
    fn a_non_finite_contribution_reports_a_rejectable_trial_with_its_iterate() {
        let source = r#"
module domain_edge(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ 1.0e-3 * ln(V(p, n) + 0.1);
endmodule
"#;
        let model = Compiler::default()
            .compile(source)
            .expect("compile domain-edge fixture");
        let mut device = VerilogADevice::try_new("x1", model, &[1, 0]).unwrap();
        device.try_set_analysis_type(2).unwrap();
        device.try_set_time(0.0).unwrap();
        device.try_set_timestep(0.0).unwrap();
        let vm_error = device
            .try_stamp(&[-1.0], |_, _, _| {}, |_, _| {})
            .expect_err("ln() leaves its domain at V(p,n) = -1 V");
        let stamp_error = super::stamp_failure(&device, &[-1.0], &vm_error);
        // The classification is a variant now, and it survives the widening to
        // `SimulationError` without anything reading the sentence.
        assert!(matches!(
            stamp_error,
            crate::device::StampError::NonFiniteTrial(_)
        ));
        let error = crate::SimulationError::from(stamp_error);
        let detail = error
            .nonfinite_trial_detail()
            .expect("a non-finite contribution is a rejectable trial, not a fatal fault");
        assert!(detail.contains("x1"), "{detail}");
        assert!(detail.contains("p=-1.000000e0"), "{detail}");
        assert!(detail.contains("n=0.000000e0"), "{detail}");
        assert!(detail.contains("contribution"), "{detail}");
        assert_eq!(
            error.nonfinite_trial().map(|trial| trial.instance.as_str()),
            Some("x1")
        );
    }

    /// A structural fault is not a rejectable trial: retrying it forever would
    /// replace a precise refusal with a convergence failure.
    #[test]
    fn a_structural_stamp_failure_is_not_a_rejectable_trial() {
        let error = crate::SimulationError::from(crate::device::StampError::Structural(
            "Verilog-A device 'x1' stamping failed: invalid compiled model: no such branch".into(),
        ));
        assert!(matches!(error, crate::SimulationError::Circuit(_)));
        assert!(error.nonfinite_trial_detail().is_none());
    }

    /// A runtime refusal that does not depend on the iterate keeps the
    /// structural arm even though it comes out of the same evaluation call as
    /// a domain edge does.
    #[test]
    fn a_structural_runtime_refusal_is_not_a_rejectable_trial() {
        let source = r#"
module domain_edge_structural(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ 1.0e-3 * V(p, n);
endmodule
"#;
        let model = Compiler::default()
            .compile(source)
            .expect("compile structural-refusal fixture");
        let device = VerilogADevice::try_new("x1", model, &[1, 0]).unwrap();
        let error = super::stamp_failure(
            &device,
            &[-1.0],
            &rspice_veriloga::vm::VmError::InvalidRuntimeOperation(
                "runtime array index 1e30 rounds outside the signed 64-bit index range".into(),
            ),
        );
        assert!(
            matches!(error, crate::device::StampError::Structural(_)),
            "{error}"
        );
        assert!(error.to_string().contains("stamping failed"), "{error}");
        assert!(error.to_string().contains("array index"), "{error}");
    }

    #[test]
    fn multi_device_acceptance_validates_all_before_mutating_any_instance() {
        let source = r#"
`include "disciplines.vams"
module atomic_zi(p, n);
    inout p, n;
    electrical p, n;
    real sampled;
    analog begin
        sampled = zi_nd(V(p, n), '{1.0}, '{1.0}, 1.0e-6, 0.0);
        I(p, n) <+ sampled;
    end
endmodule
"#;
        let model = Compiler::default()
            .compile(source)
            .expect("compile atomic Zi fixture");
        let mut devices = VerilogADevices::new();
        devices.add(VerilogADevice::try_new("x1", model.clone(), &[1, 0]).unwrap());
        devices.add(VerilogADevice::try_new("x2", model, &[1, 0]).unwrap());
        for device in devices.iter_mut() {
            device.try_set_analysis_type(2).unwrap();
            device.try_set_time(0.0).unwrap();
            device.try_set_timestep(0.0).unwrap();
            device
                .try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {})
                .unwrap();
        }
        devices.validate_timestep_acceptance().unwrap();
        devices.apply_validated_timestep_acceptance();

        for device in devices.iter_mut() {
            device.try_set_time(0.5e-6).unwrap();
            device.try_set_timestep(0.5e-6).unwrap();
        }
        devices
            .get_mut(0)
            .unwrap()
            .try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {})
            .unwrap();
        assert!(
            devices.validate_timestep_acceptance().is_err(),
            "the second active Zi site was not evaluated at the candidate time"
        );

        let first = devices.get_mut(0).unwrap();
        first.try_set_time(0.25e-6).unwrap();
        first.try_set_timestep(0.25e-6).unwrap();
        first
            .try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {})
            .expect("failed validation must leave the first device accepted at t=0");
    }
}

#[cfg(all(test, feature = "veriloga", not(feature = "veriloga-native")))]
mod newton_current_tests {
    use super::{Compiler, VerilogADevice, VerilogADevices, VerilogAEvaluationMode};
    use crate::device::NonlinearConvergenceCriteria;

    const VT: f64 = 0.025;

    fn junction() -> VerilogADevices {
        let source = r#"
module junction(a, c);
    inout a, c;
    electrical a, c;
    analog I(a, c) <+ 1.0e-14 * (limexp(V(a, c) / 0.025) - 1.0);
endmodule
"#;
        let model = Compiler::default()
            .compile(source)
            .expect("compile junction fixture");
        let mut device = VerilogADevice::try_new("x1", model, &[1, 0]).unwrap();
        device.try_set_analysis_type(0).unwrap();
        let mut devices = VerilogADevices::new();
        devices.add(device);
        devices
    }

    /// One Newton step of a 1 mA source driving the junction from `at`, and
    /// whether the collection then calls the operating point converged.
    fn newton_step(devices: &mut VerilogADevices, at: f64) -> (f64, bool) {
        let (mut conductance, mut rhs) = (0.0, 1.0e-3);
        devices
            .try_stamp_all_with_mode(
                &[at],
                |row, column, value| {
                    assert_eq!((row, column), (0, 0));
                    conductance += value;
                },
                |row, value| {
                    assert_eq!(row, 0);
                    rhs += value;
                },
                VerilogAEvaluationMode::NewtonLimited,
            )
            .expect("stamp the junction");
        let next = rhs / conductance;
        devices.settle_newton_currents(&[next], NonlinearConvergenceCriteria::default());
        (next, devices.all_converged())
    }

    /// Far past its knee the junction carries some 1e28 A against the 1 mA
    /// that drives it. No limiter acts there, so only the terminal current
    /// the step predicts can say the iterate is not a solution.
    #[test]
    fn an_iterate_whose_terminal_current_does_not_settle_is_not_converged() {
        let mut devices = junction();
        let (_, converged) = newton_step(&mut devices, 1.0e6);
        assert!(!converged, "a 1e28 A imbalance passed as converged");

        let solution = VT * (1.0e-3_f64 / 1.0e-14 + 1.0).ln();
        let (next, converged) = newton_step(&mut devices, solution);
        assert!(
            (next - solution).abs() <= 1.0e-12,
            "Newton left the solution: {next} vs {solution}"
        );
        assert!(converged, "the solution itself did not settle");
    }
}

#[cfg(all(test, feature = "veriloga", not(feature = "veriloga-native")))]
mod analysis_point_tests {
    use super::{Compiler, VerilogADevice, VerilogADevices};
    use rspice_veriloga_runtime::AnalogAnalysisPhase;

    /// A frequency sweep sets the same analysis point before every frequency.
    /// Setting it again keeps what was measured, or every point would measure
    /// each instance anew; a point that differs measures again.
    #[test]
    fn setting_the_held_analysis_point_again_keeps_the_measured_linearizations() {
        let source = r#"
module cap(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddt(1.0e-12 * V(p, n));
endmodule
"#;
        let model = Compiler::default()
            .compile(source)
            .expect("compile capacitor fixture");
        let mut devices = VerilogADevices::new();
        devices.add(VerilogADevice::try_new("x1", model, &[1, 0]).unwrap());
        let bias = [0.5];
        let set = |devices: &mut VerilogADevices, final_step| {
            devices
                .set_analysis_point(1, AnalogAnalysisPhase::Point, 0.0, false, final_step)
                .unwrap();
            devices.small_signal_models(1, &bias).unwrap()
        };
        let first = set(&mut devices, false);
        let again = set(&mut devices, false);
        assert!(std::sync::Arc::ptr_eq(&first, &again));
        let last = set(&mut devices, true);
        assert!(!std::sync::Arc::ptr_eq(&first, &last));
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod repeated_evaluation_tests {
    use super::{Compiler, VerilogADevice, VerilogADevices};
    use rspice_veriloga::vm::{IntegrationCoefficients, VerilogAEvaluationMode};

    fn instance(name: &str, body: &str) -> VerilogADevice {
        compiled(
            name,
            &format!(
                "module m(p, n); inout p, n; electrical p, n; parameter real r = 1.0;
                analog I(p, n) <+ {body}; endmodule"
            ),
        )
    }

    fn compiled(name: &str, source: &str) -> VerilogADevice {
        let compiler = Compiler::default();
        let model = compiler.compile(source).expect("compile the fixture");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("canonical IR of the fixture");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir(name, model, &artifact, &[1, 0]).unwrap();
        device.try_set_analysis_type(2).unwrap();
        device.try_set_time(1.0e-9).unwrap();
        device.try_set_timestep(1.0e-9).unwrap();
        device
    }

    /// A time step evaluates its solution three times. The later two run only
    /// the instances they would change, until something edits an instance or
    /// the point is another.
    #[test]
    fn an_evaluation_stands_until_the_point_or_an_instance_changes() {
        let mut devices = VerilogADevices::new();
        devices.add(instance("x1", "ddt(1.0e-12 * V(p, n))"));
        devices.add(instance(
            "x2",
            "1.0e-14 * (exp($limit(V(p, n), \"pnjlim\", 0.025, 0.6) / 0.025) - 1.0)",
        ));
        let at = [0.5];
        devices.evaluate_at(&at).unwrap();
        assert!(devices.devices.evaluated.stands_at(&at));
        assert!(!devices.devices.evaluated.stands_at(&[0.4]));
        assert_eq!(devices.devices.evaluated.unrepeatable, [1]);
        devices.evaluate_at(&at).unwrap();
        devices.update_all_voltages(&at);
        assert!(devices.devices.evaluated.stands_at(&at));

        let copy = devices.clone();
        assert!(!copy.devices.evaluated.stands_at(&at));
        let _ = devices.iter_mut();
        assert!(!devices.devices.evaluated.stands_at(&at));
    }

    /// The instances with a `slew` follow the solve iterate by iterate, through
    /// the images a line search goes back to: a point it tries is compared
    /// with the iterate the image was taken at. The same solution is another
    /// evaluation at the next iterate, and a converged one stands after it.
    #[test]
    fn a_solve_and_its_line_searches_follow_the_window_of_a_slew() {
        // Written as a current so that the solution sets the input: 1 S from
        // the output to ground, 1 V/ns, a step of 1 ns.
        let mut devices = VerilogADevices::new();
        devices.add(instance("plain", "1.0e-3 * V(p, n)"));
        devices.add(instance("limited", "slew(V(p, n), 1.0e9, -1.0e9)"));
        assert_eq!(devices.rate_limited, [1]);
        let current = |devices: &mut VerilogADevices, voltage: f64| {
            devices.evaluate_at(&[voltage]).unwrap();
            let (mut conductance, mut source) = (0.0, 0.0);
            devices.devices.devices[1]
                .try_stamp(
                    &[voltage],
                    |row, column, value| {
                        if (row, column) == (0, 0) {
                            conductance += value;
                        }
                    },
                    |row, value| {
                        if row == 0 {
                            source += value;
                        }
                    },
                )
                .unwrap();
            conductance * voltage - source
        };
        for device in devices.iter_mut() {
            device.try_set_time(0.0).unwrap();
        }
        assert_eq!(current(&mut devices, 0.0), 0.0);
        devices.validate_timestep_acceptance().unwrap();
        devices.apply_validated_timestep_acceptance();
        for device in devices.iter_mut() {
            device.try_set_time(1.0e-9).unwrap();
        }
        let close = |found: f64, expected: f64| {
            // Three roundings of the time, the step and the rate.
            assert!((found - expected).abs() <= 4.0 * f64::EPSILON * expected.abs());
        };

        devices.begin_newton_solve();
        close(current(&mut devices, 8.0), 1.0);
        let image = devices.rollback_image();
        // Of a time step's attempt, which leaves the plain instance out.
        let mut attempt = VerilogADevices::new();
        attempt.refresh_attempt_image(&devices);
        assert_eq!(attempt.held.as_deref(), Some([1].as_slice()));
        devices.next_newton_iterate();
        close(current(&mut devices, -8.0), -8.0);
        assert!(devices.stands_on_a_rate_limit_line());
        for image in [&attempt, &image] {
            for (probe, answer) in [(-4.0, -4.0), (4.0, 1.0), (-2.0, -2.0)] {
                devices.roll_back(image.clone());
                close(current(&mut devices, probe), answer);
            }
        }
        devices.next_newton_iterate();
        assert!(!devices.devices.evaluated.stands_at(&[-2.0]));
        close(current(&mut devices, -2.0), -1.0);
        assert!(!devices.stands_on_a_rate_limit_line());
        devices.end_newton_solve();
        assert!(devices.devices.evaluated.stands_at(&[-2.0]));
        close(current(&mut devices, 8.0), 1.0);
        close(current(&mut devices, -8.0), -1.0);
    }

    /// A step that is tried again rolls back to copies of one image. What each
    /// replaced was kept, 400 MB a second with four PSP transistors.
    #[test]
    fn rolling_back_to_a_copy_keeps_nothing() {
        let mut devices = VerilogADevices::new();
        devices.add(instance("x1", "idt(1.0e-3 * V(p, n), 0.0)"));
        let image = devices.rollback_image();
        for _ in 0..5 {
            devices.evaluate_at(&[1.0]).unwrap();
            devices.roll_back(image.clone());
        }
        assert_eq!(devices.spare.images().len(), 0);
        devices.roll_back(image);
        assert_eq!(devices.spare.images().len(), 1);
    }

    /// The image after a rollback takes over the buffers of what the rollback
    /// replaced, and holds what the instances are, not what those were.
    #[test]
    fn an_image_in_displaced_buffers_holds_the_instances_as_they_are() {
        let limited = "1.0e-14 * (exp($limit(V(p, n), \"pnjlim\", 0.025, 0.6) / 0.025) - 1.0)";
        let build = || {
            let mut devices = VerilogADevices::new();
            devices.add(instance(
                "x1",
                &format!("{limited} + ddt(1.0e-12 * V(p, n))"),
            ));
            devices.add(instance("x2", "idt(1.0e-3 * V(p, n), 0.0)"));
            devices
        };
        let (mut devices, mut undisturbed) = (build(), build());
        for point in 1..6 {
            for trial in [2.0, -4.0, 0.7] {
                let image = devices.rollback_image();
                devices.evaluate_at(&[trial]).unwrap();
                devices.roll_back(image);
            }
            assert_eq!(devices.spare.images().len(), 1);
            let mut stamps = Vec::new();
            for devices in [&mut devices, &mut undisturbed] {
                let time = f64::from(point) * 1.0e-9;
                for device in devices.iter_mut() {
                    device.try_set_time(time).unwrap();
                    device.set_multiplicity(f64::from(point));
                }
                let (mut stamp, mut sources) = (Vec::new(), Vec::new());
                for device in devices.iter_mut() {
                    for _ in 0..2 {
                        device
                            .try_stamp(
                                &[0.1 * f64::from(point)],
                                |row, column, value| stamp.push((row, column, value.to_bits())),
                                |row, value| sources.push((row, value.to_bits())),
                            )
                            .unwrap();
                    }
                }
                devices.validate_timestep_acceptance().unwrap();
                devices.apply_validated_timestep_acceptance();
                stamps.push((stamp, sources));
            }
            assert_eq!(stamps[0], stamps[1], "point {point}");
        }
    }

    /// The image a time step is tried on leaves out the modules the attempt
    /// leaves nothing on, from the second step on. Steps given up on, of
    /// another length and at other points, change nothing the next one finds.
    #[test]
    fn a_time_step_given_up_on_leaves_no_trace_on_a_module_its_image_leaves_out() {
        let build = || {
            let mut devices = VerilogADevices::new();
            for (name, body) in [
                (
                    "x1",
                    "1.0e-3 * V(p, n) * V(p, n) + ddt(1.0e-12 * V(p, n) * (1.0 + V(p, n)))",
                ),
                (
                    "x2",
                    "1.0e-14 * (exp($limit(V(p, n), \"pnjlim\", 0.025, 0.6) / 0.025) - 1.0)",
                ),
                ("x3", "idt(1.0e-3 * V(p, n), 0.0)"),
                ("x4", "transition(V(p, n) > 0.25, 0.0, 1.0e-9)"),
                ("x5", "1.0e-3 * V(p, n)"),
                ("x6", "1.0e-3 * slew(V(p, n), 1.0e8, -1.0e8)"),
            ] {
                devices.add(instance(name, body));
            }
            // The operating point the first step starts from.
            for device in devices.iter_mut() {
                device.try_set_analysis_type(0).unwrap();
                device.try_set_time(0.0).unwrap();
                device.set_integration_coefficients(IntegrationCoefficients::inactive());
            }
            devices.evaluate_at(&[0.05]).unwrap();
            devices
        };
        let attempt = |devices: &mut VerilogADevices, time: f64, dt: f64, point: f64| {
            for device in devices.iter_mut() {
                device.try_set_analysis_type(2).unwrap();
                device.try_set_time(time).unwrap();
                device.try_set_timestep(dt).unwrap();
            }
            let (mut matrix, mut sources) = (Vec::new(), Vec::new());
            for _ in 0..2 {
                devices
                    .try_stamp_all_with_mode(
                        &[point],
                        |row, column, value| matrix.push((row, column, value.to_bits())),
                        |row, value| sources.push((row, value.to_bits())),
                        VerilogAEvaluationMode::NewtonLimited,
                    )
                    .unwrap();
            }
            (matrix, sources)
        };
        let (mut devices, mut undisturbed) = (build(), build());
        let mut image = devices.clone();
        for step in 1..6 {
            let time = f64::from(step) * 1.0e-9;
            image.refresh_attempt_image(&devices);
            assert_eq!(
                image.held.as_deref(),
                (step > 1).then_some([1, 3, 5].as_slice()),
                "step {step}"
            );
            for (dt, point) in [(1.0e-9, 2.0), (0.5e-9, -4.0), (0.25e-9, 0.7)] {
                attempt(&mut devices, time - 1.0e-9 + dt, dt, point);
                devices.roll_back(image.clone());
            }
            let point = 0.1 * f64::from(step);
            assert_eq!(
                attempt(&mut devices, time, 1.0e-9, point),
                attempt(&mut undisturbed, time, 1.0e-9, point),
                "step {step}"
            );
            for devices in [&mut devices, &mut undisturbed] {
                devices.validate_timestep_acceptance().unwrap();
                devices.apply_validated_timestep_acceptance();
            }
        }
    }

    /// Each walk of a time step visits the instances it has something to do
    /// for, in their order, also after another instance joined them.
    #[test]
    fn a_walk_of_a_step_visits_the_instances_it_asks_something_of() {
        let mut devices = VerilogADevices::new();
        for (name, body) in [
            ("x1", "1.0e-3 * V(p, n)"),
            ("x2", "ddt(1.0e-12 * V(p, n))"),
            ("x3", "transition(V(p, n) > 0.25, 0.0, 1.0e-9)"),
            (
                "x4",
                "1.0e-3 * slew(V(p, n), 1.0e8, -1.0e8) + ddt(1.0e-12 * V(p, n))",
            ),
            ("x5", "idt(1.0e-3 * V(p, n), 0.0)"),
            ("x6", "ddt(2.0e-12 * V(p, n))"),
        ] {
            devices.add(instance(name, body));
            // The lists stand until the next instance.
            assert!(devices.devices.walks().keeping.len() <= devices.len());
        }
        let names = |walk: Vec<&VerilogADevice>| {
            walk.iter()
                .map(|device| device.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(devices.iter_waiting().collect()), ["x3", "x4"]);
        assert_eq!(names(devices.iter_charged().collect()), ["x2", "x4", "x6"]);
        assert_eq!(devices.devices.walks().keeping, [1, 2, 3, 4, 5]);
        for walk in [
            devices
                .iter_waiting_mut()
                .map(|device| device.name.to_string())
                .collect::<Vec<_>>(),
            devices
                .iter_charged_mut()
                .map(|device| device.name.to_string())
                .collect::<Vec<_>>(),
        ] {
            assert!(
                walk == ["x3", "x4"] || walk == ["x2", "x4", "x6"],
                "{walk:?}"
            );
        }
    }

    fn step(devices: &mut VerilogADevices, point: f64) -> Stamp {
        let mut stamp = (Vec::new(), Vec::new());
        devices
            .try_stamp_all_with_mode(
                &[point],
                |row, column, value| stamp.0.push((row, column, value.to_bits())),
                |row, value| stamp.1.push((row, value)),
                VerilogAEvaluationMode::NewtonLimited,
            )
            .unwrap();
        stamp
    }

    type Stamp = (Vec<(usize, usize, u64)>, Vec<(usize, f64)>);

    /// The instances stamped from one evaluation, and no others: a module
    /// that integrates, reads the time, keeps an unknown in a variable, waits,
    /// filters or limits is evaluated wherever it is stamped.
    #[test]
    fn only_a_module_no_unknown_and_no_step_changes_keeps_its_stamp() {
        for (body, kept) in [
            ("V(p, n) / 1.0e3", true),
            ("1.0e-3 * V(p, n) - 2.0e-3 * (V(p, n) - 1.0)", true),
            (
                "$simparam(\"gmin\", 0.0) * V(p, n) + 1.0e-6 * $temperature",
                true,
            ),
            ("analysis(\"tran\") ? 1.0e-3 * V(p, n) : 0.0", true),
            ("$param_given(r) ? 2.0e-3 : V(p, n) / exp(r)", true),
            ("(V(p, n) > 0.0 ? 1.0e-3 : 2.0e-3) * 0.5", false),
            ("2.0e-3", true),
            ("1.0e-3 * V(p, n) + ddt(1.0e-12 * V(p, n))", false),
            ("idt(1.0e-3 * V(p, n), 0.0)", false),
            ("1.0e-3 * V(p, n) + $abstime", false),
            ("1.0e-3 * V(p, n) * V(p, n)", false),
            ("V(p, n) > 0.0 ? 1.0e-3 * V(p, n) : 0.0", false),
            ("1.0e-3 * exp(V(p, n))", false),
            ("1.0e-3 * abs(V(p, n))", false),
            ("1.0e-3 * slew(V(p, n), 1.0e8, -1.0e8)", false),
            ("1.0e-3 * transition(V(p, n) > 0.25, 0.0, 1.0e-9)", false),
            ("1.0e-3 * absdelay(V(p, n), 1.0e-9)", false),
            ("1.0e-3 * laplace_nd(V(p, n), {1.0}, {1.0, 1.0e-9})", false),
            ("1.0e-3 * $limit(V(p, n), \"pnjlim\", 0.025, 0.6)", false),
        ] {
            let mut devices = VerilogADevices::new();
            devices.add(instance("x1", body));
            assert_eq!(devices.devices.devices[0].stamp_is_fixed(), kept, "{body}");
            if kept {
                step(&mut devices, 0.3);
                assert!(devices.devices.fixed.get(0).is_some(), "{body}");
            }
        }
    }

    #[test]
    fn a_mixed_jacobian_follows_parameter_changes_and_rollback() {
        let mut devices = VerilogADevices::new();
        devices.add(compiled(
            "x1",
            "module mixed(p,n); inout p,n; electrical p,n;
             parameter real k=2;
             analog begin
               I(p) <+ k*V(p);
               I(p,n) <+ V(p,n)*$limit(V(p,n),0.25);
             end endmodule",
        ));
        let conductance = |devices: &mut VerilogADevices, bias| {
            let stamp = step(devices, bias);
            assert!(devices.devices.fixed.get(0).is_none());
            stamp
                .0
                .iter()
                .map(|entry| f64::from_bits(entry.2))
                .sum::<f64>()
        };
        assert_eq!(conductance(&mut devices, 0.125), 2.25);
        let original = devices.clone();
        devices
            .iter_mut()
            .next()
            .unwrap()
            .try_set_parameter("k", 4.)
            .unwrap();
        assert_eq!(conductance(&mut devices, 0.25), 4.5);
        assert_eq!(conductance(&mut devices, 0.375), 4.75);
        devices.roll_back(original);
        assert_eq!(conductance(&mut devices, 0.25), 2.5);
    }

    /// Everything the stamp of a linear module is made from, changed one at a
    /// time: the next stamp is what an instance evaluated there finds, to the
    /// rounding of its source, and a copy put back brings the old one back.
    #[test]
    fn a_kept_stamp_follows_everything_it_is_made_from() {
        let source = "module m(p, n); inout p, n; electrical p, n;
            parameter real r = 1000.0; parameter real i0 = 0.0;
            analog begin
                I(p, n) <+ V(p, n) / r * (1.0 + 1.0e-3 * $temperature) * $mfactor;
                I(p, n) <+ i0 + $vt + $simparam(\"gmin\", 0.0) * V(p, n);
                I(p, n) <+ $param_given(i0) ? 1.0e-3 : 2.0e-3;
                I(p, n) <+ analysis(\"tran\") ? 3.0e-3 : 4.0e-3;
                if (analysis(\"static\")) I(p, n) <+ 5.0e-3;
            end
            endmodule";
        let mut devices = VerilogADevices::new();
        devices.add(compiled("x1", source));
        let mut gmin = rspice_veriloga_runtime::GeneratedSimulationParameters::new();
        gmin.set_gmin(1.0e-3);
        type Change = Box<dyn Fn(&mut VerilogADevice)>;
        let changes: [(&str, Change); 9] = [
            ("nothing", Box::new(|_| {})),
            (
                "a parameter",
                Box::new(|device| assert!(device.set_parameter("r", 500.0))),
            ),
            (
                "a parameter given",
                Box::new(|device| assert!(device.set_parameter("i0", 4.0e-3))),
            ),
            (
                "the temperature",
                Box::new(|device| device.set_temperature(400.0)),
            ),
            (
                "the thermal voltage",
                Box::new(|device| device.try_set_thermal_voltage_per_kelvin(1.0e-4).unwrap()),
            ),
            (
                "gmin",
                Box::new(move |device| device.set_simulation_parameters(gmin)),
            ),
            (
                "the multiplicity",
                Box::new(|device| device.set_multiplicity(3.0)),
            ),
            (
                "the last step",
                Box::new(|device| device.try_set_analysis_step(false, true).unwrap()),
            ),
            (
                "the time and the step",
                Box::new(|device| {
                    device.try_set_time(7.0e-9).unwrap();
                    device.try_set_timestep(0.3e-9).unwrap();
                }),
            ),
        ];
        for (name, change) in &changes {
            let before = devices.clone();
            let first = step(&mut devices, 0.3);
            devices.iter_mut().for_each(change);
            let found = step(&mut devices, 0.7);
            assert!(devices.devices.fixed.get(0).is_some(), "{name}");
            let mut evaluated = (Vec::new(), Vec::new());
            devices.devices.devices[0]
                .clone()
                .try_stamp(
                    &[0.7],
                    |row, column, value| evaluated.0.push((row, column, value.to_bits())),
                    |row, value| evaluated.1.push((row, value)),
                )
                .unwrap();
            assert_eq!(found.0, evaluated.0, "{name}");
            assert_eq!(found.1.len(), evaluated.1.len(), "{name}");
            for ((row, kept), (evaluated_row, value)) in found.1.iter().zip(&evaluated.1) {
                assert_eq!(row, evaluated_row, "{name}");
                // The evaluated source is what is left of the current less the
                // conductances' share of it: a handful of sums, each rounded
                // to half a unit of the last place of these terms.
                let terms = (evaluated.0.iter())
                    .filter(|entry| entry.0 == *row)
                    .map(|entry| (f64::from_bits(entry.2) * 0.7).abs())
                    .sum::<f64>()
                    + kept.abs();
                assert!(
                    (kept - value).abs() <= 8.0 * f64::EPSILON * terms,
                    "{name}: {kept} for {value}"
                );
            }
            assert_eq!(
                found == first,
                ["nothing", "the last step", "the time and the step"].contains(name),
                "{name}"
            );
            devices.roll_back(before);
            assert_eq!(step(&mut devices, 0.7), first, "{name} taken back");
        }
    }
}
