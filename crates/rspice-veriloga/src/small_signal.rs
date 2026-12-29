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
//! through the closed forms above ([`SmallSignalModel::stamp`]). The normal
//! sweep reuses its buffers. Reentrant stamps and exceptional arithmetic
//! can request their own temporary storage.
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
mod product_chains;
mod products;
pub use history::{NoiseHistory, TransientNoiseTransfer};
pub use products::Product;
use rspice_veriloga_runtime::arithmetic::{ArithmeticError, Phasor, ScaledValue};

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
    /// One observation immediately preceding a product. Never driven.
    Operand,
    /// A product of tangents from a dynamic derivative readback.
    Product(Product),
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

pub(crate) type DirectSite = (crate::canonical_ir::state::CanonicalStateOperator, usize);

impl Cut {
    /// A site is stable through JIT prelude sharing. In particular a delay
    /// is identified by its buffer, regardless of its clamped time at bias.
    pub(crate) fn site(self) -> Option<DirectSite> {
        use crate::canonical_ir::state::CanonicalStateOperator as State;
        Some(match self {
            Self::Derivative(k) => (State::Ddt, k),
            Self::Integral(Some(k)) => (State::Idt, k),
            Self::Laplace(k) => (State::Laplace, k),
            Self::Zi(k) => (State::Zi, k),
            Self::Delay { buffer, .. } => (State::Absdelay, buffer),
            _ => return None,
        })
    }

    /// Whether two cuts apply the same transfer at every frequency, so one
    /// seeded run can measure both together.
    pub(crate) fn same_transfer(self, other: Self) -> bool {
        match (self, other) {
            (Self::Operand, Self::Operand) => true,
            (Self::Product(a), Self::Product(b)) => a == b,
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
    /// Capture physical readbacks before opening the operator paths.
    Readback,
    /// All solver directions and product outputs disabled.
    Isolated,
    /// Physical slopes with operator outputs held at zero.
    Zero,
    /// Measure physical directions at a different exponent, with all
    /// operator outputs still held at zero.
    Physical(f64),
    /// Check independent charge slopes at a second exponent while
    /// returning each slope at its ordinary scale.
    CheckCharges,
    /// Scaled zero-run inputs of one transfer class, zero elsewhere.
    Class(Box<[f64]>),
    /// The cut evaluated `index`-th returns `value`; every other returns zero.
    Call { index: usize, value: f64 },
}

impl Seed {
    pub(crate) fn physical_scale(&self) -> Option<f64> {
        match *self {
            Self::Physical(value) => Some(value),
            Self::CheckCharges => Some(SmallSignalDynamics::WIDE),
            _ => None,
        }
    }
}

/// The record of one run of the compiled model with its operator actions cut.
///
/// Installed on the instance's context for the run. The bytecode executor,
/// the native helpers and the WebAssembly helpers (which execute on the same
/// context) all consult it before applying an operator's own action.
#[derive(Clone, Debug)]
pub struct SmallSignalTape {
    seed: Seed,
    // A ddx readback is a primal value. It can share an operator with
    // an actual Jacobian entry, but must never observe its probe value.
    readbacks: Vec<f64>,
    read_cursor: Option<usize>,
    /// Each cut the run evaluated, in order, with the tangent it was given.
    pub(crate) cuts: Vec<(Cut, f64)>,
    /// Calls made by the assignment pass can reach any matrix entry.
    /// Calls local to two different Jacobian programs cannot cancel.
    shared_drives: usize,
    entry_start: usize,
    summed_drives: bool,
    has_products: bool,
    parallel_charges: bool,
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

/// Storage reused between measurements of a single operating point.
/// Record checked values in execution order, including repeated loop
/// visits. Hand the same buffer back even when a wide probe overflows.
#[derive(Default)]
pub(crate) struct Replay {
    cut_capacity: usize,
    readbacks: Option<Vec<f64>>,
}

impl Replay {
    pub(crate) fn begin(&mut self, seed: Seed) -> Box<SmallSignalTape> {
        Box::new(SmallSignalTape {
            seed,
            read_cursor: self.readbacks.is_some().then_some(0),
            readbacks: self.readbacks.take().unwrap_or_default(),
            cuts: Vec::with_capacity(self.cut_capacity),
            shared_drives: 0,
            entry_start: 0,
            summed_drives: false,
            has_products: false,
            parallel_charges: false,
            error: None,
            origins: Vec::new(),
            circular_blocker: None,
            zi_timing: Vec::new(),
            circular: Vec::new(),
        })
    }

    pub(crate) fn finish(&mut self, tape: &mut SmallSignalTape) {
        self.cut_capacity = tape.cuts.len();
        if let Some(count) = tape.read_cursor
            && count != tape.readbacks.len()
        {
            tape.error.get_or_insert_with(|| {
                VmError::InvalidRuntimeConfiguration(
                    "the model changed its ddx readback sequence during AC measurement".into(),
                )
            });
        }
        self.readbacks = Some(std::mem::take(&mut tape.readbacks));
    }
}

impl SmallSignalTape {
    /// Keep the original checked value in the primal. Its outer
    /// derivative is a separate expression and still sees every cut.
    pub(crate) fn readback(&mut self, value: f64) -> f64 {
        if let Some(index) = &mut self.read_cursor {
            let original = self.readbacks.get(*index).copied();
            *index += 1;
            original.unwrap_or(value)
        } else {
            self.readbacks.push(value);
            value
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

    /// A nonzero group result can still hide a term between two larger,
    /// opposing ones. Count only simultaneously driven calls. Thousands of
    /// independent single-charge entries can still use one class probe.
    pub(crate) fn finish_entry(&mut self, shared: bool) {
        if self.summed_drives || !matches!(self.seed, Seed::Zero) {
            return;
        }
        let count = self.cuts[self.entry_start..]
            .iter()
            .filter(|(_, input)| *input != 0.0)
            .take(3)
            .count();
        self.summed_drives = self.shared_drives + count >= 3;
        if shared {
            self.shared_drives = count;
        }
        self.entry_start = self.cuts.len();
    }

    /// The native assignment pass can evaluate all the columns of a
    /// charge bank at once. Recognize independent additions from the
    /// model's Jacobians, regardless of where a backend put their actions.
    pub(crate) fn finish_matrix(&mut self, plain_charges: impl FnOnce() -> bool) {
        self.parallel_charges = self.summed_drives
            && plain_charges()
            && self
                .cuts
                .iter()
                .all(|(cut, _)| matches!(cut, Cut::Derivative(_)));
    }

    /// Large weighted sums otherwise require one full replay per site.
    /// Small or unweighted rows already have a single class probe.
    pub(crate) fn weighted_charges(&self) -> bool {
        self.summed_drives
            && !self.parallel_charges
            && !self.has_products
            && self
                .cuts
                .iter()
                .all(|(cut, _)| matches!(cut, Cut::Derivative(_)))
    }

    /// Keep the ordinary DC action of a filter while collecting the
    /// checked source values. Derivatives and integrators still freeze.
    pub(crate) fn capturing_readbacks(&self) -> bool {
        matches!(self.seed, Seed::Readback)
    }

    /// Record a cut and return its seeded output.
    #[inline]
    pub(crate) fn cut(&mut self, cut: Cut, input: f64) -> f64 {
        let index = self.cuts.len();
        self.cuts.push((cut, input));
        match self.seed {
            Seed::Readback if matches!(cut, Cut::Delay { .. }) => input,
            Seed::Readback | Seed::Zero | Seed::Isolated | Seed::Physical(_) => 0.0,
            Seed::CheckCharges => input * (1. / SmallSignalDynamics::WIDE),
            Seed::Class(ref inputs) => inputs.get(index).copied().unwrap_or_default(),
            Seed::Call {
                index: seeded,
                value,
            } if seeded == index => value,
            Seed::Call { .. } => 0.0,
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
    Operand,
    Product(Product),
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
            Cut::Operand => Self::Operand,
            Cut::Product(op) => Self::Product(op),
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

    fn dc_integral_error() -> VmError {
        VmError::InvalidNumericResult(
            "idt/idtmod small-signal transfer is singular at zero frequency".into(),
        )
    }

    /// The transfer at `frequency_hz`, or the reason it has none there.
    fn response(&self, frequency_hz: f64) -> Result<Phasor, VmError> {
        match self {
            Self::Operand | Self::Product(_) => unreachable!("products use the nested evaluation"),
            Self::Derivative => Ok(Phasor::angular(frequency_hz, false)),
            Self::Integral => {
                if frequency_hz == 0.0 {
                    return Err(Self::dc_integral_error());
                }
                Ok(Phasor::angular(frequency_hz, true))
            }
            Self::Laplace(id, filter) => {
                filter
                    .frequency_response_scaled(frequency_hz)
                    .map_err(|error| {
                        VmError::classified(
                            error.is_iterate_dependent(),
                            format!("Laplace filter {id}: {error}"),
                        )
                    })
            }
            Self::Zi(id, filter) => filter
                .frequency_response_scaled(frequency_hz)
                .map_err(|error| VmError::InvalidNumericResult(format!("zi filter {id}: {error}"))),
            Self::Delay(delay) => {
                rspice_veriloga_runtime::polynomial::delay_response_scaled(frequency_hz, *delay)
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
    Flat {
        classes: Vec<FlatClass>,
        /// Sparse terms (entry, class, value), grouped by entry.
        entries: Vec<(usize, usize, f64)>,
    },
    /// Cuts feed cuts. With `y_c = T_c(ω) (A_c + Σ_{c' < c} B_{cc'} y_{c'})`,
    /// `Y = G + C y`: a forward substitution in evaluation order.
    Nested {
        /// A driven integral remains singular at zero frequency even if a
        /// preceding derivative would reduce the numerical input to zero.
        driven_integral: bool,
        transfers: Vec<Transfer>,
        /// The class of each call, indexing `transfers`.
        calls: Vec<usize>,
        /// Reciprocal probe amplitudes for gains outside binary64. Empty
        /// when every outgoing gain fit in a normal coefficient.
        probe_factors: Vec<f64>,
        /// Each call's input with every cut output held at zero.
        inputs: Vec<f64>,
        /// Empty on the ordinary path. Recover exceptional physical inputs
        /// once per bias, before adding any frequency-dependent feeds.
        scaled_inputs: Vec<ScaledValue>,
        /// Each call's dependence on earlier calls' outputs.
        feeds: Vec<Vec<(usize, f64)>>,
        /// Each entry's dependence on calls' outputs: (entry, call, value).
        entries: Vec<(usize, usize, f64)>,
    },
}

impl Dynamics {
    // The public Laplace and Zi APIs distinguish an exact zero from an
    // unrepresentable final component. An unrelated filter on another row
    // must not change how a plain derivative or delay rounds.
    #[cold]
    fn filtered(&self, group: &[(usize, usize, f64)]) -> bool {
        let filter = |t: &Transfer| matches!(t, Transfer::Laplace(..) | Transfer::Zi(..));
        match self {
            Self::Flat { classes, .. } => group
                .iter()
                .any(|&(_, class, _)| filter(&classes[class].transfer)),
            Self::Nested {
                transfers,
                calls,
                feeds,
                ..
            } => {
                let mut depends = Vec::with_capacity(calls.len());
                for (&class, feed) in calls.iter().zip(feeds) {
                    let filtered_product = match transfers[class] {
                        Transfer::Product(op) => {
                            depends[depends.len() - op.operands()..].contains(&true)
                        }
                        _ => false,
                    };
                    depends.push(
                        filtered_product
                            || filter(&transfers[class])
                            || feed.iter().any(|&(i, _)| depends[i]),
                    );
                }
                group.iter().any(|&(_, call, _)| depends[call])
            }
            Self::Static => false,
        }
    }
}

type EntryTerms = Vec<(usize, f64)>;

/// One transfer class of a [`Dynamics::Flat`] linearization.
#[derive(Clone, Debug)]
struct FlatClass {
    transfer: Transfer,
    /// Whether a nonzero signal reaches any cut of the class. The transfer is
    /// evaluated, and can refuse, exactly when one does, as the operator
    /// itself would be, even where its output is then multiplied by zero.
    reached: bool,
}

/// Per-thread room for one frequency point: each class's transfer, a nested
/// linearization's forward substitution and the entries being summed, so a
/// sweep allocates only on its first point.
#[derive(Default)]
struct Scratch {
    responses: Vec<Option<Phasor>>,
    outputs: Vec<Phasor>,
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

fn transfer_error(error: ArithmeticError) -> VmError {
    VmError::InvalidNumericResult(format!(
        "cannot accumulate a small-signal transfer: {error:?}"
    ))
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
        self.with_values(frequency_hz, &[], |values| {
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
        scales: &[f64],
        with: impl FnOnce(&[Complex64]) -> R,
    ) -> Result<R, VmError> {
        Scratch::with(|scratch| {
            let Scratch {
                responses,
                outputs,
                values,
            } = scratch;
            values.clear();
            if scales.is_empty() {
                values.extend(self.statics.iter().map(|&v| Complex64::new(v, 0.)));
            } else {
                values.extend(
                    self.statics
                        .iter()
                        .zip(scales)
                        .map(|(&v, &k)| Complex64::new(v * k, 0.)),
                );
            }
            outputs.clear();
            let entries = match &self.dynamics {
                Dynamics::Static => return Ok(with(values)),
                Dynamics::Flat { classes, entries } => {
                    // One direct charge per entry is the ordinary compact
                    // model. No reduction or extended exponent is needed.
                    if scales.is_empty()
                        && let [
                            FlatClass {
                                transfer: Transfer::Derivative,
                                ..
                            },
                        ] = &classes[..]
                    {
                        let omega = std::f64::consts::TAU * frequency_hz;
                        if omega.is_normal() || frequency_hz == 0. {
                            for &(entry, _, weight) in entries {
                                values[entry].im = omega * weight;
                            }
                            return Ok(with(values));
                        }
                    }
                    for class in classes {
                        // A class no signal reaches has no transfer to
                        // refuse: an idt of a constant is fine at DC.
                        outputs.push(if class.reached {
                            class.transfer.response(frequency_hz)?
                        } else {
                            Phasor::new(0., 0.)
                        });
                    }
                    entries
                }
                Dynamics::Nested {
                    driven_integral,
                    transfers,
                    calls,
                    probe_factors,
                    inputs,
                    scaled_inputs,
                    feeds,
                    entries,
                } => {
                    if frequency_hz == 0. && *driven_integral {
                        return Err(Transfer::dc_integral_error());
                    }
                    responses.clear();
                    responses.resize(transfers.len(), None);
                    for ((&class, &input), feed) in calls.iter().zip(inputs).zip(feeds) {
                        let direct = if matches!(transfers[class], Transfer::Operand) {
                            ScaledValue::new(0.)
                        } else if scaled_inputs.is_empty() {
                            ScaledValue::new(input)
                        } else {
                            scaled_inputs[outputs.len()]
                        };
                        let total = Phasor::sum_scaled(direct, feed.iter().copied(), outputs)
                            .map_err(transfer_error)?;
                        // Evaluate only where a nonzero signal reaches it.
                        let output = if let Transfer::Product(op) = transfers[class] {
                            op.change(inputs, outputs, false)?
                        } else if total.is_zero() || matches!(transfers[class], Transfer::Operand) {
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
                            if input == 1. && feed.is_empty() && scaled_inputs.is_empty() {
                                response
                            } else {
                                response.multiply(total)
                            }
                        };
                        let output = match probe_factors.get(outputs.len()) {
                            Some(&factor) if factor != 1. => output.scaled(
                                rspice_veriloga_runtime::arithmetic::ScaledValue::new(factor),
                            ),
                            _ => output,
                        };
                        outputs.push(output);
                    }
                    entries
                }
            };
            for group in entries.chunk_by(|a, b| a.0 == b.0) {
                let entry = group[0].0;
                // A lone transfer into an otherwise empty entry can apply
                // its weight directly at the final rounding boundary.
                let (total, scale) = if scales.is_empty()
                    && let [(_, call, weight)] = group
                    && self.statics[entry] == 0.
                {
                    (outputs[*call], *weight)
                } else {
                    let total = Phasor::sum(
                        self.statics[entry],
                        group.iter().map(|&(_, call, weight)| (call, weight)),
                        outputs,
                    )
                    .map_err(transfer_error)?;
                    (total, scales.get(entry).copied().unwrap_or(1.))
                };
                let result = total.finish(scale);
                if scale != 0.
                    && ((result.re == 0. && !total.re.is_zero())
                        || (result.im == 0. && !total.im.is_zero()))
                    && self.dynamics.filtered(group)
                {
                    return Err(VmError::InvalidNumericResult(format!(
                        "small-signal filter component underflows f64 at {frequency_hz} Hz"
                    )));
                }
                values[entry] = result;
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
            Dynamics::Flat { classes, .. } => classes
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
        self.gains.with_values(frequency_hz, &[], |values| {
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
    scales: Vec<f64>,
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
        scales: Vec<f64>,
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
                    scale: injection.gain.re,
                    quadrature,
                });
            }
        }
        Ok(Self {
            gains: noise.gains,
            drives,
            scales,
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

    /// Add this stimulus to the sweep's unpublished RHS.
    pub fn add_to_rhs(&self, frequency_hz: f64, rhs: &mut [Complex64]) -> Result<(), VmError> {
        Self::add_sources_to_rhs(frequency_hz, rhs, std::iter::once(("", self)))
    }

    /// Accumulate coherent drives from the same or different instances.
    /// Keep each signed injection until its row can be rounded once. The
    /// buffer is reused on later points, including on parallel sweeps.
    /// Discard the unpublished RHS on failure.
    pub fn add_sources_to_rhs<'a>(
        frequency_hz: f64,
        rhs: &mut [Complex64],
        sources: impl IntoIterator<Item = (&'a str, &'a Self)>,
    ) -> Result<(), VmError> {
        Self::add_sources_with_currents_to_rhs(frequency_hz, rhs, sources, &[])
    }

    /// Include each signed native current injection (one-based row)
    /// before rounding a row shared with Verilog-A drives.
    pub fn add_sources_with_currents_to_rhs<'a>(
        frequency_hz: f64,
        rhs: &mut [Complex64],
        sources: impl IntoIterator<Item = (&'a str, &'a Self)>,
        currents: &[(usize, Complex64)],
    ) -> Result<(), VmError> {
        use rspice_veriloga_runtime::arithmetic::sum_products;
        std::thread_local! {
            static TERMS: std::cell::RefCell<Vec<(usize, Complex64)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        // A nested iterator may itself drive a second sweep.
        TERMS.with(|terms| {
            let mut local = Vec::new();
            let mut shared = terms.try_borrow_mut().ok();
            let terms = shared.as_deref_mut().unwrap_or(&mut local);
            terms.clear();
            if currents
                .iter()
                .any(|&(node, _)| node == 0 || node > rhs.len())
            {
                return Err(VmError::InvalidInstruction(
                    "AC current injection lies outside the solved system",
                ));
            }
            terms.extend_from_slice(currents);
            for (name, source) in sources {
                source
                    .visit(frequency_hz, |injection| {
                        if injection.node_pos != injection.node_neg {
                            for (node, gain) in [
                                (injection.node_pos, injection.gain),
                                (injection.node_neg, -injection.gain),
                            ] {
                                if node > rhs.len() {
                                    return Err(VmError::InvalidInstruction(
                                        "ac_stim injection lies outside the solved system",
                                    ));
                                }
                                if node != 0 {
                                    terms.push((node, gain));
                                }
                            }
                        }
                        Ok(())
                    })
                    .map_err(|error| {
                        if name.is_empty() {
                            error
                        } else {
                            VmError::InvalidRuntimeOperation(format!(
                                "Verilog-A device '{name}' could not drive its ac_stim: {error}"
                            ))
                        }
                    })?;
            }
            terms.sort_unstable_by_key(|&(node, _)| node);
            for group in terms.chunk_by(|a, b| a.0 == b.0) {
                let node = group[0].0;
                let row = &mut rhs[node - 1];
                let invalid = || {
                    VmError::InvalidNumericResult(format!(
                        "ac_stim RHS row {node} is non-finite at {frequency_hz} Hz"
                    ))
                };
                *row = match group {
                    [(_, only)] => *row + only,
                    [(_, a), (_, b)] if *row == Complex64::default() => a + b,
                    _ => {
                        let sum = |part: fn(Complex64) -> f64| {
                            let terms = std::iter::once((part(*row), 1.))
                                .chain(group.iter().map(|&(_, gain)| (part(gain), 1.)));
                            sum_products(terms).map_err(|_| invalid())
                        };
                        Complex64::new(sum(|v| v.re)?, sum(|v| v.im)?)
                    }
                };
                if !row.re.is_finite() || !row.im.is_finite() {
                    return Err(invalid());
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
        self.gains
            .with_values(frequency_hz, &self.scales, |values| {
                for drive in &self.drives {
                    let mut gain = drive
                        .entry
                        .map_or_else(|| Complex64::new(drive.scale, 0.0), |entry| values[entry]);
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

#[derive(Default)]
pub(crate) enum ProbeOrigin {
    /// The physical zero-cut measurement is a suitable reference.
    #[default]
    Physical,
    /// With all independent directions off, every tangent is zero.
    Zero,
    /// Physical directions are off but an independent term can remain.
    Isolated(Box<Run>),
}

/// What one seeded run returned: each entry's value and the cuts it met.
pub(crate) struct Run {
    pub(crate) entries: Vec<f64>,
    pub(crate) tape: SmallSignalTape,
    /// Baseline with physical directions off, when a direct term could
    /// mask a dynamic one even at the largest finite probe.
    pub(crate) probe_origin: ProbeOrigin,
    /// Some when the model has a separate physical seed for stacked gains.
    /// Holds proven direct terms or products needing extra range.
    pub(crate) scalable_inputs: Option<DirectProducts>,
}

pub(crate) enum DirectProducts {
    Inputs(Vec<DirectInput>),
    Flat(Vec<f64>),
    /// An unbranched path can leave the probe range between or after
    /// transfers, even when its total DC scale is one.
    Cascades(Vec<DirectCascade>),
}

pub(crate) struct DirectCascade {
    pub(crate) entry: usize,
    pub(crate) sites: Vec<usize>,
    pub(crate) gain: ScaledValue,
    pub(crate) sign: f64,
}

pub(crate) struct DirectInput {
    pub(crate) entry: usize,
    pub(crate) site: DirectSite,
    pub(crate) gain: ScaledValue,
}

impl Run {
    fn origin(&self) -> Option<&Self> {
        match &self.probe_origin {
            ProbeOrigin::Physical => Some(self),
            ProbeOrigin::Zero => None,
            ProbeOrigin::Isolated(run) => Some(run),
        }
    }

    pub(crate) fn is_finite(&self) -> bool {
        self.entries.iter().all(|value| value.is_finite())
            && self.tape.cuts.iter().all(|(_, input)| input.is_finite())
    }

    pub(crate) fn check_layout(&self, base: &Self) -> Result<(), VmError> {
        if self.tape.cuts.len() != base.tape.cuts.len()
            || self.entries.len() != base.entries.len()
            || self
                .tape
                .cuts
                .iter()
                .zip(&base.tape.cuts)
                .any(|(&(after, _), &(before, _))| !after.same_transfer(before))
        {
            return Err(VmError::InvalidRuntimeConfiguration(
                "the model evaluated different operators when only their outputs changed".into(),
            ));
        }
        Ok(())
    }

    // Dividing a small coefficient by a large probe now could round it
    // away before the rest of the frequency response is applied.
    fn needs_wide_gain(&self, base: Option<&Self>, scale: f64) -> bool {
        let tiny = f64::MIN_POSITIVE * scale;
        let loses_bits = |after: f64, before: f64| after != before && (after - before).abs() < tiny;
        self.entries
            .iter()
            .enumerate()
            .any(|(i, &a)| loses_bits(a, base.map_or(0., |b| b.entries[i])))
            || self
                .tape
                .cuts
                .iter()
                .enumerate()
                .any(|(i, a)| loses_bits(a.1, base.map_or(0., |b| b.tape.cuts[i].1)))
    }

    fn moves_input(&self, base: Option<&Self>) -> bool {
        self.tape
            .cuts
            .iter()
            .enumerate()
            .any(|(i, after)| after.1 != base.map_or(0., |b| b.tape.cuts[i].1))
    }
}

impl SmallSignalDynamics {
    // A path can disappear inside a unit feedthrough before a later gain
    // makes it significant. Probe near the top of binary64 with eight bits
    // of headroom. The class returns scaled *zero-run* inputs, so the scale
    // never compounds, even for deeply nested operators.
    const WIDE: f64 = f64::from_bits((1023 + 1016) << 52);

    /// Reuse proven direct coefficients for a shared transfer. Otherwise,
    /// a bank of independent charges needs both a range check on the
    /// physical slopes and a measurement of the output weights. Do both
    /// in one replay when all the slopes have the same sign. Require every
    /// input to scale exactly. Any lost bits, overflow or cancellation
    /// sends the row through the independent measurements below.
    fn flat_coefficients<'a>(
        base: &'a Run,
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
    ) -> Result<Option<std::borrow::Cow<'a, [f64]>>, VmError> {
        if let Some(DirectProducts::Flat(weights)) = &base.scalable_inputs {
            return Ok(Some(std::borrow::Cow::Borrowed(weights)));
        }
        if !base.tape.parallel_charges
            || !matches!(base.probe_origin, ProbeOrigin::Zero)
            || !matches!(&base.scalable_inputs, Some(DirectProducts::Inputs(v)) if v.is_empty())
            || base.entries.iter().any(|&v| v != 0.)
        {
            return Ok(None);
        }
        let cuts = &base.tape.cuts;
        let negative = cuts[0].1.is_sign_negative();
        if cuts
            .iter()
            .any(|&(_, x)| !x.is_normal() || x.is_sign_negative() != negative)
        {
            return Ok(None);
        }
        let Some(probe) = Self::probe(run, base, Seed::CheckCharges)? else {
            return Ok(None);
        };
        let exact = cuts
            .iter()
            .zip(&probe.tape.cuts)
            .all(|(&(site, x), &(other, y))| site == other && y == x * Self::WIDE);
        Ok(exact.then_some(std::borrow::Cow::Owned(probe.entries)))
    }

    /// Extract the direct coefficient of s. A nested ddt cannot feed a
    /// second ddt here, so this does not include an s^2 term.
    pub(crate) fn reactive(
        base: &Run,
        mut run: impl FnMut(Seed) -> Result<Run, VmError>,
        transfer: impl FnMut(Cut) -> Result<Transfer, VmError>,
    ) -> Result<Vec<(usize, f64)>, VmError> {
        // The operating point has been validated. Without a derivative
        // there is no direct s term and no need for any further probes.
        if !base
            .tape
            .cuts
            .iter()
            .any(|(cut, _)| matches!(cut, Cut::Derivative(_)))
        {
            return Ok(Vec::new());
        }
        if let Some(charges) = Self::flat_coefficients(base, &mut run)? {
            return Ok(Self::deltas(None, &charges, 1.).collect());
        }
        let mut inputs = Self::recover_inputs(base, &mut run)?;
        if base.tape.has_products || !inputs.is_empty() {
            let mut factors = Vec::new();
            let calls = Calls::measure_with_probes(base, run, transfer, Some(&mut factors))?;
            calls.restore_direct_inputs(base, &mut inputs);
            return calls.product_reactive(&factors, &inputs);
        }
        Ok(Self::probe_class(&mut run, base, Cut::Derivative(0), false)?.0)
    }

    /// The common case takes one compiled replay. In a sweep, keep the
    /// individual calls if they feed later operators or only their product
    /// with the frequency transfer is representable. The reactive API instead
    /// needs the direct coefficient itself, even for a nested transfer.
    fn probe_class(
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
        base: &Run,
        class: Cut,
        sweep: bool,
    ) -> Result<(EntryTerms, bool), VmError> {
        let cuts = &base.tape.cuts;
        let origin = base.origin();
        let driven = |&(cut, input): &(Cut, f64)| cut.same_transfer(class) && input != 0.0;
        if !cuts.iter().any(driven) {
            return Ok((Vec::new(), false));
        }
        if base.tape.parallel_charges {
            let seed = |absolute: bool| {
                Seed::Class(
                    cuts.iter()
                        .map(|&(_, x)| if absolute { x.abs() } else { x })
                        .collect(),
                )
            };
            if let Some(first) = Self::probe(run, base, seed(false))?
                && !first.moves_input(origin)
            {
                // Opposite terminal polarities can put both signs on the
                // tape. An absolute probe distinguishes different columns
                // from cancellation within one matrix entry.
                let positive = cuts.iter().any(|&(_, x)| x > 0.);
                let negative = cuts.iter().any(|&(_, x)| x < 0.);
                if !positive
                    || !negative
                    || Self::probe(run, base, seed(true))?.is_some_and(|abs| {
                        first
                            .entries
                            .iter()
                            .zip(abs.entries)
                            .all(|(&value, total)| value.abs() == total.abs())
                    })
                {
                    return Ok((Self::deltas(origin, &first.entries, 1.).collect(), false));
                }
            }
        }
        if !base.tape.summed_drives || cuts.iter().filter(|cut| driven(cut)).nth(2).is_none() {
            // With only one cut the call seed carries the full class
            // excitation inline. The driven check above proved membership.
            let seed = if let [(_, input)] = cuts.as_slice() {
                let value = input * Self::WIDE;
                value.is_finite().then_some(Seed::Call { index: 0, value })
            } else {
                let inputs: Box<[_]> = cuts
                    .iter()
                    .map(|&(cut, input)| {
                        if cut.same_transfer(class) {
                            input * Self::WIDE
                        } else {
                            0.0
                        }
                    })
                    .collect();
                inputs
                    .iter()
                    .all(|input| input.is_finite())
                    .then_some(Seed::Class(inputs))
            };
            if let Some(seed) = seed
                && let Some(probe) = Self::probe(run, base, seed)?
            {
                let mut keep_calls = probe.moves_input(origin);
                let terms: EntryTerms = Self::deltas(origin, &probe.entries, Self::WIDE)
                    .filter(|&(_, value)| {
                        keep_calls |= sweep && value.abs() < f64::MIN_POSITIVE;
                        value != 0.
                    })
                    .collect();
                if !terms.is_empty() || keep_calls {
                    return Ok((terms, keep_calls));
                }
            }
        }

        // A large response must not constrain the probe of an unrelated
        // smaller one. Isolate calls on overflow or cancellation and combine
        // their contributions before rounding the coefficient of each entry.
        let mut nested = false;
        let mut weights = Vec::new();
        for (index, cut) in cuts.iter().enumerate() {
            if !driven(cut) {
                continue;
            }
            let (probe, scale) = Self::probe_call(run, base, index, sweep)?;
            if sweep && (scale < 1. || probe.needs_wide_gain(origin, scale)) {
                return Ok((Vec::new(), true));
            }
            nested |= probe.moves_input(origin);
            for (entry, gain) in Self::deltas(origin, &probe.entries, scale) {
                weights.push((entry, gain, cut.1));
            }
        }
        weights.sort_unstable_by_key(|weight| weight.0);
        let mut terms = Vec::new();
        for group in weights.chunk_by(|a, b| a.0 == b.0) {
            use rspice_veriloga_runtime::arithmetic::{sum_products, sum_products_is_zero};
            let pairs = group.iter().map(|&(_, gain, input)| (gain, input));
            match sum_products(pairs.clone()) {
                Ok(value)
                    if sweep
                        && value.abs() < f64::MIN_POSITIVE
                        && !sum_products_is_zero(pairs).map_err(transfer_error)? =>
                {
                    return Ok((Vec::new(), true));
                }
                Err(ArithmeticError::Overflow { .. }) if sweep => return Ok((Vec::new(), true)),
                Err(error) => return Err(transfer_error(error)),
                Ok(value) if value != 0. => terms.push((group[0].0, value)),
                Ok(_) => {}
            }
        }
        Ok((terms, nested))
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
        if let Some(weights) = Self::flat_coefficients(base, &mut run)? {
            return Ok(Self(Dynamics::Flat {
                classes: vec![FlatClass {
                    transfer: transfer(cuts[0].0)?,
                    reached: cuts.iter().any(|&(_, x)| x != 0.),
                }],
                entries: Self::deltas(None, &weights, 1.)
                    .map(|(entry, value)| (entry, 0, value))
                    .collect(),
            }));
        }
        // A charge bank, or a single filter, has only one class.
        let first = cuts[0].0;
        let mut others: Vec<Cut> = Vec::new();
        for &(cut, _) in &cuts[1..] {
            if !first.same_transfer(cut) && !others.iter().any(|class| class.same_transfer(cut)) {
                others.push(cut);
            }
        }

        // Flat until a seeded run shows a cut's input moving.
        let mut flat = Vec::with_capacity(1 + others.len());
        let mut entries = Vec::new();
        let mut scaled_inputs = Self::recover_inputs(base, &mut run)?;
        let mut nested = base.tape.has_products || !scaled_inputs.is_empty();
        for class in std::iter::once(first).chain(others) {
            if nested {
                break;
            }
            let (terms, keep_calls) = Self::probe_class(&mut run, base, class, true)?;
            if keep_calls {
                nested = true;
                break;
            }
            let reached = cuts
                .iter()
                .any(|&(cut, input)| cut.same_transfer(class) && input != 0.0);
            let index = flat.len();
            entries.extend(
                terms
                    .into_iter()
                    .map(|(entry, weight)| (entry, index, weight)),
            );
            flat.push(FlatClass {
                transfer: transfer(class)?,
                reached,
            });
        }
        if !nested {
            entries.sort_unstable_by_key(|t| (t.0, t.1));
            return Ok(Self(Dynamics::Flat {
                classes: flat,
                entries,
            }));
        }

        let mut probe_factors = Vec::new();
        let mut calls = Calls::measure_with_probes(base, run, transfer, Some(&mut probe_factors))?;
        calls.restore_direct_inputs(base, &mut scaled_inputs);
        if base.tape.has_products && scaled_inputs.is_empty() {
            calls.trim_products(&mut probe_factors);
        }
        calls.entries.sort_unstable_by_key(|t| (t.0, t.1));
        Ok(Self(Dynamics::Nested {
            driven_integral: calls.driven_integral(&scaled_inputs),
            transfers: calls.transfers,
            calls: calls.cuts.iter().map(|&(_, class)| class).collect(),
            probe_factors,
            inputs: calls.inputs,
            scaled_inputs,
            feeds: calls.feeds,
            entries: calls.entries,
        }))
    }

    /// Whether every operator is a `ddt` of an input with no `s` in it, so
    /// the descriptor is `G + sC` with no states.
    pub(crate) fn is_capacitive(&self) -> bool {
        match &self.0 {
            Dynamics::Static => true,
            Dynamics::Flat { classes, .. } => classes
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
        if let Dynamics::Flat { entries, .. } = &self.0 {
            for &(entry, _, value) in entries {
                add(entry, Coefficient { g: 0.0, c: value });
            }
        }
        Some(finish(entries, Vec::new()))
    }

    /// A cut consumes a derivative, not its original factors. A chain of
    /// finite gains can round that derivative to zero or infinity before
    /// the operator brings it back into range. Replay just the solver
    /// directions, leaving the bias, authored scalar gains and G unchanged.
    fn recover_inputs(
        base: &Run,
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
    ) -> Result<Vec<ScaledValue>, VmError> {
        let cuts = &base.tape.cuts;
        let Some(products) = &base.scalable_inputs else {
            return Ok(Vec::new());
        };
        let products = match products {
            DirectProducts::Inputs(products) => products,
            DirectProducts::Flat(_) => return Ok(Vec::new()),
            DirectProducts::Cascades(paths) => {
                let mut inputs = Vec::new();
                for path in paths {
                    inputs.push(path.gain);
                    inputs.resize(inputs.len() + path.sites.len() - 1, ScaledValue::new(0.));
                }
                return Ok(inputs);
            }
        };
        if base.tape.has_products || cuts.is_empty() {
            return Ok(Vec::new());
        }
        let mut scaled: Vec<ScaledValue> = Vec::new();
        // A later gain can turn a rounded subnormal into an ordinary
        // number. Compare the whole chain at a second exponent even if
        // the cut itself looks normal. This path is compiled only for
        // stacked gains and never runs in the frequency sweep.
        let overflowed = cuts.iter().any(|(_, x)| !x.is_finite());
        for scale in [Self::WIDE, 1. / Self::WIDE] {
            let shrink = scale < 1.;
            if shrink && !overflowed {
                break;
            }
            let probe = match run(Seed::Physical(scale)) {
                Err(VmError::InvalidNumericResult(_)) => continue,
                result => result?,
            };
            probe.check_layout(base)?;
            // Other directions can overflow during this probe. A probe with
            // a smaller exponent can itself lose bits to underflow, so only
            // use it to recover an otherwise unrepresentable input.
            for (i, (&(_, input), &(_, measured))) in cuts.iter().zip(&probe.tape.cuts).enumerate()
            {
                if input.is_finite() == shrink
                    || !measured.is_finite()
                    || measured == 0.
                    || measured == input * scale
                {
                    continue;
                }
                if scaled.is_empty() {
                    scaled.extend(cuts.iter().map(|&(_, x)| ScaledValue::new(x)));
                }
                scaled[i] = ScaledValue::new(measured).multiply(ScaledValue::new(1. / scale));
            }
        }
        if !products.is_empty() && scaled.is_empty() {
            scaled.extend(cuts.iter().map(|&(_, x)| ScaledValue::new(x)));
        }
        Ok(scaled)
    }

    /// A call probe drives one output independently of its input. Back off
    /// only this call on overflow. A frequency sweep can carry even a gain
    /// larger than binary64 until it has seen the transfer at that frequency.
    fn probe_call(
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
        base: &Run,
        index: usize,
        sweep: bool,
    ) -> Result<(Run, f64), VmError> {
        for exponent in [
            1016_i32, 960, 768, 512, 256, 64, 0, -16, -64, -256, -512, -768, -1022,
        ] {
            if !sweep && exponent < 0 {
                break;
            }
            let value = f64::from_bits(((1023 + exponent) as u64) << 52);
            if let Some(probe) = Self::probe(run, base, Seed::Call { index, value })? {
                return Ok((probe, value));
            }
        }
        Err(VmError::InvalidNumericResult(
            "a small-signal operator term is not representable".into(),
        ))
    }

    /// Return None on numerical overflow. Structural errors are final.
    fn probe(
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
        base: &Run,
        seed: Seed,
    ) -> Result<Option<Run>, VmError> {
        let seeded = match run(seed) {
            Err(VmError::InvalidNumericResult(_)) => return Ok(None),
            result => result?,
        };
        seeded.check_layout(base)?;
        Ok(seeded.is_finite().then_some(seeded))
    }

    fn difference(before: f64, after: f64, scale: f64) -> f64 {
        let change = after - before;
        if change.is_finite() {
            change / scale
        } else {
            after / scale - before / scale
        }
    }

    fn deltas<'a>(
        base: Option<&'a Run>,
        seeded: &'a [f64],
        scale: f64,
    ) -> impl Iterator<Item = (usize, f64)> + 'a {
        seeded
            .iter()
            .enumerate()
            .filter_map(move |(entry, &after)| {
                let before = base.map_or(0., |run| run.entries[entry]);
                (before != after).then(|| (entry, Self::difference(before, after, scale)))
            })
    }
}

/// A measurement with every cut as its own call: what a descriptor realizes.
#[derive(Default)]
pub(crate) struct Calls {
    transfers: Vec<Transfer>,
    /// Scalar gains moved across a site must be factored back out before
    /// different outputs can share one descriptor state.
    rescaled_paths: bool,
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

impl Calls {
    /// Follow direct inputs and measured, nonzero edges before applying
    /// any frequency response. An undriven ddt is different from one whose
    /// input is nonzero and whose response vanishes only at DC.
    fn driven_integral(&self, scaled_inputs: &[ScaledValue]) -> bool {
        if !self
            .transfers
            .iter()
            .any(|t| matches!(t, Transfer::Integral))
        {
            return false;
        }
        let mut driven = Vec::with_capacity(self.cuts.len());
        for (i, &(cut, _)) in self.cuts.iter().enumerate() {
            let incoming = || {
                self.feeds[i]
                    .iter()
                    .any(|&(j, gain)| gain != 0. && driven[j])
            };
            let signal = match cut {
                Cut::Operand => incoming(),
                Cut::Product(op) => op.is_driven(i, &self.inputs, |j| driven[j]),
                _ => {
                    scaled_inputs
                        .get(i)
                        .map_or(self.inputs[i] != 0., |v| !v.is_zero())
                        || incoming()
                }
            };
            if signal && matches!(cut, Cut::Integral(_)) {
                return true;
            }
            driven.push(signal);
        }
        false
    }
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

/// Cascading a transfer with itself needs another copy of its states.
/// The original site still identifies the filter or integral at bias.
type StateSite = (Site, usize);

#[derive(Clone, Default)]
struct Reach {
    columns: Vec<DescriptorIndex>,
    copy: usize,
}

/// Enter `input`, a value of the columns `reach`, as the input of `site`.
fn connect<'a>(
    sites: &'a mut BTreeMap<StateSite, SiteInput>,
    site: StateSite,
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
    ) -> Result<(SmallSignalDescriptor, Vec<PzOperator>), VmError> {
        let mut operators = BTreeMap::new();
        let mut widths = self.zi_timing.iter();
        for (index, &(cut, class)) in self.cuts.iter().enumerate() {
            if matches!(cut, Cut::Operand | Cut::Product(_)) {
                continue;
            }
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
        if self.rescaled_paths || self.has_products() {
            let (calls, copies) = self.product_chains(&place)?;
            calls.realize_linear(statics, place, fixed, method, &copies)
        } else {
            self.realize_linear(statics, place, fixed, method, &[])
        }
    }

    fn realize_linear(
        &self,
        statics: &[f64],
        place: impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
        method: Option<PzMethod>,
        copies: &[usize],
    ) -> Result<SmallSignalDescriptor, VmError> {
        // The columns each call's output reaches, directly or through later
        // calls; a call's own column is among them.
        let mut reach = vec![Reach::default(); self.cuts.len()];
        for (call, &copy) in reach.iter_mut().zip(copies) {
            call.copy = copy;
        }
        let insert = |columns: &mut Vec<DescriptorIndex>, column| {
            if let Err(at) = columns.binary_search(&column) {
                columns.insert(at, column);
            }
        };
        for &(entry, call, value) in &self.entries {
            if value != 0.0
                && let Some(place) = place(entry)
            {
                insert(&mut reach[call].columns, place.col);
            }
        }
        for later in (0..self.cuts.len()).rev() {
            for &(earlier, weight) in &self.feeds[later] {
                if weight != 0.0 {
                    for column in reach[later].columns.clone() {
                        insert(&mut reach[earlier].columns, column);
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
        reach: &[Reach],
        statics: &[f64],
        place: &impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
        ddt_cuts: &BTreeSet<StateSite>,
        method: Option<PzMethod>,
    ) -> Result<Result<SmallSignalDescriptor, StateSite>, VmError> {
        // The sites that cut, in a fixed order, so every backend numbers the
        // states alike whatever order its compiled code met them in.
        let mut sites = BTreeMap::new();
        for (&(cut, class), reach) in self.cuts.iter().zip(reach) {
            if reach.columns.is_empty() {
                continue;
            }
            let copy = reach.copy;
            let site = match cut {
                Cut::Derivative(slot) if ddt_cuts.contains(&(Site::Ddt(slot), copy)) => {
                    Site::Ddt(slot)
                }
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
            sites.insert((site, copy), SiteInput::default());
        }
        let mut states = Vec::new();
        let mut dynamics = Vec::new();
        for (&(site, _), input) in &mut sites {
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
            if reach[call].columns.is_empty() {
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
            let copy = reach[call].copy;
            let reach = &reach[call].columns;
            let output = match cut {
                Cut::Derivative(slot) if !ddt_cuts.contains(&(Site::Ddt(slot), copy)) => {
                    if input.carries_s() {
                        return Ok(Err((Site::Ddt(slot), copy)));
                    }
                    input.times_s()
                }
                Cut::Derivative(slot) => {
                    let state =
                        connect(&mut sites, (Site::Ddt(slot), copy), &input, reach)?.rows[0].0;
                    Form::state(state, Coefficient { g: 0.0, c: 1.0 })
                }
                Cut::Integral(Some(slot)) => {
                    let state =
                        connect(&mut sites, (Site::Idt(slot), copy), &input, reach)?.rows[0].0;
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
                        let rows =
                            &connect(&mut sites, (Site::Laplace(filter), copy), &input, reach)?
                                .rows;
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
                    let first =
                        connect(&mut sites, (Site::Zi(filter), copy), &input, reach)?.rows[0].0;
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
                        let state = connect(&mut sites, (site, copy), &input, reach)?.rows[0].0;
                        Form::state(state, Coefficient { g: 2.0, c: 0.0 }).plus(&input.scaled(-1.0))
                    }
                }
                Cut::Operand | Cut::Product(_) => {
                    unreachable!("products lowered before realization")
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
        // Columns of one chain share its output. Separate chains may also
        // read the same prefix state, with different output coefficients.
        let mut terms: BTreeMap<
            ((usize, usize, u64), usize),
            (DescriptorIndex, BTreeMap<usize, Coefficient>),
        > = BTreeMap::new();
        for &(entry, call, value) in &self.entries {
            let Some(place) = place(entry) else {
                continue;
            };
            let output = &outputs[call];
            add(place.row, place.col, output.scalar.scaled(value));
            let (_, states) = terms
                .entry((place.key, reach[call].copy))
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
    /// Measure individual calls, skipping products with no changing term.
    pub(crate) fn measure(
        base: &Run,
        mut run: impl FnMut(Seed) -> Result<Run, VmError>,
        transfer: impl FnMut(Cut) -> Result<Transfer, VmError>,
    ) -> Result<Self, VmError> {
        let mut inputs = SmallSignalDynamics::recover_inputs(base, &mut run)?;
        let mut calls = Self::measure_with_probes(base, run, transfer, None)?;
        calls.restore_direct_inputs(base, &mut inputs);
        for (input, scaled) in calls.inputs.iter_mut().zip(inputs) {
            // Descriptor coefficients have no separate exponent. Never
            // silently disconnect a nonzero input to a descriptor state.
            *input = scaled.multiply_binary64(1.);
            if !input.is_finite() || (*input == 0. && !scaled.is_zero()) {
                return Err(VmError::InvalidNumericResult(
                    "operator input outside the descriptor coefficient range".into(),
                ));
            }
        }
        Ok(calls)
    }

    /// Identify a call by its state slot and a matrix entry it drives.
    /// Follow edges backwards so this also works for nested operators.
    /// A direct physical input cannot itself depend on an earlier call.
    fn restore_direct_inputs(&self, base: &Run, inputs: &mut [ScaledValue]) {
        let Some(DirectProducts::Inputs(products)) = &base.scalable_inputs else {
            return;
        };
        if products.is_empty() || inputs.is_empty() {
            return;
        }
        let mut destinations = vec![None; self.cuts.len()];
        for &(entry, call, _) in &self.entries {
            destinations[call] = Some(entry);
        }
        for (i, feeds) in self.feeds.iter().enumerate().rev() {
            let Some(entry) = destinations[i] else {
                continue;
            };
            if feeds.is_empty() && !self.inputs[i].is_normal() {
                let start = products.partition_point(|p| p.entry < entry);
                let mut matched = products[start..]
                    .iter()
                    .take_while(|p| p.entry == entry)
                    .filter(|p| Some(p.site) == self.cuts[i].0.site());
                if let Some(product) = matched.next()
                    && matched.next().is_none()
                {
                    inputs[i] = product.gain;
                }
            }
            for &(earlier, _) in feeds {
                destinations[earlier] = Some(entry);
            }
        }
    }

    fn measure_with_probes(
        base: &Run,
        mut run: impl FnMut(Seed) -> Result<Run, VmError>,
        mut transfer: impl FnMut(Cut) -> Result<Transfer, VmError>,
        mut probe_factors: Option<&mut Vec<f64>>,
    ) -> Result<Self, VmError> {
        let cuts = &base.tape.cuts;
        let origin = base.origin();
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
        if let Some(DirectProducts::Cascades(paths)) = &base.scalable_inputs {
            // All scalar gains on one linear cascade commute with its
            // transfers. Carry them together on its first input and keep
            // unit feeds. Even the largest finite probe can otherwise
            // vanish on the way to the next site.
            let mut result = Self {
                transfers,
                rescaled_paths: true,
                ..Self::default()
            };
            for path in paths {
                for (step, &source) in path.sites.iter().enumerate() {
                    let index = result.cuts.len();
                    let (site, class) = calls[source];
                    if let Cut::Zi(_) = site
                        && let Some(&(_, width, direct)) =
                            base.tape.zi_timing.iter().find(|&&(i, _, _)| i == source)
                    {
                        result.zi_timing.push((index, width, direct));
                    }
                    result.cuts.push((site, class));
                    result.inputs.push(0.);
                    result.feeds.push(if step == 0 {
                        Vec::new()
                    } else {
                        vec![(index - 1, 1.)]
                    });
                }
                result
                    .entries
                    .push((path.entry, result.cuts.len() - 1, path.sign));
            }
            return Ok(result);
        }
        let inputs = cuts.iter().map(|&(_, input)| input).collect::<Vec<_>>();
        let mut feeds = vec![Vec::new(); cuts.len()];
        let mut entries = Vec::new();
        for index in 0..cuts.len() {
            match cuts[index].0 {
                Cut::Operand => continue,
                // With product cuts, recover_inputs cannot add a separately
                // scaled input. A ddt of zero without an incoming edge
                // therefore stays zero throughout the frequency sweep.
                Cut::Derivative(_)
                    if base.tape.has_products
                        && probe_factors.is_some()
                        && inputs[index] == 0.
                        && feeds[index].is_empty() =>
                {
                    continue;
                }
                // The zero run already includes the constant product. Feeds
                // only point forward, so all incoming operand edges are known
                // here. A product with no changing term needs no model replay.
                Cut::Product(op) if !op.is_driven(index, &inputs, |j| !feeds[j].is_empty()) => {
                    continue;
                }
                _ => {}
            }
            let (seeded, mut scale) =
                SmallSignalDynamics::probe_call(&mut run, base, index, probe_factors.is_some())?;
            if let Some(factors) = probe_factors.as_mut()
                && (scale < 1. || seeded.needs_wide_gain(origin, scale))
            {
                // Keep the measured differences on all outgoing edges and
                // undo their common scale just once at this call's output.
                factors.resize(cuts.len(), 1.);
                factors[index] = 1. / scale;
                scale = 1.;
            }
            for (later, &(_, after)) in seeded.tape.cuts.iter().enumerate() {
                let before = origin.map_or(0., |run| run.tape.cuts[later].1);
                if after == before {
                    continue;
                }
                if later <= index {
                    return Err(VmError::InvalidRuntimeConfiguration(
                        "a small-signal operator input depends on a later operator output".into(),
                    ));
                }
                feeds[later].push((index, SmallSignalDynamics::difference(before, after, scale)));
            }
            for (entry, value) in SmallSignalDynamics::deltas(origin, &seeded.entries, scale)
                .filter(|(_, v)| *v != 0.)
            {
                entries.push((entry, index, value));
            }
        }
        Ok(Self {
            transfers,
            cuts: calls,
            zi_timing: base.tape.zi_timing.clone(),
            circular: base.tape.circular.clone(),
            rescaled_paths: false,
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
/// A sweep asks once per frequency point and reuses the first measurement.
/// Concurrent cold requests may measure independently. Callbacks are free to
/// use the cache themselves, including at another operating point.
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
        let lock = || {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let matches = |cached: &&CachedModels<T>| {
            cached.analysis == analysis
                && cached.revision == revision
                && cached.time == time.to_bits()
                && cached.point.len() == point.len()
                && cached
                    .point
                    .iter()
                    .zip(point)
                    .all(|(&kept, value)| kept == value.to_bits())
        };
        if let Some(cached) = lock().as_ref().filter(matches) {
            return Ok(cached.models.clone());
        }
        // Measurement may re-enter this cache. Preserve the last good entry
        // on failure and check for a completed request before publishing.
        let models: std::sync::Arc<[T]> = measure()?.into();
        let mut kept = lock();
        if let Some(cached) = kept.as_ref().filter(matches) {
            return Ok(cached.models.clone());
        }
        let previous = kept.replace(CachedModels {
            analysis,
            revision,
            time: time.to_bits(),
            point: point.iter().map(|value| value.to_bits()).collect(),
            models: models.clone(),
        });
        // A model's destructor may itself call back into the host.
        drop(kept);
        drop(previous);
        Ok(models)
    }
}
