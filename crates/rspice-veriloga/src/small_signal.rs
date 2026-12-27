//! Small-signal linearization from the compiled model.
//!
//! AC, noise and every analysis built on them need the module's admittance
//! `Y(jω)` at an operating point. Its static part is the Jacobian the
//! large-signal stamp already computes; what the frequency adds is carried by
//! the analog operators with memory, each of which acts on the tangent of its
//! input as a transfer: `ddt` multiplies it by `jω`, `idt` divides it by `jω`,
//! a `laplace_*` filter applies `H(jω)`, a `zi_*` filter `H(e^{jωT})`, and
//! `absdelay` `e^{-jωτ}`.
//!
//! Forward-mode derivative programs are linear in those actions' outputs. So
//! the compiled entries the large-signal stamp runs (the assignment pass and
//! the Jacobian entries, on whichever backend built the instance) are run with
//! a [`SmallSignalTape`] installed: every operator action becomes a *cut* that
//! records the tangent it was given and returns a seed instead of its own
//! transfer. A run with every seed zero gives the static Jacobian `G` and each
//! cut's input; runs with chosen seeds give how the entries, and the inputs
//! of later cuts, depend on each cut's output. Frequency then enters only
//! through the closed forms above ([`SmallSignalModel::stamp`]). Nothing is
//! interpreted, cloned or allocated per frequency point.
//!
//! A cut is per evaluated call, not per operator site: compiled code does not
//! tell an action which column it differentiates, and it does not need to.
//! The calls of one evaluation happen in an order in which a call's input can
//! depend only on earlier calls' outputs, which is what makes the per-call
//! system triangular.

use crate::device::EvaluatedNoiseProcess;
use crate::device::{PzMethod, PzOperator};
use crate::laplace::StateSpaceFilter;
use crate::vm::VmError;
use crate::zfilter::ZiFilter;
use num_complex::Complex64;
use rspice_veriloga_runtime::arithmetic::IdtModOrigin;
use std::collections::{BTreeMap, BTreeSet};

mod history;
pub use history::{NoiseHistory, TransientNoiseTransfer};

/// A row or column of a [`SmallSignalDescriptor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DescriptorIndex {
    /// A circuit unknown, as its 0-based matrix row. In a
    /// [`NoiseProcessRealization`] it is instead the injection's position in
    /// [`NoiseProcessRealization::injections`].
    Circuit(usize),
    /// An explicit operator state, indexing [`SmallSignalDescriptor::states`].
    State(usize),
    /// The unit noise input of a [`NoiseProcessRealization`].
    NoiseInput,
}

/// One coefficient `g + s·c` of a descriptor pencil.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DescriptorEntry {
    /// The equation the coefficient belongs to.
    pub row: DescriptorIndex,
    /// The unknown it multiplies.
    pub col: DescriptorIndex,
    /// Conductance-like coefficient (the `G` matrix).
    pub g: f64,
    /// Capacitance-like coefficient of `s` (the `C` matrix).
    pub c: f64,
}

/// The analog operator an explicit state realizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorStateKind {
    /// One state of the state-space realization of a Laplace filter.
    Laplace {
        /// The instance's Laplace filter, in compiled filter order.
        filter: usize,
    },
    /// The integral of one `idt` site or a stationary interior `idtmod` branch.
    Idt {
        /// The site's integration slot.
        slot: usize,
    },
    /// An algebraic copy `u = X` that lets `ddt` act on an input already
    /// carrying `s`.
    Auxiliary,
}

/// An exact `G + sC` realization of a Verilog-A instance's small-signal
/// response at one operating point.
///
/// The unknowns are the circuit unknowns followed by [`Self::states`]. Every
/// state has its own equation row. Reducing the states out,
///
/// ```text
/// Y(s) = (G + sC)_cc − (G + sC)_cs · ((G + sC)_ss)⁻¹ · (G + sC)_sc,
/// ```
///
/// gives the admittance the complex small-signal stamp produces at `s = jω`.
/// Entries are summed: a (row, column) pair appears at most once, sorted, and
/// no entry is exactly zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SmallSignalDescriptor {
    /// The operator each explicit state realizes; `State(i)` is entry `i`.
    pub states: Vec<DescriptorStateKind>,
    /// The nonzero coefficients, sorted by row and then column.
    pub entries: Vec<DescriptorEntry>,
}

/// The shaping of one Verilog-A noise process, as a descriptor driven by a
/// unit noise input.
///
/// Row `Circuit(i)` is the gain of injection `i`; the column `NoiseInput` is
/// the process's unit source. Reducing the states out gives, at `s = jω`, the
/// injection gains the per-frequency noise evaluation reports, including the
/// multiplicity scaling and the RHS sign. A process with no shaping operator
/// has no states.
#[derive(Clone, Debug, PartialEq)]
pub struct NoiseProcessRealization<D = SmallSignalDescriptor> {
    /// The compiled process this realizes.
    pub process_id: usize,
    /// The shaping states and gains, with rows `Circuit(i)` for injection
    /// `i` and the single input column `NoiseInput`.
    pub descriptor: D,
    /// `(node_pos, node_neg)` of each injection, as circuit node numbers with
    /// 0 for ground, in the order the per-frequency noise evaluation reports
    /// them.
    pub injections: Vec<(usize, usize)>,
}

/// The spelling of each non-rational operator in a refusal and in
/// [`crate::device::VerilogADevice::small_signal_descriptor_blockers`].
pub(crate) const ABSDELAY: &str = "absdelay";
pub(crate) const ZI: &str = "zi_*";
pub(crate) const IDTMOD: &str = "idtmod";

/// The frequency-dependent action of one cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Cut {
    /// `ddt`, by its state slot: `jω`.
    Derivative(usize),
    /// `idt` and the input of `idtmod`, by state slot, and the integral's
    /// companion factor, which names none: `1/(jω)`.
    Integral(Option<usize>),
    /// A `laplace_*` filter, by its slot in the instance's filter table.
    Laplace(usize),
    /// A `zi_*` filter, by its slot in the instance's filter table.
    Zi(usize),
    /// `absdelay` of a buffer, with the effective delay its operating point
    /// gives, in seconds.
    Delay { buffer: usize, delay: f64 },
}

impl Cut {
    /// Whether two cuts apply the same transfer at every frequency, so one
    /// seeded run can measure both together.
    fn same_transfer(self, other: Self) -> bool {
        match (self, other) {
            (Self::Derivative(_), Self::Derivative(_)) | (Self::Integral(_), Self::Integral(_)) => {
                true
            }
            (Self::Laplace(a), Self::Laplace(b)) | (Self::Zi(a), Self::Zi(b)) => a == b,
            (
                Self::Delay {
                    buffer: a,
                    delay: da,
                },
                Self::Delay {
                    buffer: b,
                    delay: db,
                },
            ) => a == b && da.to_bits() == db.to_bits(),
            _ => false,
        }
    }
}

/// What the cuts of one run return.
#[derive(Clone, Debug)]
pub(crate) enum Seed {
    /// Every cut returns zero: the static linearization.
    Zero,
    /// Every cut with the transfer of `class` returns `scale` times its input;
    /// every other cut returns zero.
    Class { class: Cut, scale: f64 },
    /// Scaled inputs of the ddt cuts in the zero-seed run, zero elsewhere.
    Reactive(Box<[f64]>),
    /// The cut evaluated `index`-th returns `value`; every other returns zero.
    Call { index: usize, value: f64 },
}

/// The record of one run of the compiled model with its operator actions cut.
///
/// Installed on the instance's context for the run. The bytecode executor,
/// the native helpers and the WebAssembly helpers (which execute on the same
/// context) all consult it before applying an operator's own action.
#[derive(Clone, Debug)]
pub struct SmallSignalTape {
    seed: Seed,
    /// Each cut the run evaluated, in order, with the tangent it was given.
    pub(crate) cuts: Vec<(Cut, f64)>,
    /// The first failure a cut met. A helper cannot return an error, so it
    /// records one here and returns zero; the run reports it.
    pub(crate) error: Option<VmError>,
    /// The branch origin each `idtmod` evaluated this run, by state slot: a
    /// small-signal evaluation freezes the integral at its initial condition
    /// and keeps no candidate, and its modulus tangent needs the wrap count.
    origins: Vec<(usize, IdtModOrigin, f64)>,
    /// A circular integral is locally linear only on a stationary, open
    /// branch. Keep the witness on this run, separate from the accepted
    /// history and from AC/noise, which have their own evaluation policy.
    circular_blocker: Option<&'static str>,
    /// Call index, transition width and direct-assignment constraint of
    /// each sampled cut. These do not affect the AC transfer itself.
    pub(crate) zi_timing: Vec<(usize, f64, bool)>,
    /// Each circular call needs its own physical slot and branch for
    /// transient noise, even when AC combines identical integrator gains.
    circular: Vec<(usize, CircularCut)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CircularCut {
    slot: usize,
    phase: f64,
    modulus: f64,
    offset: f64,
    stationary: bool,
}

impl SmallSignalTape {
    pub(crate) fn new(seed: Seed, capacity: usize) -> Self {
        Self {
            seed,
            cuts: Vec::with_capacity(capacity),
            error: None,
            origins: Vec::new(),
            circular_blocker: None,
            zi_timing: Vec::new(),
            circular: Vec::new(),
        }
    }

    /// Keep the branch origin the `idtmod` in `slot` evaluated.
    pub(crate) fn record_origin(
        &mut self,
        slot: usize,
        origin: &IdtModOrigin,
        input: f64,
        phase: f64,
        modulus: f64,
        offset: f64,
    ) {
        // Repeated evaluations of one site must all admit the same
        // linearization. A rounded endpoint is insufficient evidence.
        let local = phase - offset;
        if !(local > 0.0 && local < modulus) {
            self.circular_blocker
                .get_or_insert("idtmod at a wrap discontinuity");
        } else if input != 0.0 {
            self.circular_blocker
                .get_or_insert("idtmod with a nonzero integrand at the operating point");
        }
        match self.origins.iter_mut().find(|(kept, ..)| *kept == slot) {
            Some((_, kept, integrand)) => {
                kept.clone_from(origin);
                *integrand = input;
            }
            None => self.origins.push((slot, origin.clone(), input)),
        }
    }

    pub(crate) fn check_circular_linearization(&self) -> Result<(), VmError> {
        if let Some(reason) = self.circular_blocker {
            return Err(VmError::NonRationalOperator(reason));
        }
        if self.origins.is_empty() {
            return Err(VmError::NonRationalOperator(
                "idtmod without an observed operating-point branch",
            ));
        }
        Ok(())
    }

    /// The branch origin the `idtmod` in `slot` evaluated this run.
    pub(crate) fn origin(&self, slot: usize) -> Option<&IdtModOrigin> {
        self.origins
            .iter()
            .find(|(kept, ..)| *kept == slot)
            .map(|(_, origin, _)| origin)
    }

    pub(crate) fn zi_cut(
        &mut self,
        filter: usize,
        derivative: f64,
        transition: f64,
        direct_assignment: bool,
    ) -> f64 {
        self.zi_timing
            .push((self.cuts.len(), transition, direct_assignment));
        self.cut(Cut::Zi(filter), derivative)
    }

    pub(crate) fn integral_cut(
        &mut self,
        slot: usize,
        derivative: f64,
        wrapped: bool,
        phase: f64,
        modulus: f64,
        offset: f64,
    ) -> f64 {
        if wrapped {
            let stationary = self
                .origins
                .iter()
                .find(|(kept, ..)| *kept == slot)
                .is_some_and(|(_, _, integrand)| *integrand == 0.0);
            self.circular.push((
                self.cuts.len(),
                CircularCut {
                    slot,
                    phase,
                    modulus,
                    offset,
                    stationary,
                },
            ));
        }
        self.cut(Cut::Integral(Some(slot)), derivative)
    }

    /// Record a cut and return its seeded output.
    #[inline]
    pub(crate) fn cut(&mut self, cut: Cut, input: f64) -> f64 {
        let index = self.cuts.len();
        self.cuts.push((cut, input));
        match self.seed {
            Seed::Zero => 0.0,
            Seed::Reactive(ref inputs) => inputs.get(index).copied().unwrap_or_default(),
            Seed::Class { class, scale } if class.same_transfer(cut) => scale * input,
            Seed::Call {
                index: seeded,
                value,
            } if seeded == index => value,
            Seed::Class { .. } | Seed::Call { .. } => 0.0,
        }
    }

    /// Record the first failure of the run and return the zero a helper
    /// gives back in its place.
    pub(crate) fn fail(&mut self, error: VmError) -> f64 {
        if self.error.is_none() {
            self.error = Some(error);
        }
        0.0
    }
}

/// The transfer of one class of cuts, frozen at the operating point.
#[derive(Clone, Debug)]
pub(crate) enum Transfer {
    Derivative,
    Integral,
    Laplace(usize, Box<StateSpaceFilter>),
    Zi(usize, Box<ZiFilter>),
    Delay(f64),
}

impl Transfer {
    /// The transfer of `cut`, with any filter it names copied as the
    /// operating-point evaluation left it.
    pub(crate) fn freeze(
        cut: Cut,
        laplace: &[StateSpaceFilter],
        zi: &[ZiFilter],
    ) -> Result<Self, VmError> {
        Ok(match cut {
            Cut::Derivative(_) => Self::Derivative,
            Cut::Integral(_) => Self::Integral,
            Cut::Laplace(id) => Self::Laplace(
                id,
                Box::new(
                    laplace
                        .get(id)
                        .cloned()
                        .ok_or(VmError::InvalidInstruction("missing laplace filter"))?,
                ),
            ),
            Cut::Zi(id) => {
                let filter = zi
                    .get(id)
                    .ok_or(VmError::InvalidInstruction("missing zi filter"))?;
                if !filter.definition_is_frozen() {
                    return Err(VmError::InvalidRuntimeConfiguration(format!(
                        "Zi filter {id} was not frozen by the operating-point evaluation"
                    )));
                }
                Self::Zi(id, Box::new(filter.clone()))
            }
            Cut::Delay { delay, .. } => Self::Delay(delay),
        })
    }

    /// The transfer at `frequency_hz`, or the reason it has none there.
    fn response(&self, frequency_hz: f64) -> Result<Complex64, VmError> {
        let omega = std::f64::consts::TAU * frequency_hz;
        match self {
            Self::Derivative => Ok(Complex64::new(0.0, omega)),
            Self::Integral => {
                if omega == 0.0 {
                    return Err(VmError::InvalidNumericResult(
                        "idt/idtmod small-signal transfer is singular at zero frequency".into(),
                    ));
                }
                Ok(Complex64::new(0.0, -omega.recip()))
            }
            Self::Laplace(id, filter) => filter
                .frequency_response_rectangular(frequency_hz)
                .map(|(re, im)| Complex64::new(re, im))
                .map_err(|error| {
                    VmError::classified(
                        error.is_iterate_dependent(),
                        format!("Laplace filter {id}: {error}"),
                    )
                }),
            Self::Zi(id, filter) => filter
                .frequency_response_rectangular(frequency_hz)
                .map(|(re, im)| Complex64::new(re, im))
                .map_err(|error| VmError::InvalidNumericResult(format!("zi filter {id}: {error}"))),
            Self::Delay(delay) => {
                rspice_veriloga_runtime::polynomial::delay_response(frequency_hz, *delay)
                    .map(|(re, im)| Complex64::new(re, im))
                    .map_err(|error| {
                        VmError::InvalidNumericResult(format!(
                            "absdelay phase at {frequency_hz} Hz and delay {delay}: {error:?}"
                        ))
                    })
            }
        }
    }
}

/// How the dynamic part of a linearization composes.
#[derive(Clone, Debug)]
enum Dynamics {
    /// No operator acts at all: `Y = G`.
    Static,
    /// No cut's input depends on another cut's output, so
    /// `Y = G + Σ_k T_k(ω) K_k`, one sparse `K_k` per transfer class.
    Flat { classes: Vec<FlatClass> },
    /// Cuts feed cuts. With `y_c = T_c(ω) (A_c + Σ_{c' < c} B_{cc'} y_{c'})`,
    /// `Y = G + C y`: a forward substitution in evaluation order.
    Nested {
        transfers: Vec<Transfer>,
        /// The class of each call, indexing `transfers`.
        calls: Vec<usize>,
        /// Each call's input with every cut output held at zero.
        inputs: Vec<f64>,
        /// Each call's dependence on earlier calls' outputs.
        feeds: Vec<Vec<(usize, f64)>>,
        /// Each entry's dependence on calls' outputs: (entry, call, value).
        entries: Vec<(usize, usize, f64)>,
    },
}

/// One transfer class of a [`Dynamics::Flat`] linearization.
#[derive(Clone, Debug)]
struct FlatClass {
    transfer: Transfer,
    /// Whether a nonzero signal reaches any cut of the class. The transfer is
    /// evaluated, and can refuse, exactly when one does, as the operator
    /// itself would be, even where its output is then multiplied by zero.
    reached: bool,
    /// `K_k`: (entry, value).
    terms: Vec<(usize, f64)>,
}

/// Per-thread room for one frequency point: each class's transfer, a nested
/// linearization's forward substitution and the entries being summed, so a
/// sweep allocates only on its first point.
#[derive(Default)]
struct Scratch {
    responses: Vec<Option<Complex64>>,
    outputs: Vec<Complex64>,
    values: Vec<Complex64>,
}

std::thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
}

impl Scratch {
    fn with<T>(evaluate: impl FnOnce(&mut Self) -> T) -> T {
        SCRATCH.with(|slot| {
            // A stamp callback may itself evaluate a model. Only the nested
            // evaluation needs private storage for its responses and entries.
            match slot.try_borrow_mut() {
                Ok(mut scratch) => evaluate(&mut scratch),
                Err(_) => evaluate(&mut Self::default()),
            }
        })
    }
}

/// One instance's small-signal admittance at one operating point.
///
/// Built once per operating point by
/// [`crate::device::VerilogADevice::try_small_signal_model`]; then
/// [`Self::stamp`] adds `Y(jω)` at any frequency with closed forms only.
#[derive(Clone, Debug)]
pub struct SmallSignalModel {
    /// The matrix position of each entry, 0-based.
    positions: Vec<(usize, usize)>,
    /// The static value of each entry.
    statics: Vec<f64>,
    dynamics: Dynamics,
}

impl SmallSignalModel {
    pub(crate) fn assemble(
        positions: Vec<(usize, usize)>,
        statics: Vec<f64>,
        dynamics: SmallSignalDynamics,
    ) -> Result<Self, VmError> {
        // A static model publishes these entries directly at every frequency.
        // Check once, before either a caller or the sweep cache can observe it.
        if matches!(dynamics.0, Dynamics::Static)
            && let Some(entry) = statics.iter().position(|value| !value.is_finite())
        {
            return Err(VmError::InvalidNumericResult(format!(
                "static small-signal entry {entry} is non-finite"
            )));
        }
        Ok(Self {
            positions,
            statics,
            dynamics: dynamics.0,
        })
    }

    pub(crate) fn empty() -> Self {
        Self {
            positions: Vec::new(),
            statics: Vec::new(),
            dynamics: Dynamics::Static,
        }
    }

    /// Whether any operator with memory reaches the admittance.
    pub fn is_frequency_dependent(&self) -> bool {
        !matches!(self.dynamics, Dynamics::Static)
    }

    /// Add `Y(j·2π·frequency_hz)` through `add(row, col, re, im)`, one call
    /// per entry in the order the large-signal stamp adds them.
    ///
    /// Every entry is validated before the first is added, so a refusal
    /// leaves the caller's matrix untouched.
    pub fn stamp<M>(&self, frequency_hz: f64, mut add: M) -> Result<(), VmError>
    where
        M: FnMut(usize, usize, f64, f64),
    {
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "small-signal frequency must be finite and nonnegative, got {frequency_hz}"
            )));
        }
        if let Dynamics::Static = self.dynamics {
            for (&(row, col), &value) in self.positions.iter().zip(&self.statics) {
                add(row, col, value, 0.0);
            }
            return Ok(());
        }
        self.with_values(frequency_hz, |values| {
            if let Some(entry) = values
                .iter()
                .position(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(VmError::InvalidNumericResult(format!(
                    "small-signal admittance entry {entry} is non-finite at {frequency_hz} Hz"
                )));
            }
            for (&(row, col), value) in self.positions.iter().zip(values) {
                add(row, col, value.re, value.im);
            }
            Ok(())
        })?
    }

    /// Hand every entry's value at `frequency_hz` to `with`, unvalidated.
    fn with_values<R>(
        &self,
        frequency_hz: f64,
        with: impl FnOnce(&[Complex64]) -> R,
    ) -> Result<R, VmError> {
        Scratch::with(|scratch| {
            let Scratch {
                responses,
                outputs,
                values,
            } = scratch;
            values.clear();
            values.extend(self.statics.iter().map(|&value| Complex64::new(value, 0.0)));
            responses.clear();
            match &self.dynamics {
                Dynamics::Static => {}
                Dynamics::Flat { classes } => {
                    for class in classes {
                        // A class no signal reaches has no transfer to
                        // refuse: an `idt` of a constant is fine at DC.
                        if !class.reached {
                            continue;
                        }
                        let response = class.transfer.response(frequency_hz)?;
                        for &(entry, value) in &class.terms {
                            values[entry] += response * value;
                        }
                    }
                }
                Dynamics::Nested {
                    transfers,
                    calls,
                    inputs,
                    feeds,
                    entries,
                } => {
                    responses.resize(transfers.len(), None);
                    outputs.clear();
                    for ((&class, &input), feed) in calls.iter().zip(inputs).zip(feeds) {
                        let mut total = Complex64::new(input, 0.0);
                        for &(earlier, weight) in feed {
                            total += outputs[earlier] * weight;
                        }
                        // Evaluated only where a nonzero signal reaches it,
                        // as the operator itself would be.
                        let output = if total == Complex64::new(0.0, 0.0) {
                            total
                        } else {
                            let response = match responses[class] {
                                Some(response) => response,
                                None => {
                                    let response = transfers[class].response(frequency_hz)?;
                                    responses[class] = Some(response);
                                    response
                                }
                            };
                            response * total
                        };
                        outputs.push(output);
                    }
                    for &(entry, call, value) in entries {
                        values[entry] += outputs[call] * value;
                    }
                }
            }
            Ok(with(values))
        })
    }
}

/// One instance's noise processes at one operating point.
///
/// Built once per operating point by
/// [`crate::device::VerilogADevice::try_small_signal_noise`]: each process's
/// power, exponent and table, which no frequency changes, and each injection
/// gain as a linearization of its gain program. [`Self::processes_at`] gives
/// the gains at any frequency with closed forms only.
#[derive(Clone, Debug)]
pub struct SmallSignalNoise {
    /// The processes, with each measured gain still to be filled in.
    processes: Vec<EvaluatedNoiseProcess>,
    /// Each injection's entry in `gains`, in process order, or `None` for a
    /// gain fixed in `processes`.
    entries: Vec<Option<usize>>,
    gains: SmallSignalModel,
}

impl SmallSignalNoise {
    pub(crate) fn new(
        processes: Vec<EvaluatedNoiseProcess>,
        entries: Vec<Option<usize>>,
        gains: SmallSignalModel,
    ) -> Self {
        Self {
            processes,
            entries,
            gains,
        }
    }

    /// Whether no process reaches the circuit.
    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Whether every injection gain is `a + jω·b`: no operator but a `ddt`
    /// shapes one, and no `ddt` inside another.
    pub fn gains_are_affine(&self) -> bool {
        match &self.gains.dynamics {
            Dynamics::Static => true,
            Dynamics::Flat { classes } => classes
                .iter()
                .all(|class| !class.reached || matches!(class.transfer, Transfer::Derivative)),
            Dynamics::Nested { .. } => false,
        }
    }

    /// The processes with their injection gains at `frequency_hz`.
    pub fn processes_at(&self, frequency_hz: f64) -> Result<Vec<EvaluatedNoiseProcess>, VmError> {
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "noise frequency must be finite and nonnegative, got {frequency_hz}"
            )));
        }
        let mut processes = self.processes.clone();
        self.gains.with_values(frequency_hz, |values| {
            let mut entries = self.entries.iter();
            for process in &mut processes {
                for injection in &mut process.injections {
                    let Some(&Some(entry)) = entries.next() else {
                        continue;
                    };
                    let gain = values[entry];
                    if !gain.re.is_finite() || !gain.im.is_finite() {
                        return Err(VmError::InvalidNumericResult(format!(
                            "noise process {} injection gain is non-finite at {frequency_hz} Hz",
                            process.process_id
                        )));
                    }
                    injection.gain = gain;
                }
            }
            Ok(())
        })??;
        Ok(processes)
    }
}

/// An instance's `ac_stim` injections, measured once at an operating point.
/// Only the transfer and its output rows survive into the sweep.
#[derive(Clone, Debug)]
pub struct AcStimulus {
    gains: SmallSignalModel,
    drives: Vec<AcDrive>,
}

#[derive(Clone, Debug)]
struct AcDrive {
    node_pos: usize,
    node_neg: usize,
    entry: Option<usize>,
    scale: f64,
    quadrature: crate::semantic::AcQuadrature,
}

impl AcStimulus {
    pub(crate) fn new(
        noise: SmallSignalNoise,
        scales: &[f64],
        sources: &[crate::codegen::CompiledNoiseSource],
    ) -> Result<Self, VmError> {
        let mut drives = Vec::with_capacity(noise.entries.len());
        let mut entries = noise.entries.into_iter();
        for process in noise.processes {
            let quadrature = sources
                .get(process.process_id)
                .and_then(|source| source.ac_quadrature)
                .ok_or_else(|| {
                    VmError::InvalidModel(format!(
                        "AC stimulus process {} has no quadrature",
                        process.process_id
                    ))
                })?;
            for injection in process.injections {
                let entry = entries
                    .next()
                    .ok_or(VmError::InvalidInstruction("missing AC injection"))?;
                drives.push(AcDrive {
                    node_pos: injection.node_pos,
                    node_neg: injection.node_neg,
                    entry,
                    scale: entry.map_or(injection.gain.re, |index| scales[index]),
                    quadrature,
                });
            }
        }
        Ok(Self {
            gains: noise.gains,
            drives,
        })
    }

    /// Whether no stimulus reaches the circuit.
    pub fn is_empty(&self) -> bool {
        self.drives.is_empty()
    }

    /// Each injection's phasor at `frequency_hz`: a current from `node_pos`
    /// to `node_neg` under the convention noise injections use, or a
    /// potential on a branch row.
    pub fn injections_at(
        &self,
        frequency_hz: f64,
    ) -> Result<Vec<crate::device::EvaluatedNoiseInjection>, VmError> {
        let mut injections = Vec::with_capacity(self.drives.len());
        self.visit(frequency_hz, |injection| {
            injections.push(injection);
            Ok(())
        })?;
        Ok(injections)
    }

    /// Accumulate into the sweep's unpublished RHS without allocating a
    /// process or injection vector per device. Discard the RHS on failure.
    pub fn add_to_rhs(&self, frequency_hz: f64, rhs: &mut [Complex64]) -> Result<(), VmError> {
        self.visit(frequency_hz, |injection| {
            if injection.node_pos == injection.node_neg {
                return Ok(());
            }
            for (node, gain) in [
                (injection.node_pos, injection.gain),
                (injection.node_neg, -injection.gain),
            ] {
                if node != 0 {
                    let row = rhs.get_mut(node - 1).ok_or(VmError::InvalidInstruction(
                        "ac_stim injection lies outside the solved system",
                    ))?;
                    *row += gain;
                    if !row.re.is_finite() || !row.im.is_finite() {
                        return Err(VmError::InvalidNumericResult(format!(
                            "ac_stim RHS row {node} is non-finite at {frequency_hz} Hz"
                        )));
                    }
                }
            }
            Ok(())
        })
    }

    fn visit(
        &self,
        frequency_hz: f64,
        mut add: impl FnMut(crate::device::EvaluatedNoiseInjection) -> Result<(), VmError>,
    ) -> Result<(), VmError> {
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "AC stimulus frequency must be finite and nonnegative, got {frequency_hz}"
            )));
        }
        self.gains.with_values(frequency_hz, |values| {
            for drive in &self.drives {
                let mut gain = drive.entry.map_or_else(
                    || Complex64::new(drive.scale, 0.0),
                    |entry| values[entry] * drive.scale,
                );
                if !gain.re.is_finite() || !gain.im.is_finite() {
                    return Err(VmError::InvalidNumericResult(format!(
                        "ac_stim injection gain is non-finite at {frequency_hz} Hz"
                    )));
                }
                if drive.quadrature == crate::semantic::AcQuadrature::Imaginary {
                    gain = Complex64::new(-gain.im, gain.re);
                }
                add(crate::device::EvaluatedNoiseInjection {
                    node_pos: drive.node_pos,
                    node_neg: drive.node_neg,
                    gain,
                })?;
            }
            Ok(())
        })?
    }
}

/// The dynamic part of a linearization, as the extraction measured it.
pub(crate) struct SmallSignalDynamics(Dynamics);

/// What one seeded run returned: each entry's value and the cuts it met.
pub(crate) struct Run {
    pub(crate) entries: Vec<f64>,
    pub(crate) tape: SmallSignalTape,
}

impl Run {
    /// A feed into a nested operator has to survive addition to its input
    /// *before* an outer gain can amplify it. Losing it here also makes the
    /// flatness test incorrectly discard the entire higher-order response.
    /// Give the first probe a quarter of the binary64 exponent range, with
    /// headroom for products of seeds on nested paths. All scales are exact
    /// powers of two. Back off on overflow without adding runs to the usual
    /// single-class measurement.
    fn seed_scales(&self) -> impl Iterator<Item = f64> + Clone + use<> {
        const WIDE: f64 = f64::from_bits((1023 + 256) << 52);
        const NARROW: f64 = f64::from_bits((1023 + 64) << 52);
        let largest = self
            .entries
            .iter()
            .copied()
            .chain(self.tape.cuts.iter().map(|&(_, input)| input))
            .map(f64::abs)
            .fold(1.0, f64::max)
            .min(f64::MAX / NARROW);
        const FRACTION: u32 = f64::MANTISSA_DIGITS - 1;
        let magnitude = f64::from_bits(largest.to_bits() >> FRACTION << FRACTION);
        let wide = (magnitude * WIDE).min(f64::from_bits(2046 << 52));
        let fallback = magnitude * NARROW;
        std::iter::once(wide)
            .chain((fallback > WIDE && fallback < wide).then_some(fallback))
            .chain((wide > WIDE).then_some(WIDE))
            .chain((fallback > NARROW && fallback < WIDE).then_some(fallback))
            .chain([NARROW, 1.0])
    }
}

impl SmallSignalDynamics {
    /// Extract the direct coefficient of s in the compiled linearization.
    /// Use the zero-run inputs, so a nested ddt cannot feed another ddt
    /// and add an s^2 term. Other transfers stay cut. Multiplying a ddt
    /// by a bias-dependent gain contributes only the frozen gain times
    /// the charge tangent, never the derivative of gain times charge.
    pub(crate) fn reactive(
        base: &Run,
        mut run: impl FnMut(Seed) -> Result<Run, VmError>,
    ) -> Result<Vec<(usize, f64)>, VmError> {
        let cuts = &base.tape.cuts;
        if !cuts
            .iter()
            .any(|(cut, input)| matches!(cut, Cut::Derivative(_)) && *input != 0.0)
        {
            return Ok(Vec::new());
        }
        let (seeded, scale) = Self::seeded_run(&mut run, base, base.seed_scales(), |scale| {
            Seed::Reactive(
                cuts.iter()
                    .map(|&(cut, input)| match cut {
                        Cut::Derivative(_) => input * scale,
                        _ => 0.0,
                    })
                    .collect(),
            )
        })?;
        Ok(Self::differences(&base.entries, &seeded.entries, scale))
    }

    /// Measure the dynamic part from the zero-seed run `base`, calling `run`
    /// for each further seed it needs. `transfer` freezes a class's transfer.
    pub(crate) fn measure(
        base: &Run,
        mut run: impl FnMut(Seed) -> Result<Run, VmError>,
        mut transfer: impl FnMut(Cut) -> Result<Transfer, VmError>,
    ) -> Result<Self, VmError> {
        let cuts = &base.tape.cuts;
        if cuts.is_empty() {
            return Ok(Self(Dynamics::Static));
        }
        let mut classes: Vec<Cut> = Vec::new();
        for &(cut, _) in cuts {
            if !classes.iter().any(|class| class.same_transfer(cut)) {
                classes.push(cut);
            }
        }

        // Flat until a seeded run shows a cut's input moving.
        let mut flat = Vec::with_capacity(classes.len());
        let mut nested = false;
        let scales = base.seed_scales();
        for &class in &classes {
            let (seeded, scale) = Self::seeded_run(&mut run, base, scales.clone(), |scale| {
                Seed::Class { class, scale }
            })?;
            if seeded
                .tape
                .cuts
                .iter()
                .zip(cuts)
                .any(|(&(_, after), &(_, before))| after.to_bits() != before.to_bits())
            {
                nested = true;
                break;
            }
            let mut terms = Self::differences(&base.entries, &seeded.entries, scale);
            let reached = cuts
                .iter()
                .any(|&(cut, input)| cut.same_transfer(class) && input != 0.0);
            // A common seed can disappear inside a large feedthrough before
            // two contributions cancel. Probe each driven cut independently
            // in that case, so an outer gain cannot limit an inner probe.
            if reached && terms.is_empty() {
                for (index, &(cut, input)) in cuts.iter().enumerate() {
                    if input == 0.0 || !cut.same_transfer(class) {
                        continue;
                    }
                    let (probe, scale) =
                        Self::probe_call(&mut run, base, index, scales.clone(), true)?;
                    if probe.tape.cuts.iter().zip(cuts).any(|(a, b)| a.1 != b.1) {
                        nested = true;
                        break;
                    }
                    for (entry, gain) in Self::differences(&base.entries, &probe.entries, scale) {
                        terms.push((entry, gain * input));
                    }
                }
                if nested {
                    break;
                }
            }
            flat.push(FlatClass {
                transfer: transfer(class)?,
                reached,
                terms,
            });
        }
        if !nested {
            return Ok(Self(Dynamics::Flat { classes: flat }));
        }

        let calls = Calls::measure(base, run, transfer)?;
        Ok(Self(Dynamics::Nested {
            transfers: calls.transfers,
            calls: calls.cuts.iter().map(|&(_, class)| class).collect(),
            inputs: calls.inputs,
            feeds: calls.feeds,
            entries: calls.entries,
        }))
    }

    /// Whether every operator is a `ddt` of an input with no `s` in it, so
    /// the descriptor is `G + sC` with no states.
    pub(crate) fn is_capacitive(&self) -> bool {
        match &self.0 {
            Dynamics::Static => true,
            Dynamics::Flat { classes } => classes
                .iter()
                .all(|class| matches!(class.transfer, Transfer::Derivative)),
            Dynamics::Nested { .. } => false,
        }
    }

    /// The descriptor of a [capacitive](Self::is_capacitive) linearization;
    /// `statics`, `place` and `fixed` as for [`Calls::realize`]. `None` for
    /// any other.
    pub(crate) fn capacitive(
        &self,
        statics: &[f64],
        place: impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
    ) -> Option<Result<SmallSignalDescriptor, VmError>> {
        if !self.is_capacitive() {
            return None;
        }
        let mut entries: BTreeMap<(DescriptorIndex, DescriptorIndex), Coefficient> =
            BTreeMap::new();
        for &(row, col, value) in fixed {
            entries
                .entry((row, col))
                .or_default()
                .add(Coefficient { g: value, c: 0.0 });
        }
        let mut add = |entry: usize, term: Coefficient| {
            if let Some(place) = place(entry) {
                entries.entry((place.row, place.col)).or_default().add(term);
            }
        };
        for (entry, &value) in statics.iter().enumerate() {
            add(entry, Coefficient { g: value, c: 0.0 });
        }
        if let Dynamics::Flat { classes } = &self.0 {
            for class in classes {
                for &(entry, value) in &class.terms {
                    add(entry, Coefficient { g: 0.0, c: value });
                }
            }
        }
        Some(finish(entries, Vec::new()))
    }

    /// A call probe drives exactly one cut, so the scale cannot compound
    /// across nested operators. When the ordinary probe disappears, start
    /// at the top of binary64 and back off on overflow. Keep the usual
    /// one-pass path for a visible response.
    fn probe_call(
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
        base: &Run,
        index: usize,
        scales: impl Iterator<Item = f64> + Clone,
        unresolved: bool,
    ) -> Result<(Run, f64), VmError> {
        let seed = |value| Seed::Call { index, value };
        if !unresolved {
            let (probe, scale) = Self::seeded_run(run, base, scales.clone(), seed)?;
            if probe.entries != base.entries
                || probe
                    .tape
                    .cuts
                    .iter()
                    .zip(&base.tape.cuts)
                    .any(|(a, b)| a.1 != b.1)
            {
                return Ok((probe, scale));
            }
        }
        let wide = (5_u64..=16)
            .rev()
            .map(|i| f64::from_bits((1023 + (64 * i).min(1023)) << 52));
        Self::seeded_run(run, base, wide.chain(scales), seed)
    }

    /// One seeded run, checked against the zero-seed run's structure; an
    /// overflow retries the run at the next smaller scale.
    fn seeded_run(
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
        base: &Run,
        scales: impl Iterator<Item = f64>,
        seed: impl Fn(f64) -> Seed,
    ) -> Result<(Run, f64), VmError> {
        let mut scales = scales.peekable();
        while let Some(scale) = scales.next() {
            let seeded = match run(seed(scale)) {
                // Some backends reject an overflow before publishing the
                // tape. Retry those in the same way as a non-finite entry.
                Err(VmError::InvalidNumericResult(_)) if scales.peek().is_some() => continue,
                result => result?,
            };
            if seeded.tape.cuts.len() != base.tape.cuts.len()
                || seeded.entries.len() != base.entries.len()
                || seeded
                    .tape
                    .cuts
                    .iter()
                    .zip(&base.tape.cuts)
                    .any(|(&(after, _), &(before, _))| !after.same_transfer(before))
            {
                return Err(VmError::InvalidRuntimeConfiguration(
                    "the model evaluated different operators when only their outputs changed"
                        .into(),
                ));
            }
            let finite = seeded.entries.iter().all(|value| value.is_finite())
                && seeded.tape.cuts.iter().all(|(_, input)| input.is_finite());
            if finite {
                return Ok((seeded, scale));
            }
        }
        Err(VmError::InvalidNumericResult(
            "a small-signal operator term is not representable".into(),
        ))
    }

    fn differences(base: &[f64], seeded: &[f64], scale: f64) -> Vec<(usize, f64)> {
        base.iter()
            .zip(seeded)
            .enumerate()
            .filter(|(_, (before, after))| before.to_bits() != after.to_bits())
            .map(|(entry, (before, after))| (entry, (after - before) / scale))
            .filter(|(_, value)| *value != 0.0)
            .collect()
    }
}

/// A measurement with every cut as its own call: what a descriptor realizes.
#[derive(Default)]
pub(crate) struct Calls {
    transfers: Vec<Transfer>,
    zi_timing: Vec<(usize, f64, bool)>,
    circular: Vec<(usize, CircularCut)>,
    /// Each call's cut, which names its operator site, and its class.
    cuts: Vec<(Cut, usize)>,
    /// Each call's input with every cut output held at zero.
    inputs: Vec<f64>,
    /// Each call's dependence on earlier calls' outputs.
    feeds: Vec<Vec<(usize, f64)>>,
    /// Each entry's dependence on calls' outputs: (entry, call, value).
    entries: Vec<(usize, usize, f64)>,
}

/// Where one measured entry lands in a descriptor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    pub(crate) row: DescriptorIndex,
    pub(crate) col: DescriptorIndex,
    /// The equation value the entry differentiates. Entries of one key differ
    /// only in their column, so the state terms they carry are entered once.
    pub(crate) key: (usize, usize, u64),
}

/// `g + s·c`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Coefficient {
    g: f64,
    c: f64,
}

impl Coefficient {
    fn is_zero(self) -> bool {
        self.g == 0.0 && self.c == 0.0
    }

    fn scaled(self, scale: f64) -> Self {
        Self {
            g: self.g * scale,
            c: self.c * scale,
        }
    }

    fn add(&mut self, other: Self) {
        self.g += other.g;
        self.c += other.c;
    }

    /// Equal up to the rounding two evaluations of one value can differ by.
    fn agrees_with(self, other: Self) -> bool {
        fn close(a: f64, b: f64) -> bool {
            a == b || (a - b).abs() <= 1.0e-12 * a.abs().max(b.abs())
        }
        close(self.g, other.g) && close(self.c, other.c)
    }
}

/// `g + s·c + Σ (gᵢ + s·cᵢ)·zᵢ`: a value of one column, where the scalar part
/// is the coefficient of that column and each `zᵢ` is an explicit state.
#[derive(Clone, Debug, Default, PartialEq)]
struct Form {
    scalar: Coefficient,
    states: BTreeMap<usize, Coefficient>,
}

impl Form {
    fn state(state: usize, term: Coefficient) -> Self {
        Self {
            scalar: Coefficient::default(),
            states: BTreeMap::from([(state, term)]),
        }
    }

    fn carries_s(&self) -> bool {
        self.scalar.c != 0.0 || self.states.values().any(|term| term.c != 0.0)
    }

    /// `s` times a form that carries no `s`.
    fn times_s(mut self) -> Self {
        let shift = |term: Coefficient| Coefficient { g: 0.0, c: term.g };
        self.scalar = shift(self.scalar);
        for term in self.states.values_mut() {
            *term = shift(*term);
        }
        self
    }

    fn scaled(mut self, scale: f64) -> Self {
        self.scalar = self.scalar.scaled(scale);
        for term in self.states.values_mut() {
            *term = term.scaled(scale);
        }
        self.states.retain(|_, term| !term.is_zero());
        self
    }

    fn plus(mut self, other: &Self) -> Self {
        self.scalar.add(other.scalar);
        for (&state, &term) in &other.states {
            self.states.entry(state).or_default().add(term);
        }
        self.states.retain(|_, term| !term.is_zero());
        self
    }
}

/// An operator site realized as states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Site {
    Laplace(usize),
    Idt(usize),
    Ddt(usize),
    Zi(usize),
    Delay(usize, u64),
}

/// A site's states, with the weight each one's equation gives the input,
/// and the input assembled so far.
#[derive(Debug, Default)]
struct SiteInput {
    rows: Vec<(usize, f64)>,
    columns: BTreeMap<DescriptorIndex, Coefficient>,
    states: BTreeMap<usize, Coefficient>,
}

/// Enter `input`, a value of the columns `reach`, as the input of `site`.
fn connect<'a>(
    sites: &'a mut BTreeMap<Site, SiteInput>,
    site: Site,
    input: &Form,
    reach: &[DescriptorIndex],
) -> Result<&'a SiteInput, VmError> {
    let cut = sites.get_mut(&site).expect("every cut site was allocated");
    if !input.scalar.is_zero() {
        for &column in reach {
            agree(&mut cut.columns, column, input.scalar, || {
                format!("{site:?} input along {column:?}")
            })?;
        }
    }
    for (&state, &term) in &input.states {
        agree(&mut cut.states, state, term, || {
            format!("{site:?} input on state {state}")
        })?;
    }
    Ok(cut)
}

/// Insert `term` at `key`, or check it against the value already there.
fn agree<K: Ord + Copy>(
    map: &mut BTreeMap<K, Coefficient>,
    key: K,
    term: Coefficient,
    what: impl FnOnce() -> String,
) -> Result<(), VmError> {
    if term.is_zero() {
        return Ok(());
    }
    match map.get(&key) {
        None => {
            map.insert(key, term);
            Ok(())
        }
        Some(existing) if existing.agrees_with(term) => Ok(()),
        Some(existing) => Err(VmError::InconsistentDescriptor(format!(
            "{} is {} + s*{} in one program and {} + s*{} in another",
            what(),
            existing.g,
            existing.c,
            term.g,
            term.c
        ))),
    }
}

impl Calls {
    /// The exact descriptor of the measured linearization: `statics` is each
    /// entry's static value, `place` puts an entry in the descriptor (or
    /// leaves it out), and `fixed` are further constant entries.
    ///
    /// Each `laplace_*` filter, each `idt` site and each `ddt` site whose
    /// input already carries `s` becomes explicit states with their own
    /// equations; every other `ddt` is `s` on its input. A call that reaches
    /// no placed entry contributes nothing, and a state no input reaches is
    /// removed.
    pub(crate) fn realize(
        &self,
        statics: &[f64],
        place: impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
    ) -> Result<SmallSignalDescriptor, VmError> {
        self.realize_method(statics, place, fixed, None)
    }

    pub(crate) fn realize_study(
        &self,
        statics: &[f64],
        place: impl Fn(usize) -> Option<Place>,
        method: PzMethod,
        tape: &SmallSignalTape,
    ) -> Result<(SmallSignalDescriptor, Vec<PzOperator>), VmError> {
        let mut operators = BTreeMap::new();
        let mut widths = tape.zi_timing.iter();
        for (index, &(cut, class)) in self.cuts.iter().enumerate() {
            let width = if matches!(cut, Cut::Zi(_)) {
                let Some(&(call, width, _)) = widths.next() else {
                    return Err(VmError::InvalidInstruction("missing zi transition width"));
                };
                if call != index {
                    return Err(VmError::InvalidInstruction("misaligned zi timing"));
                }
                width
            } else {
                0.0
            };
            if let Some(operator) = method.inspect(cut, &self.transfers[class], width)? {
                let site = match operator {
                    PzOperator::Sampled { filter, .. } => filter,
                    PzOperator::DelayPade { buffer, .. } => buffer,
                };
                if let Some(previous) = operators.insert(site, operator)
                    && previous != operator
                {
                    return Err(VmError::InconsistentDescriptor(format!(
                        "operator {site} has inconsistent timing"
                    )));
                }
            }
        }
        let descriptor = self.realize_method(statics, place, &[], Some(method))?;
        Ok((descriptor, operators.into_values().collect()))
    }

    fn realize_method(
        &self,
        statics: &[f64],
        place: impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
        method: Option<PzMethod>,
    ) -> Result<SmallSignalDescriptor, VmError> {
        // The columns each call's output reaches, directly or through later
        // calls; a call's own column is among them.
        let mut reach: Vec<Vec<DescriptorIndex>> = vec![Vec::new(); self.cuts.len()];
        let insert = |columns: &mut Vec<DescriptorIndex>, column| {
            if let Err(at) = columns.binary_search(&column) {
                columns.insert(at, column);
            }
        };
        for &(entry, call, value) in &self.entries {
            if value != 0.0
                && let Some(place) = place(entry)
            {
                insert(&mut reach[call], place.col);
            }
        }
        for later in (0..self.cuts.len()).rev() {
            for &(earlier, weight) in &self.feeds[later] {
                if weight != 0.0 {
                    for column in reach[later].clone() {
                        insert(&mut reach[earlier], column);
                    }
                }
            }
        }

        let mut ddt_cuts = BTreeSet::new();
        loop {
            match self.realize_with(&reach, statics, &place, fixed, &ddt_cuts, method)? {
                Ok(descriptor) => return Ok(descriptor),
                Err(slot) => {
                    ddt_cuts.insert(slot);
                }
            }
        }
    }

    /// One pass with the `ddt` sites in `ddt_cuts` cut; `Err(slot)` when the
    /// pass met another `ddt` site that must cut.
    fn realize_with(
        &self,
        reach: &[Vec<DescriptorIndex>],
        statics: &[f64],
        place: &impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
        ddt_cuts: &BTreeSet<usize>,
        method: Option<PzMethod>,
    ) -> Result<Result<SmallSignalDescriptor, usize>, VmError> {
        // The sites that cut, in a fixed order, so every backend numbers the
        // states alike whatever order its compiled code met them in.
        let mut sites = BTreeMap::new();
        for (&(cut, class), reach) in self.cuts.iter().zip(reach) {
            if reach.is_empty() {
                continue;
            }
            let site = match cut {
                Cut::Derivative(slot) if ddt_cuts.contains(&slot) => Site::Ddt(slot),
                Cut::Integral(Some(slot)) => Site::Idt(slot),
                Cut::Laplace(filter) if !self.realization(class, filter)?.b.is_empty() => {
                    Site::Laplace(filter)
                }
                Cut::Zi(filter) if matches!(method, Some(PzMethod::Sampled { .. })) => {
                    Site::Zi(filter)
                }
                Cut::Delay { buffer, delay }
                    if matches!(method, Some(PzMethod::DelayPade { .. })) && delay > 0.0 =>
                {
                    Site::Delay(buffer, delay.to_bits())
                }
                _ => continue,
            };
            sites.insert(site, SiteInput::default());
        }
        let mut states = Vec::new();
        let mut dynamics = Vec::new();
        for (&site, input) in &mut sites {
            match site {
                Site::Ddt(_) => {
                    let state = states.len();
                    states.push(DescriptorStateKind::Auxiliary);
                    dynamics.push((state, state, Coefficient { g: 1.0, c: 0.0 }));
                    input.rows.push((state, -1.0));
                }
                Site::Idt(slot) => {
                    let state = states.len();
                    states.push(DescriptorStateKind::Idt { slot });
                    dynamics.push((state, state, Coefficient { g: 0.0, c: 1.0 }));
                    input.rows.push((state, -1.0));
                }
                Site::Delay(_, bits) => {
                    // (1 + s*tau/2) q = in. The output is 2q - in.
                    let state = states.len();
                    states.push(DescriptorStateKind::Auxiliary);
                    dynamics.push((
                        state,
                        state,
                        Coefficient {
                            g: 1.0,
                            c: f64::from_bits(bits) * 0.5,
                        },
                    ));
                    input.rows.push((state, -1.0));
                }
                Site::Zi(filter) => {
                    // A(z^-1) w = in, y = B(z^-1) w. Use an algebraic
                    // w[0] and q[k] = z^-k w. Keeping a0 in the pencil
                    // avoids rounding feedback coefficients or dividing
                    // by tiny leading terms. The variable is u=z-1.
                    let Some(Transfer::Zi(_, zi)) = self
                        .transfers
                        .iter()
                        .find(|t| matches!(t, Transfer::Zi(id, _) if *id == filter))
                    else {
                        return Err(VmError::InvalidInstruction(
                            "a zi cut has no sampled transfer",
                        ));
                    };
                    let (num, den, _, _) = zi.definition();
                    let first = states.len();
                    states.push(DescriptorStateKind::Auxiliary);
                    input.rows.push((first, -1.0));
                    for (k, &coefficient) in den.iter().enumerate() {
                        dynamics.push((
                            first,
                            first + k,
                            Coefficient {
                                g: coefficient,
                                c: 0.0,
                            },
                        ));
                    }
                    for k in 1..num.len().max(den.len()) {
                        let row = first + k;
                        states.push(DescriptorStateKind::Auxiliary);
                        dynamics.push((row, row, Coefficient { g: 1.0, c: 1.0 }));
                        dynamics.push((row, row - 1, Coefficient { g: -1.0, c: 0.0 }));
                    }
                }
                Site::Laplace(filter) => {
                    let class = self
                        .cuts
                        .iter()
                        .find(|(cut, _)| *cut == Cut::Laplace(filter))
                        .map(|&(_, class)| class)
                        .expect("a cut site has a call");
                    let realization = self.realization(class, filter)?;
                    let first = states.len();
                    for _ in realization.b {
                        states.push(DescriptorStateKind::Laplace { filter });
                    }
                    for (row, a_row) in realization.a.iter().enumerate() {
                        for (col, &a) in a_row.iter().enumerate() {
                            let term = Coefficient {
                                g: -a,
                                c: if row == col { 1.0 } else { 0.0 },
                            };
                            if !term.is_zero() {
                                dynamics.push((first + row, first + col, term));
                            }
                        }
                    }
                    input.rows.extend(
                        realization
                            .b
                            .iter()
                            .enumerate()
                            .map(|(row, &b)| (first + row, -b)),
                    );
                }
            }
        }

        let mut outputs: Vec<Form> = Vec::with_capacity(self.cuts.len());
        for (call, &(cut, class)) in self.cuts.iter().enumerate() {
            if reach[call].is_empty() {
                outputs.push(Form::default());
                continue;
            }
            let mut input = Form {
                scalar: Coefficient {
                    g: self.inputs[call],
                    c: 0.0,
                },
                states: BTreeMap::new(),
            };
            for &(earlier, weight) in &self.feeds[call] {
                input = input.plus(&outputs[earlier].clone().scaled(weight));
            }
            let reach = &reach[call];
            let output = match cut {
                Cut::Derivative(slot) if !ddt_cuts.contains(&slot) => {
                    if input.carries_s() {
                        return Ok(Err(slot));
                    }
                    input.times_s()
                }
                Cut::Derivative(slot) => {
                    let state = connect(&mut sites, Site::Ddt(slot), &input, reach)?.rows[0].0;
                    Form::state(state, Coefficient { g: 0.0, c: 1.0 })
                }
                Cut::Integral(Some(slot)) => {
                    let state = connect(&mut sites, Site::Idt(slot), &input, reach)?.rows[0].0;
                    Form::state(state, Coefficient { g: 1.0, c: 0.0 })
                }
                Cut::Integral(None) => {
                    // The legacy companion factor names no integration slot,
                    // so the programs that reach it cannot share one state.
                    return Err(VmError::InvalidInstruction(
                        "IdtJacobian names no integration slot to realize as a descriptor state",
                    ));
                }
                Cut::Laplace(filter) => {
                    let realization = self.realization(class, filter)?;
                    let feedthrough = input.clone().scaled(realization.d);
                    if realization.b.is_empty() {
                        feedthrough
                    } else {
                        let rows = &connect(&mut sites, Site::Laplace(filter), &input, reach)?.rows;
                        Form {
                            scalar: Coefficient::default(),
                            states: rows
                                .iter()
                                .zip(realization.c)
                                .filter(|(_, c)| **c != 0.0)
                                .map(|(&(state, _), &c)| (state, Coefficient { g: c, c: 0.0 }))
                                .collect(),
                        }
                        .plus(&feedthrough)
                    }
                }
                Cut::Zi(filter) if matches!(method, Some(PzMethod::Sampled { .. })) => {
                    let first = connect(&mut sites, Site::Zi(filter), &input, reach)?.rows[0].0;
                    let Transfer::Zi(_, zi) = &self.transfers[class] else {
                        return Err(VmError::InvalidInstruction(
                            "a zi cut has no sampled transfer",
                        ));
                    };
                    let (num, _, _, _) = zi.definition();
                    Form {
                        scalar: Coefficient::default(),
                        states: num
                            .iter()
                            .enumerate()
                            .filter(|(_, b)| **b != 0.0)
                            .map(|(i, &b)| (first + i, Coefficient { g: b, c: 0.0 }))
                            .collect(),
                    }
                }
                Cut::Delay { buffer, delay }
                    if matches!(method, Some(PzMethod::DelayPade { .. })) =>
                {
                    if delay == 0.0 {
                        input
                    } else {
                        let site = Site::Delay(buffer, delay.to_bits());
                        let state = connect(&mut sites, site, &input, reach)?.rows[0].0;
                        Form::state(state, Coefficient { g: 2.0, c: 0.0 }).plus(&input.scaled(-1.0))
                    }
                }
                Cut::Zi(_) => return Err(VmError::NonRationalOperator(ZI)),
                Cut::Delay { .. } => return Err(VmError::NonRationalOperator(ABSDELAY)),
            };
            outputs.push(output);
        }

        let mut entries: BTreeMap<(DescriptorIndex, DescriptorIndex), Coefficient> =
            BTreeMap::new();
        let mut add = |row, col, term: Coefficient| {
            entries.entry((row, col)).or_default().add(term);
        };
        for &(row, col, value) in fixed {
            add(row, col, Coefficient { g: value, c: 0.0 });
        }
        for (entry, &value) in statics.iter().enumerate() {
            if let Some(place) = place(entry) {
                add(place.row, place.col, Coefficient { g: value, c: 0.0 });
            }
        }
        let mut terms: BTreeMap<
            (usize, usize, u64),
            (DescriptorIndex, BTreeMap<usize, Coefficient>),
        > = BTreeMap::new();
        for &(entry, call, value) in &self.entries {
            let Some(place) = place(entry) else {
                continue;
            };
            let output = &outputs[call];
            add(place.row, place.col, output.scalar.scaled(value));
            let (_, states) = terms
                .entry(place.key)
                .or_insert_with(|| (place.row, BTreeMap::new()));
            for (&state, &term) in &output.states {
                agree(states, state, term.scaled(value), || {
                    format!("the output {:?} on state {state}", place.key)
                })?;
            }
        }
        for (row, states) in terms.values() {
            for (&state, &term) in states {
                add(*row, DescriptorIndex::State(state), term);
            }
        }
        for (row, col, term) in dynamics {
            add(
                DescriptorIndex::State(row),
                DescriptorIndex::State(col),
                term,
            );
        }
        for input in sites.values() {
            for &(state, weight) in &input.rows {
                let row = DescriptorIndex::State(state);
                for (&col, &term) in &input.columns {
                    add(row, col, term.scaled(weight));
                }
                for (&inner, &term) in &input.states {
                    add(row, DescriptorIndex::State(inner), term.scaled(weight));
                }
            }
        }
        Ok(Ok(finish(entries, states)?))
    }

    /// The state-space realization of the Laplace filter the calls of
    /// `class` apply.
    fn realization(
        &self,
        class: usize,
        filter: usize,
    ) -> Result<crate::laplace::StateSpaceRealization<'_>, VmError> {
        let Transfer::Laplace(_, transfer) = &self.transfers[class] else {
            return Err(VmError::InvalidInstruction(
                "a Laplace cut has no Laplace transfer",
            ));
        };
        transfer.realization().map_err(|error| {
            VmError::classified(
                error.is_iterate_dependent(),
                format!("Laplace filter {filter}: {error}"),
            )
        })
    }
}

/// The descriptor of summed `entries` over `states`: zero entries dropped,
/// every entry finite, and every state no input reaches, directly or through
/// other states' equations, removed with each entry that names it. Such a
/// state is identically zero in every small-signal solution.
fn finish(
    mut entries: BTreeMap<(DescriptorIndex, DescriptorIndex), Coefficient>,
    states: Vec<DescriptorStateKind>,
) -> Result<SmallSignalDescriptor, VmError> {
    entries.retain(|_, term| !term.is_zero());
    if let Some(((row, col), term)) = entries
        .iter()
        .find(|(_, term)| !term.g.is_finite() || !term.c.is_finite())
    {
        return Err(VmError::InvalidNumericResult(format!(
            "small-signal descriptor entry ({row:?}, {col:?}) is {} + s*{}",
            term.g, term.c
        )));
    }
    let mut reached = vec![false; states.len()];
    let mut pending: Vec<usize> = entries
        .keys()
        .filter_map(|&(row, col)| match (row, col) {
            (DescriptorIndex::State(state), DescriptorIndex::Circuit(_))
            | (DescriptorIndex::State(state), DescriptorIndex::NoiseInput) => Some(state),
            _ => None,
        })
        .collect();
    while let Some(state) = pending.pop() {
        if std::mem::replace(&mut reached[state], true) {
            continue;
        }
        pending.extend(entries.keys().filter_map(|&(row, col)| match (row, col) {
            (DescriptorIndex::State(to), DescriptorIndex::State(from)) if from == state => Some(to),
            _ => None,
        }));
    }
    let mut next = 0;
    let renumbered: Vec<Option<usize>> = reached
        .iter()
        .map(|&kept| {
            kept.then(|| {
                next += 1;
                next - 1
            })
        })
        .collect();
    let place = |index: DescriptorIndex| match index {
        DescriptorIndex::State(state) => renumbered[state].map(DescriptorIndex::State),
        other => Some(other),
    };
    Ok(SmallSignalDescriptor {
        states: states
            .into_iter()
            .zip(&renumbered)
            .filter_map(|(kind, index)| index.map(|_| kind))
            .collect(),
        entries: entries
            .into_iter()
            .filter_map(|((row, col), term)| {
                Some(DescriptorEntry {
                    row: place(row)?,
                    col: place(col)?,
                    g: term.g,
                    c: term.c,
                })
            })
            .collect(),
    })
}

impl Calls {
    /// Measure every cut of `base` as its own call: one seeded run per call.
    pub(crate) fn measure(
        base: &Run,
        mut run: impl FnMut(Seed) -> Result<Run, VmError>,
        mut transfer: impl FnMut(Cut) -> Result<Transfer, VmError>,
    ) -> Result<Self, VmError> {
        let cuts = &base.tape.cuts;
        let mut classes: Vec<Cut> = Vec::new();
        for &(cut, _) in cuts {
            if !classes.iter().any(|class| class.same_transfer(cut)) {
                classes.push(cut);
            }
        }
        let mut transfers = Vec::with_capacity(classes.len());
        for &class in &classes {
            transfers.push(transfer(class)?);
        }
        let calls = cuts
            .iter()
            .map(|&(cut, _)| {
                let class = classes
                    .iter()
                    .position(|class| class.same_transfer(cut))
                    .expect("every cut has a class");
                (cut, class)
            })
            .collect::<Vec<_>>();
        let inputs = cuts.iter().map(|&(_, input)| input).collect::<Vec<_>>();
        let mut feeds = vec![Vec::new(); cuts.len()];
        let mut entries = Vec::new();
        let scales = base.seed_scales();
        for index in 0..cuts.len() {
            let (seeded, scale) =
                SmallSignalDynamics::probe_call(&mut run, base, index, scales.clone(), false)?;
            for (later, (&(_, after), &(_, before))) in
                seeded.tape.cuts.iter().zip(cuts).enumerate()
            {
                if after.to_bits() == before.to_bits() {
                    continue;
                }
                if later <= index {
                    return Err(VmError::InvalidRuntimeConfiguration(
                        "a small-signal operator input depends on a later operator output".into(),
                    ));
                }
                feeds[later].push((index, (after - before) / scale));
            }
            for (entry, value) in
                SmallSignalDynamics::differences(&base.entries, &seeded.entries, scale)
            {
                entries.push((entry, index, value));
            }
        }
        Ok(Self {
            transfers,
            cuts: calls,
            zi_timing: base.tape.zi_timing.clone(),
            circular: base.tape.circular.clone(),
            inputs,
            feeds,
            entries,
        })
    }
}

/// The part of an `idtmod` derivative that its modulus's tangent carries: the
/// number of wraps at the operating point times that tangent, a real gain
/// with no frequency in it. Zero for `idt` and for a modulus that does not
/// move.
pub(crate) fn circular_modulus_term(
    wrapped: bool,
    origin: Option<&IdtModOrigin>,
    phase: f64,
    modulus: f64,
    offset: f64,
    modulus_derivative: f64,
) -> Result<f64, VmError> {
    use rspice_veriloga_runtime::arithmetic::ScaledValue;
    if !wrapped || modulus_derivative == 0.0 {
        return Ok(0.0);
    }
    let origin = origin.ok_or(VmError::InvalidInstruction(
        "circular integral derivative has no operating-point origin",
    ))?;
    origin
        .branch_derivative_scaled(
            phase,
            modulus,
            offset,
            ScaledValue::new(0.0),
            ScaledValue::new(modulus_derivative),
        )
        .map(ScaledValue::binary64)
        .map_err(|detail| VmError::InvalidNumericResult(detail.into()))
}

/// Linearizations (or noise measurements) kept for the operating point they
/// were measured at.
///
/// A sweep asks once per frequency point and only its first ask measures.
/// The owner forgets them ([`Self::forget`]) whenever an instance they were
/// measured from changes, or names that change in `revision`; a copy starts
/// empty.
pub struct SmallSignalCache<T = SmallSignalModel>(std::sync::Mutex<Option<CachedModels<T>>>);

struct CachedModels<T> {
    analysis: u8,
    revision: u64,
    time: u64,
    point: Vec<u64>,
    models: std::sync::Arc<[T]>,
}

impl<T> Default for SmallSignalCache<T> {
    fn default() -> Self {
        Self(std::sync::Mutex::new(None))
    }
}

impl<T> Clone for SmallSignalCache<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<T> std::fmt::Debug for SmallSignalCache<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SmallSignalCache")
    }
}

impl<T> SmallSignalCache<T> {
    /// Drop what was measured.
    pub fn forget(&mut self) {
        *self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// The linearizations for analysis code `analysis` at `point` and `time`,
    /// measured by `measure` unless the ones kept were measured there.
    pub fn get_or_measure<E>(
        &self,
        analysis: u8,
        revision: u64,
        time: f64,
        point: &[f64],
        measure: impl FnOnce() -> Result<Vec<T>, E>,
    ) -> Result<std::sync::Arc<[T]>, E> {
        let mut kept = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = kept.as_ref()
            && cached.analysis == analysis
            && cached.revision == revision
            && cached.time == time.to_bits()
            && cached.point.len() == point.len()
            && cached
                .point
                .iter()
                .zip(point)
                .all(|(&kept, value)| kept == value.to_bits())
        {
            return Ok(cached.models.clone());
        }
        *kept = None;
        let models: std::sync::Arc<[T]> = measure()?.into();
        *kept = Some(CachedModels {
            analysis,
            revision,
            time: time.to_bits(),
            point: point.iter().map(|value| value.to_bits()).collect(),
            models: models.clone(),
        });
        Ok(models)
    }
}
