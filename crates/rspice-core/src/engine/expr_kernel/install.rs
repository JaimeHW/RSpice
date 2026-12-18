//! Installing compiled kernels on a circuit's behavioural sources.
//!
//! Every source's expression is lowered; the shapes no earlier build compiled
//! are compiled together into one executable image, and each source gets its
//! shape bound to its own literals. Compiled shapes stay in a process-wide
//! cache within the shared cache budget, so a `.step` point, a Monte Carlo
//! trial or a rerun of the same deck compiles nothing.

use super::instance::{CompiledShape, InstalledKernel};
use super::lower::{Layout, Lowered, Unsupported, lower};
use crate::SimulationError;
use crate::analysis::error::UnsupportedCapabilityError;
use crate::config::ExpressionDialect;
use crate::device::BehavioralSources;
use crate::engine::Engine;
use crate::expr::{CompiledExpr, LogarithmDomain};
use crate::resource::{BoundedCache, estimated_cache_entry_bytes};
use rspice_veriloga::spice_kernel::{JitError, Kernel, NativeKernels};
use rustc_hash::FxHashMap;
use std::cell::Cell;
use std::sync::{Arc, LazyLock, Mutex};

/// A shape: both kernels' operations and the layout they share.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ShapeKey {
    value: Box<[u64]>,
    linearize: Box<[u64]>,
    layout: Layout,
}

impl ShapeKey {
    fn of(lowered: &Lowered) -> Self {
        Self {
            value: lowered.value.shape().into(),
            linearize: lowered.linearize.shape().into(),
            layout: lowered.layout,
        }
    }
}

/// Every compiled shape the shared cache budget keeps, oldest first out.
static SHAPES: LazyLock<Mutex<BoundedCache<ShapeKey, Arc<CompiledShape>>>> =
    LazyLock::new(Default::default);

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(true) };
}

/// Whether circuits built on this thread get compiled kernels. On by
/// default; a test turns it off to compare a deck's results with and without
/// them in one process.
#[doc(hidden)]
pub fn set_behavioral_kernels(enabled: bool) {
    ENABLED.with(|cell| cell.set(enabled));
}

/// One expression to install a kernel on, and the context its evaluators
/// run in.
pub(super) struct Site<'a> {
    pub(super) name: &'a str,
    pub(super) program: &'a mut Arc<CompiledExpr>,
    pub(super) dialect: ExpressionDialect,
    pub(super) domain: LogarithmDomain,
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
    /// Lower and compile every behavioural source of `sources`, and install
    /// each kernel on its program, keeping compiled shapes within the shared
    /// cache budget, across the engine's workers when there are enough
    /// sources to share. An expression the lowering has no kernel for is
    /// refused, naming its source.
    pub(in crate::engine) fn install_behavioral_kernels(
        &self,
        sources: &mut BehavioralSources,
    ) -> Result<(), SimulationError> {
        if !ENABLED.with(Cell::get) {
            return Ok(());
        }
        let sites = sources
            .voltage_sources
            .iter_mut()
            .map(|source| {
                let dialect = source.expression_dialect();
                // A behavioural source evaluates with IEEE logarithms.
                Site {
                    name: &source.name,
                    program: &mut source.program,
                    dialect,
                    domain: LogarithmDomain::Ieee,
                }
            })
            .chain(sources.current_sources.iter_mut().map(|source| {
                let dialect = source.expression_dialect();
                // A behavioural source evaluates with IEEE logarithms.
                Site {
                    name: &source.name,
                    program: &mut source.program,
                    dialect,
                    domain: LogarithmDomain::Ieee,
                }
            }))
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
        installed.map_err(|refusal| match refusal {
            Refusal::Site(source, unsupported) => SimulationError::from(
                UnsupportedCapabilityError::new(
                    "behavioral.compiled_expression",
                    format!(
                        "Behavioural source {source} has an expression RSpice cannot compile: {}.",
                        unsupported.0
                    ),
                )
                .for_instance(source),
            ),
            Refusal::Memory { bytes } => SimulationError::Circuit(format!(
                "There was not enough memory for the {bytes} bytes of code the circuit's \
                 behavioural expressions compile to."
            )),
        })
    }
}

/// Why a circuit's kernels were not installed.
#[derive(Debug)]
pub(super) enum Refusal {
    /// The named site's expression has no kernel, or its kernels did not
    /// compile.
    Site(String, Unsupported),
    /// There was not enough memory for this many bytes of compiled code.
    Memory { bytes: usize },
}

/// Shapes, by their positions among the lowered expressions, and the image
/// that holds their kernels.
type Image<'g> = (&'g [usize], Arc<NativeKernels>);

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
        .flat_map(|&position| [&lowered[position].1.value, &lowered[position].1.linearize])
        .collect::<Vec<&Kernel>>();
    match NativeKernels::compile(&batch) {
        Ok(kernels) => Ok(vec![(group, Arc::new(kernels))]),
        Err(JitError::OutOfMemory { bytes }) => Err(Refusal::Memory { bytes }),
        Err(error) if group.len() == 1 => Err(Refusal::Site(
            sites[lowered[group[0]].0].name.to_owned(),
            Unsupported(format!("the expression kernels did not compile: {error}")),
        )),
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
        if site.program.kernel().is_some() {
            return None;
        }
        let Some(source) = site.program.source() else {
            return Some(Err(Unsupported(
                "an expression compiled without its source tree".into(),
            )));
        };
        Some(lower(site.program, source, site.dialect, site.domain))
    });
    let lowered = lowered
        .into_iter()
        .enumerate()
        .filter_map(|(index, lowered)| {
            lowered.map(|lowered| {
                lowered
                    .map(|shape| (index, shape))
                    .map_err(|unsupported| Refusal::Site(sites[index].name.to_owned(), unsupported))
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
            for (index, &position) in group.iter().enumerate() {
                let key = &keys[position];
                let shape = Arc::new(CompiledShape {
                    kernels: Arc::clone(&kernels),
                    value: 2 * index,
                    layout: lowered[position].1.layout,
                    sdt: lowered[position].1.sdt.clone().into_boxed_slice(),
                });
                let bytes = estimated_cache_entry_bytes::<ShapeKey, Arc<CompiledShape>>(
                    8 * (key.value.len() + key.linearize.len()),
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
        Arc::make_mut(site.program).install_kernel(Arc::new(InstalledKernel {
            shape: compiled,
            pool: shape.pool.into_boxed_slice(),
            knots: shape.knots.into_boxed_slice(),
            dialect: site.dialect,
            domain: site.domain,
        }));
    }
    Ok(())
}
