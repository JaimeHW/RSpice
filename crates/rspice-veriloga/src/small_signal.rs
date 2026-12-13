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

use crate::laplace::StateSpaceFilter;
use crate::vm::VmError;
use crate::zfilter::ZiFilter;
use num_complex::Complex64;
use rspice_veriloga_runtime::arithmetic::IdtModOrigin;

/// The frequency-dependent action of one cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Cut {
    /// `ddt`: `jω`.
    Derivative,
    /// `idt`, the input of `idtmod`, and the integral's companion factor:
    /// `1/(jω)`.
    Integral,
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
            (Self::Derivative, Self::Derivative) | (Self::Integral, Self::Integral) => true,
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
#[derive(Clone, Copy, Debug)]
pub(crate) enum Seed {
    /// Every cut returns zero: the static linearization.
    Zero,
    /// Every cut with the transfer of `class` returns `scale` times its input;
    /// every other cut returns zero.
    Class { class: Cut, scale: f64 },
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
    origins: Vec<(usize, IdtModOrigin)>,
}

impl SmallSignalTape {
    pub(crate) fn new(seed: Seed, capacity: usize) -> Self {
        Self {
            seed,
            cuts: Vec::with_capacity(capacity),
            error: None,
            origins: Vec::new(),
        }
    }

    /// Keep the branch origin the `idtmod` in `slot` evaluated.
    pub(crate) fn record_origin(&mut self, slot: usize, origin: &IdtModOrigin) {
        match self.origins.iter_mut().find(|(kept, _)| *kept == slot) {
            Some((_, kept)) => kept.clone_from(origin),
            None => self.origins.push((slot, origin.clone())),
        }
    }

    /// The branch origin the `idtmod` in `slot` evaluated this run.
    pub(crate) fn origin(&self, slot: usize) -> Option<&IdtModOrigin> {
        self.origins
            .iter()
            .find(|(kept, _)| *kept == slot)
            .map(|(_, origin)| origin)
    }

    /// Record a cut and return its seeded output.
    #[inline]
    pub(crate) fn cut(&mut self, cut: Cut, input: f64) -> f64 {
        let index = self.cuts.len();
        self.cuts.push((cut, input));
        match self.seed {
            Seed::Zero => 0.0,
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
                let phase = -omega * delay;
                if !phase.is_finite() {
                    return Err(VmError::InvalidNumericResult(format!(
                        "absdelay phase overflows at {frequency_hz} Hz and delay {delay}"
                    )));
                }
                Ok(Complex64::from_polar(1.0, phase))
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
        classes: Vec<(Transfer, Vec<(usize, f64)>)>,
    },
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
    ) -> Self {
        Self {
            positions,
            statics,
            dynamics: dynamics.0,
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
        SCRATCH.with_borrow_mut(|scratch| {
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
                    for (transfer, terms) in classes {
                        // A class no entry depends on has no transfer to
                        // refuse: an `idt` of a constant is fine at DC.
                        if terms.is_empty() {
                            continue;
                        }
                        let response = transfer.response(frequency_hz)?;
                        for &(entry, value) in terms {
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
            if let Some(entry) = values
                .iter()
                .position(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(VmError::InvalidNumericResult(format!(
                    "small-signal admittance entry {entry} is non-finite at {frequency_hz} Hz"
                )));
            }
            for (&(row, col), value) in self.positions.iter().zip(values.iter()) {
                add(row, col, value.re, value.im);
            }
            Ok(())
        })
    }
}

/// The dynamic part of a linearization, as the extraction measured it.
pub(crate) struct SmallSignalDynamics(Dynamics);

/// What one seeded run returned: each entry's value and the cuts it met.
pub(crate) struct Run {
    pub(crate) entries: Vec<f64>,
    pub(crate) tape: SmallSignalTape,
}

/// The power-of-two seed every measurement uses. Scaling by it is exact, and
/// it lifts an operator's term far above the static value it is added to, so
/// the subtraction that recovers the term loses nothing that matters to the
/// admittance below about 10^19 rad/s.
pub(crate) const SEED: f64 = 18_446_744_073_709_551_616.0;

impl SmallSignalDynamics {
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
        for &class in &classes {
            let (seeded, scale) =
                Self::seeded_run(&mut run, base, |scale| Seed::Class { class, scale })?;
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
            let terms = Self::differences(&base.entries, &seeded.entries, scale);
            flat.push((transfer(class)?, terms));
        }
        if !nested {
            return Ok(Self(Dynamics::Flat { classes: flat }));
        }

        let mut transfers = Vec::with_capacity(classes.len());
        for &class in &classes {
            transfers.push(transfer(class)?);
        }
        let calls = cuts
            .iter()
            .map(|&(cut, _)| {
                classes
                    .iter()
                    .position(|class| class.same_transfer(cut))
                    .expect("every cut has a class")
            })
            .collect::<Vec<_>>();
        let inputs = cuts.iter().map(|&(_, input)| input).collect::<Vec<_>>();
        let mut feeds = vec![Vec::new(); cuts.len()];
        let mut entries = Vec::new();
        for index in 0..cuts.len() {
            let (seeded, scale) =
                Self::seeded_run(&mut run, base, |value| Seed::Call { index, value })?;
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
            for (entry, value) in Self::differences(&base.entries, &seeded.entries, scale) {
                entries.push((entry, index, value));
            }
        }
        Ok(Self(Dynamics::Nested {
            transfers,
            calls,
            inputs,
            feeds,
            entries,
        }))
    }

    /// One seeded run, checked against the zero-seed run's structure; an
    /// overflow at [`SEED`] repeats the run at unit scale.
    fn seeded_run(
        run: &mut impl FnMut(Seed) -> Result<Run, VmError>,
        base: &Run,
        seed: impl Fn(f64) -> Seed,
    ) -> Result<(Run, f64), VmError> {
        let mut last = None;
        for scale in [SEED, 1.0] {
            let seeded = run(seed(scale))?;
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
            last = Some(seeded);
        }
        drop(last);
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

/// Linearizations kept for the operating point they were measured at.
///
/// A sweep asks once per frequency point and only its first ask measures.
/// The owner forgets them ([`Self::forget`]) whenever an instance they were
/// measured from changes, or names that change in `revision`; a copy starts
/// empty.
#[derive(Default)]
pub struct SmallSignalCache(std::sync::Mutex<Option<CachedModels>>);

struct CachedModels {
    analysis: u8,
    revision: u64,
    time: u64,
    point: Vec<u64>,
    models: std::sync::Arc<[SmallSignalModel]>,
}

impl Clone for SmallSignalCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for SmallSignalCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SmallSignalCache")
    }
}

impl SmallSignalCache {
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
        measure: impl FnOnce() -> Result<Vec<SmallSignalModel>, E>,
    ) -> Result<std::sync::Arc<[SmallSignalModel]>, E> {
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
        let models: std::sync::Arc<[SmallSignalModel]> = measure()?.into();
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
