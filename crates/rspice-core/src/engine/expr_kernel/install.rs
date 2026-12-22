//! Installing compiled kernels on a circuit's behavioural expressions.
//!
//! Every expression is lowered; the shapes no earlier build compiled are
//! compiled together into one executable image, and each expression gets its
//! shape bound to its own literals. Compiled shapes stay in a process-wide
//! cache within the shared cache budget, so a `.step` point, a Monte Carlo
//! trial or a rerun of the same deck compiles nothing.

use super::bound::{Binding, BoundKey};
use super::instance::{CompiledShape, InstalledKernel};
use super::lower::{Derivatives, Entries, Entry, Layout, Lowered, Unsupported, lower, lower_with};
use super::{Kernels, compile_kernels};
use crate::SimulationError;
use crate::analysis::error::UnsupportedCapabilityError;
use crate::circuit::CircuitData;
use crate::config::ExpressionDialect;
use crate::device::behavioral::{BehavioralSources, KernelPrograms};
use crate::device::{BehavioralCurrentSource, GenericSwitch, SolutionDependentCapacitor};
use crate::engine::Engine;
use crate::expr::{CompiledExpr, ExprKernelRef, LogarithmDomain};
use crate::resource::{BoundedCache, estimated_cache_entry_bytes};
use rspice_veriloga::spice_kernel::{JitError, Kernel};
use rustc_hash::FxHashMap;
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

/// A shape: its kernels' operations, by [`Entry`], and the layout they
/// share.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ShapeKey {
    kernels: [Option<Box<[u64]>>; Entry::ALL.len()],
    layout: Layout,
}

impl ShapeKey {
    fn of(lowered: &Lowered) -> Self {
        Self {
            kernels: lowered
                .kernels
                .each_ref()
                .map(|kernel| kernel.as_ref().map(|kernel| kernel.shape().into())),
            layout: lowered.layout,
        }
    }

    /// How many words of operations the key holds.
    fn words(&self) -> usize {
        self.kernels
            .iter()
            .flatten()
            .map(|kernel| kernel.len())
            .sum()
    }
}

/// Every compiled shape the shared cache budget keeps, oldest first out.
static SHAPES: LazyLock<Mutex<BoundedCache<ShapeKey, Arc<CompiledShape>>>> =
    LazyLock::new(Default::default);

/// A shape compiled on its first call, while it compiles.
type Compiling = Arc<OnceLock<Option<Arc<CompiledShape>>>>;

/// The shapes compiling on their first call: a caller that finds its shape
/// here waits for that compile, so a shape compiles once however many
/// workers ask for it at once.
static COMPILING: LazyLock<Mutex<FxHashMap<ShapeKey, Compiling>>> = LazyLock::new(Default::default);

/// How many times each shape compiled on its first call, for the tests to
/// see that workers asking at once share one compile.
#[cfg(test)]
static COMPILES: LazyLock<Mutex<FxHashMap<ShapeKey, usize>>> = LazyLock::new(Default::default);

/// `mutex`'s guard, even after a holder panicked: no value these locks
/// guard is ever left half written.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(true) };
    /// The owner and entries of every site this thread installed a kernel
    /// on, for the tests to see that each owner gets its kernels.
    #[cfg(test)]
    static INSTALLED: std::cell::RefCell<Vec<(&'static str, Entries)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The owner and entries of every site this thread installed a kernel on
/// since the last call.
#[cfg(test)]
pub(super) fn take_installed() -> Vec<(&'static str, Entries)> {
    INSTALLED.with(|installed| std::mem::take(&mut *installed.borrow_mut()))
}

/// Whether circuits built on this thread get compiled kernels. On by
/// default; a test turns it off to compare a deck's results with and without
/// them in one process.
#[doc(hidden)]
pub fn set_behavioral_kernels(enabled: bool) {
    ENABLED.with(|cell| cell.set(enabled));
}

/// The shared cache budget of the latest circuit build, which kernels of the
/// programs an analysis specializes for itself keep within.
static ANALYSIS_CACHE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Have every program an analysis specializes for itself, such as a source
/// expression with its constants folded for breakpoint scheduling, get a
/// kernel for its value on this host, as the circuit's own programs do.
pub(super) fn register_analysis_kernels(cache_bytes: usize) {
    if !super::kernels_available() {
        return;
    }
    ANALYSIS_CACHE_BYTES.store(cache_bytes, Ordering::Relaxed);
    crate::expr::register_value_kernel_installer(install_analysis_kernel);
}

/// Install on `program`, which holds its source tree, a kernel for its value
/// in `dialect` and `domain`, when circuits built on this thread get kernels
/// and the program compiles.
fn install_analysis_kernel(
    program: &mut CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
) {
    if !ENABLED.with(Cell::get) {
        return;
    }
    let cache_bytes = ANALYSIS_CACHE_BYTES.load(Ordering::Relaxed);
    if let Some(kernel) = compile_alone(
        program,
        dialect,
        domain,
        cache_bytes,
        Entry::Value,
        "Analysis expression",
        Derivatives::Ordinary,
    ) {
        program.install_kernel(kernel);
    }
}

/// A program a kernel is installed on, as its owner holds it.
pub(super) enum Program<'a> {
    Shared(&'a mut Arc<CompiledExpr>),
    Owned(&'a mut CompiledExpr),
}

impl Program<'_> {
    fn get(&self) -> &CompiledExpr {
        match self {
            Self::Shared(program) => program,
            Self::Owned(program) => program,
        }
    }

    fn install(&mut self, kernel: ExprKernelRef) {
        match self {
            Self::Shared(program) => Arc::make_mut(program).install_kernel(kernel),
            Self::Owned(program) => program.install_kernel(kernel),
        }
    }
}

impl<'a> From<&'a mut Arc<CompiledExpr>> for Program<'a> {
    fn from(program: &'a mut Arc<CompiledExpr>) -> Self {
        Self::Shared(program)
    }
}

impl<'a> From<&'a mut CompiledExpr> for Program<'a> {
    fn from(program: &'a mut CompiledExpr) -> Self {
        Self::Owned(program)
    }
}

/// One expression to install a kernel on, the context its evaluators run
/// in, and the kernels its owner calls.
pub(super) struct Site<'a> {
    /// What owns the expression, as a refusal names it, such as
    /// "Capacitor".
    pub(super) owner: &'static str,
    pub(super) name: &'a str,
    pub(super) program: Program<'a>,
    pub(super) dialect: ExpressionDialect,
    pub(super) domain: LogarithmDomain,
    pub(super) entries: Entries,
}

impl<'a> Site<'a> {
    /// The sites of an owner's programs: its own, whose kernels `entries`
    /// names, then its integrals' equations, which its solves differentiate
    /// along a direction.
    fn of<P>(
        owner: &'static str,
        entries: Entries,
        programs: KernelPrograms<'a, P>,
        sites: &mut Vec<Self>,
    ) where
        &'a mut P: Into<Program<'a>>,
    {
        let KernelPrograms {
            name,
            dialect,
            domain,
            program,
            equations,
        } = programs;
        sites.push(Self {
            owner,
            name,
            program: program.into(),
            dialect,
            domain,
            entries,
        });
        sites.extend(equations.into_iter().map(|program| Self {
            owner,
            name,
            program: program.into(),
            dialect,
            domain,
            entries: Entries::DIRECTION,
        }));
    }
}

/// Sites a worker must have to repay handing it work: lowering and compiling
/// one site's two kernels takes about 60 µs, and waking a worker of a running
/// pool and joining it again up to about half a millisecond on a busy machine.
#[cfg(feature = "parallel")]
const SITES_PER_WORKER: usize = 16;

/// Sites that repay starting the engine's pool when nothing has started it
/// yet. Starting a pool of every hardware thread and running its first work
/// costs one to three milliseconds, the serial cost of 20 to 50 sites, and
/// the pool can save at most the work it shares; so a circuit with fewer
/// sites than four times that compiles them on the calling thread.
#[cfg(feature = "parallel")]
const SITES_TO_START_POOL: usize = 128;

impl Engine {
    /// Lower and compile every behavioural expression `circuit`'s solves
    /// evaluate, and install each kernel on its program: the behavioural
    /// sources, the capacitances that read the solution, the switch
    /// controls, and the equations of their integrals. An expression the
    /// lowering has no kernel for is refused, naming its owner.
    pub(in crate::engine) fn install_behavioral_kernels(
        &self,
        circuit: &mut CircuitData,
    ) -> Result<(), SimulationError> {
        register_analysis_kernels(self.config.resource_limits.max_shared_cache_bytes);
        self.install_expression_kernels(
            &mut circuit.behavioral_sources,
            circuit.capacitors.value_expressions.iter_mut().flatten(),
            &mut circuit.generic_switches,
        )
    }

    /// [`Self::install_behavioral_kernels`] over the owners given, skipping
    /// every program that has its kernel already.
    pub(in crate::engine) fn install_expression_kernels<'a>(
        &self,
        sources: &'a mut BehavioralSources,
        capacitors: impl IntoIterator<Item = &'a mut SolutionDependentCapacitor>,
        switches: impl IntoIterator<Item = &'a mut GenericSwitch>,
    ) -> Result<(), SimulationError> {
        let mut sites = Vec::new();
        for source in &mut sources.voltage_sources {
            Site::of(
                "Behavioural source",
                Entries::BEHAVIORAL_SOURCE,
                source.kernel_programs(),
                &mut sites,
            );
        }
        for source in &mut sources.current_sources {
            Site::of(
                "Behavioural source",
                Entries::BEHAVIORAL_SOURCE,
                source.kernel_programs(),
                &mut sites,
            );
        }
        for capacitor in capacitors {
            Site::of(
                "Capacitor",
                Entries::SOURCE,
                capacitor.kernel_programs(),
                &mut sites,
            );
        }
        for switch in switches {
            Site::of(
                "Switch",
                Entries::SOURCE,
                switch.kernel_programs(),
                &mut sites,
            );
        }
        self.install_kernels(sites)
    }

    /// Lower and compile `conductances`, which AC and noise read of the
    /// resistors whose value is an expression, each for its value alone or
    /// for its partials too, and install each kernel on its program. An
    /// analysis that reads them calls this when it starts, for a circuit
    /// build leaves them to it.
    pub(in crate::engine) fn install_conductance_kernels<'a>(
        &self,
        conductances: impl IntoIterator<Item = (&'a mut BehavioralCurrentSource, bool)>,
    ) -> Result<(), SimulationError> {
        let mut sites = Vec::new();
        for (conductance, partials) in conductances {
            Site::of(
                "Resistor",
                if partials {
                    Entries::SOURCE
                } else {
                    Entries::VALUE
                },
                conductance.kernel_programs(),
                &mut sites,
            );
        }
        self.install_kernels(sites)
    }

    /// Lower and compile `programs`, the expressions `owner` `name`
    /// evaluates for their values alone, in `dialect` and `domain`, and
    /// install each kernel on its program.
    pub(in crate::engine) fn install_value_kernels<'a>(
        &self,
        owner: &'static str,
        name: &'a str,
        programs: impl IntoIterator<Item = &'a mut CompiledExpr>,
        dialect: ExpressionDialect,
        domain: LogarithmDomain,
    ) -> Result<(), SimulationError> {
        let sites = programs
            .into_iter()
            .map(|program| Site {
                owner,
                name,
                program: program.into(),
                dialect,
                domain,
                entries: Entries::VALUE,
            })
            .collect();
        self.install_kernels(sites)
    }

    /// Lower and compile the densities of `sources` written as expressions,
    /// which the noise analysis evaluates for their values at every
    /// frequency, and install each kernel on its density.
    pub(in crate::engine) fn install_noise_kernels(
        &self,
        sources: &mut [crate::analysis::NoiseSource],
    ) -> Result<(), SimulationError> {
        let sites = sources
            .iter_mut()
            .filter_map(|source| {
                let density = Arc::make_mut(source.spectrum.as_mut()?);
                Some(Site {
                    owner: "Noise source",
                    name: &source.identity.device,
                    program: (&mut density.expression).into(),
                    // A density evaluates in a context of its own, in the
                    // default dialect and without opting into IEEE.
                    dialect: ExpressionDialect::Ngspice,
                    domain: LogarithmDomain::Guarded,
                    entries: Entries::VALUE,
                })
            })
            .collect();
        self.install_kernels(sites)
    }

    /// Lower and compile every site's expression, and install each kernel,
    /// keeping compiled shapes within the shared cache budget, across the
    /// engine's workers when there are enough sites to share.
    fn install_kernels(&self, sites: Vec<Site<'_>>) -> Result<(), SimulationError> {
        if !ENABLED.with(Cell::get) || !super::kernels_available() || sites.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        let fresh = sites
            .iter()
            .filter(|site| site.program.get().kernel().is_none())
            .map(|site| (site.owner, site.entries))
            .collect::<Vec<_>>();
        let cache_bytes = self.config.resource_limits.max_shared_cache_bytes;
        #[cfg(feature = "parallel")]
        let installed = {
            let workers = if sites.len() >= SITES_TO_START_POOL || self.parallel_pool_running() {
                self.parallel_worker_count(sites.len() / SITES_PER_WORKER)
            } else {
                1
            };
            if workers > 1 {
                self.install_parallel(move || install(sites, cache_bytes, workers))?
            } else {
                install(sites, cache_bytes, 1)
            }
        };
        #[cfg(not(feature = "parallel"))]
        let installed = install(sites, cache_bytes, 1);
        #[cfg(test)]
        if installed.is_ok() {
            INSTALLED.with(|installed| installed.borrow_mut().extend(fresh));
        }
        installed.map_err(SimulationError::from)
    }
}

impl From<Refusal> for SimulationError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Site(owner, name, unsupported) => SimulationError::from(
                UnsupportedCapabilityError::new(
                    "behavioral.compiled_expression",
                    format!(
                        "{owner} {name} has an expression RSpice cannot compile: {}.",
                        unsupported.0
                    ),
                )
                .for_instance(name),
            ),
            Refusal::Memory { bytes } => SimulationError::Circuit(format!(
                "There was not enough memory for the {bytes} bytes of code the circuit's \
                 behavioural expressions compile to."
            )),
        }
    }
}

/// Why a circuit's kernels were not installed.
#[derive(Debug)]
pub(super) enum Refusal {
    /// The site of the owner and name given has an expression with no
    /// kernel, or its kernels did not compile.
    Site(&'static str, String, Unsupported),
    /// There was not enough memory for this many bytes of compiled code.
    Memory { bytes: usize },
}

/// Shapes, by their positions among the lowered expressions, and the image
/// that holds their kernels, in that order.
type Image<'g> = (&'g [usize], Arc<Kernels>);

/// Compile the shapes at `group`'s positions of `lowered` into images, one
/// when they compile together. When they do not, each half compiles on its
/// own: a group too large for one image splits, and a shape that does not
/// compile is found, and refused naming its first site, which is the same
/// whatever the groups are.
fn compile_shapes<'g>(
    group: &'g [usize],
    lowered: &[(usize, Lowered)],
    sites: &[Site<'_>],
) -> Result<Vec<Image<'g>>, Refusal> {
    let batch = group
        .iter()
        .flat_map(|&position| lowered[position].1.kernels.iter().flatten())
        .collect::<Vec<&Kernel>>();
    let owners = || {
        group
            .iter()
            .map(|&position| sites[lowered[position].0].owner)
            .collect()
    };
    match compile_kernels(&batch, owners) {
        Ok(kernels) => Ok(vec![(group, Arc::new(kernels))]),
        Err(JitError::OutOfMemory { bytes }) => Err(Refusal::Memory { bytes }),
        Err(error) if group.len() == 1 => {
            let site = &sites[lowered[group[0]].0];
            Err(Refusal::Site(
                site.owner,
                site.name.to_owned(),
                Unsupported(format!("the expression kernels did not compile: {error}")),
            ))
        }
        Err(_) => {
            let (first, second) = group.split_at(group.len() / 2);
            let mut images = compile_shapes(first, lowered, sites)?;
            images.extend(compile_shapes(second, lowered, sites)?);
            Ok(images)
        }
    }
}

/// `f` over every item, in order, across `workers` workers of the pool the
/// caller runs in when there is more than one.
fn map_items<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    f: impl Fn(&T) -> R + Send + Sync,
) -> Vec<R> {
    #[cfg(feature = "parallel")]
    if workers > 1 {
        use rayon::prelude::*;
        return items.par_iter().map(f).collect();
    }
    let _ = workers;
    items.iter().map(f).collect()
}

/// Lower and compile every site's expression, and install each kernel,
/// keeping compiled shapes within `cache_bytes`; with `workers` above one,
/// across that many workers of the pool the caller runs in.
pub(super) fn install(
    mut sites: Vec<Site<'_>>,
    cache_bytes: usize,
    workers: usize,
) -> Result<(), Refusal> {
    // Lower every site that has a source tree and no kernel yet.
    let lowered = map_items(&sites, workers, |site| {
        let program = site.program.get();
        if program.kernel().is_some() {
            return None;
        }
        let Some(source) = program.source() else {
            return Some(Err(Unsupported(
                "an expression compiled without its source tree".into(),
            )));
        };
        // The rounding bound compiles on its first call.
        Some(lower(
            program,
            source,
            site.dialect,
            site.domain,
            site.entries.without(Entries::ROUNDING),
        ))
    });
    let lowered = lowered
        .into_iter()
        .enumerate()
        .filter_map(|(index, lowered)| {
            lowered.map(|lowered| {
                lowered.map(|shape| (index, shape)).map_err(|unsupported| {
                    Refusal::Site(
                        sites[index].owner,
                        sites[index].name.to_owned(),
                        unsupported,
                    )
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if lowered.is_empty() {
        return Ok(());
    }

    // Find each shape compiled already, and batch the rest.
    let keys = lowered
        .iter()
        .map(|(_, shape)| ShapeKey::of(shape))
        .collect::<Vec<_>>();
    let mut shapes: Vec<Option<Arc<CompiledShape>>> = {
        let cache = SHAPES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        keys.iter().map(|key| cache.get_cloned(key)).collect()
    };
    // The first site of each shape to compile, in site order.
    let mut seen: FxHashMap<&ShapeKey, ()> = FxHashMap::default();
    let mut pending = Vec::new();
    for (position, key) in keys.iter().enumerate() {
        if shapes[position].is_none() && seen.insert(key, ()).is_none() {
            pending.push(position);
        }
    }
    if !pending.is_empty() {
        // One image per worker, each holding a run of the shapes.
        let groups = pending
            .chunks(pending.len().div_ceil(workers.max(1)))
            .collect::<Vec<_>>();
        let images = map_items(&groups, workers, |group| {
            compile_shapes(group, &lowered, &sites)
        });
        // The first refusal in site order, whatever the workers.
        let images = images
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten();
        let mut cache = SHAPES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut compiled = FxHashMap::default();
        for (group, kernels) in images {
            // Each shape's share of its image, as the cache weighs it.
            let image_share = kernels.code_bytes() / group.len();
            let mut next = 0;
            for &position in group {
                let key = &keys[position];
                let shape = &lowered[position].1;
                let entries = Entry::ALL.map(|entry| {
                    shape.kernels[entry as usize].as_ref().map(|_| {
                        next += 1;
                        next - 1
                    })
                });
                let shape = Arc::new(CompiledShape {
                    kernels: Arc::clone(&kernels),
                    entries,
                    layout: shape.layout,
                    sdt: shape.sdt.clone().into_boxed_slice(),
                });
                let bytes = estimated_cache_entry_bytes::<ShapeKey, Arc<CompiledShape>>(
                    8 * key.words(),
                    image_share + std::mem::size_of::<CompiledShape>() + 8 * shape.sdt.len(),
                );
                let shape = cache.insert_or_get(key.clone(), shape, bytes, cache_bytes);
                compiled.insert(key, shape);
            }
        }
        for (position, key) in keys.iter().enumerate() {
            if shapes[position].is_none() {
                shapes[position] = compiled.get(key).cloned();
            }
        }
    }

    for ((index, shape), compiled) in lowered.into_iter().zip(shapes) {
        let site = &mut sites[index];
        let compiled = compiled.expect("every shape is found or compiled");
        site.program.install(Arc::new(InstalledKernel {
            shape: compiled,
            pool: shape.pool.into_boxed_slice(),
            knots: shape.knots.into_boxed_slice(),
            dialect: site.dialect,
            domain: site.domain,
            physical: OnceLock::new(),
            extended: OnceLock::new(),
            rounding: site.entries.has(Entry::Rounding).then(OnceLock::new),
            jets: Default::default(),
            taylor: Default::default(),
            siblings: Default::default(),
            cache_bytes,
        }));
    }
    Ok(())
}

/// Install on each of `programs` the kernels a behavioural source's
/// expression gets in a circuit build, in its dialect and logarithm domain:
/// for the tests that hold them to the evaluators in a WebAssembly engine,
/// where the engine's own tests do not run. `false`, and nothing installed,
/// where this host compiles no kernels or one does not compile.
#[doc(hidden)]
pub fn install_behavioral_source_kernels(
    programs: &mut [(Arc<CompiledExpr>, ExpressionDialect, LogarithmDomain)],
) -> bool {
    if !super::kernels_available() {
        return false;
    }
    let sites = programs
        .iter_mut()
        .map(|(program, dialect, domain)| Site {
            owner: "Behavioural source",
            name: "",
            program: program.into(),
            dialect: *dialect,
            domain: *domain,
            entries: Entries::BEHAVIORAL_SOURCE,
        })
        .collect();
    install(sites, usize::MAX, 1).is_ok()
}

/// The kernel of `program`'s physical event derivatives in `dialect` and
/// `domain`, from the compiled shapes or compiled now within `cache_bytes`;
/// `None` where it has none.
pub(super) fn compile_physical(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    cache_bytes: usize,
) -> Option<Arc<InstalledKernel>> {
    compile_alone(
        program,
        dialect,
        domain,
        cache_bytes,
        Entry::Physical,
        "Physical event",
        Derivatives::Ordinary,
    )
}

/// The kernel of the rounding bound of `program`'s value in `dialect` and
/// `domain`, from the compiled shapes or compiled now within `cache_bytes`;
/// `None` where it does not compile.
pub(super) fn compile_rounding(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    cache_bytes: usize,
) -> Option<Arc<InstalledKernel>> {
    compile_alone(
        program,
        dialect,
        domain,
        cache_bytes,
        Entry::Rounding,
        "Behavioural source",
        Derivatives::Ordinary,
    )
}

/// The kernel of `program`'s time-derivative steps in `dialect` and
/// `domain`, from the compiled shapes or compiled now within `cache_bytes`;
/// `None` where it has none or they do not compile.
pub(super) fn compile_jets(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    cache_bytes: usize,
) -> Option<Arc<InstalledKernel>> {
    compile_alone(
        program,
        dialect,
        domain,
        cache_bytes,
        Entry::Jets,
        "Time derivative",
        Derivatives::Ordinary,
    )
}

/// The kernel of `program`'s time derivatives through `order`, their
/// arithmetic inline, in `dialect` and `domain`, from the compiled shapes or
/// compiled now within `cache_bytes`; `None` where it has none or they do
/// not compile.
pub(super) fn compile_taylor(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    order: usize,
    cache_bytes: usize,
) -> Option<Arc<InstalledKernel>> {
    compile_alone(
        program,
        dialect,
        domain,
        cache_bytes,
        Entry::Taylor,
        "Time derivative",
        Derivatives::Taylor(order),
    )
}

/// The kernel of `program`'s `entry` alone, an expression of `owner`'s, in
/// `dialect` and `domain`: from the compiled shapes, or from a compile of the
/// same shape another worker has under way, or compiled now within
/// `cache_bytes`. `None` where it has none or it does not compile.
fn compile_alone(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    cache_bytes: usize,
    entry: Entry,
    owner: &'static str,
    derivatives: Derivatives,
) -> Option<Arc<InstalledKernel>> {
    let kernel = compile_entries(
        program,
        Binding {
            dialect,
            domain,
            entries: Entries::only(entry),
            derivatives,
            rounding: false,
            cache_bytes,
        },
        owner,
    );
    #[cfg(test)]
    if kernel.is_some() {
        INSTALLED.with(|installed| installed.borrow_mut().push((owner, Entries::only(entry))));
    }
    kernel
}

/// The kernel `binding` asks of `program`, an expression of `owner`'s, as
/// [`compile_alone`] gives one entry's. The same expression keeps one kernel
/// between analyses.
pub(super) fn compile_entries(
    program: &CompiledExpr,
    binding: Binding,
    owner: &'static str,
) -> Option<Arc<InstalledKernel>> {
    let key = BoundKey::of(program, binding);
    if let Some(kernel) = key.as_ref().and_then(BoundKey::find) {
        return Some(kernel);
    }
    let kernel = bind_entries(program, binding, owner)?;
    Some(match key {
        Some(key) => key.keep(kernel),
        None => Arc::new(kernel),
    })
}

/// Lower the kernel `binding` asks of `program` and bind it to its compiled
/// shape.
fn bind_entries(
    program: &CompiledExpr,
    binding: Binding,
    owner: &'static str,
) -> Option<InstalledKernel> {
    let Binding {
        dialect,
        domain,
        entries,
        derivatives,
        rounding,
        cache_bytes,
    } = binding;
    let source = program.source()?;
    let lowered = lower_with(program, source, dialect, domain, entries, derivatives).ok()?;
    let picked = Entry::ALL
        .into_iter()
        .filter(|&entry| entries.has(entry))
        .map(|entry| Some((entry, lowered.kernels[entry as usize].as_ref()?)))
        .collect::<Option<Vec<_>>>()?;
    if picked.is_empty() {
        return None;
    }
    let key = ShapeKey::of(&lowered);
    // Under the lock of the shapes compiling, a shape is compiled, or
    // compiling, or this caller's to compile: a compile caches its shape
    // before it leaves the shapes compiling.
    let found = {
        let mut compiling = locked(&COMPILING);
        match locked(&SHAPES).get_cloned(&key) {
            Some(shape) => Ok(shape),
            None => Err(Arc::clone(compiling.entry(key.clone()).or_default())),
        }
    };
    let shape = match found {
        Ok(shape) => shape,
        Err(compile) => {
            let shape = compile
                .get_or_init(|| {
                    #[cfg(test)]
                    {
                        *locked(&COMPILES).entry(key.clone()).or_default() += 1;
                    }
                    let kernels: Vec<_> = picked.iter().map(|&(_, kernel)| kernel).collect();
                    let kernels =
                        Arc::new(compile_kernels(&kernels, || vec![owner; picked.len()]).ok()?);
                    let mut entries = [None; Entry::ALL.len()];
                    for (index, &(entry, _)) in picked.iter().enumerate() {
                        entries[entry as usize] = Some(index);
                    }
                    let bytes = estimated_cache_entry_bytes::<ShapeKey, Arc<CompiledShape>>(
                        8 * key.words(),
                        kernels.code_bytes() + std::mem::size_of::<CompiledShape>(),
                    );
                    let shape = Arc::new(CompiledShape {
                        kernels,
                        entries,
                        layout: lowered.layout,
                        sdt: lowered.sdt.clone().into_boxed_slice(),
                    });
                    Some(locked(&SHAPES).insert_or_get(key.clone(), shape, bytes, cache_bytes))
                })
                .clone();
            let mut compiling = locked(&COMPILING);
            if compiling
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &compile))
            {
                compiling.remove(&key);
            }
            shape?
        }
    };
    Some(InstalledKernel {
        shape,
        pool: lowered.pool.into_boxed_slice(),
        knots: lowered.knots.into_boxed_slice(),
        dialect,
        domain,
        physical: OnceLock::new(),
        extended: OnceLock::new(),
        rounding: rounding.then(OnceLock::new),
        jets: Default::default(),
        taylor: Default::default(),
        siblings: Default::default(),
        cache_bytes,
    })
}

/// How many times the shape of `program`'s `entry` alone in `dialect` and
/// `domain` compiled on its first call.
#[cfg(test)]
pub(super) fn compiles_alone(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    entry: Entry,
) -> usize {
    compiles_alone_to(program, dialect, domain, entry, Derivatives::Ordinary)
}

/// [`compiles_alone`] for a kernel of `derivatives`.
#[cfg(test)]
pub(super) fn compiles_alone_to(
    program: &CompiledExpr,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
    entry: Entry,
    derivatives: Derivatives,
) -> usize {
    let source = program.source().expect("a program with its source tree");
    let lowered = lower_with(
        program,
        source,
        dialect,
        domain,
        Entries::only(entry),
        derivatives,
    )
    .expect("the entry lowers");
    locked(&COMPILES)
        .get(&ShapeKey::of(&lowered))
        .copied()
        .unwrap_or(0)
}
