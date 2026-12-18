//! Installing compiled kernels on a circuit's behavioural sources.
//!
//! Every source's expression is lowered; the shapes no earlier build compiled
//! are compiled together into one executable image, and each source gets its
//! shape bound to its own literals. Shapes are cached process-wide for as
//! long as some circuit holds them, so a `.step` point, a Monte Carlo trial
//! or a rerun of the same deck compiles nothing.

use super::instance::{CompiledShape, InstalledKernel};
use super::lower::{Layout, Lowered, Unsupported, lower};
use crate::config::ExpressionDialect;
use crate::device::BehavioralSources;
use crate::expr::{CompiledExpr, Expr, LogarithmDomain};
use rspice_veriloga::spice_kernel::{Kernel, NativeKernels};
use rustc_hash::FxHashMap;
use std::cell::Cell;
use std::sync::{Arc, LazyLock, Mutex, Weak};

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

static SHAPES: LazyLock<Mutex<FxHashMap<ShapeKey, Weak<CompiledShape>>>> =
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

/// Lower and compile every behavioural source of `sources`, and install each
/// kernel on its program. An expression the lowering has no kernel for is
/// refused, naming its source.
pub(crate) fn install_behavioral_kernels(
    sources: &mut BehavioralSources,
) -> Result<(), (String, Unsupported)> {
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
    install(sites)
}

/// Lower and compile every site's expression, and install each kernel.
pub(super) fn install(mut sites: Vec<Site<'_>>) -> Result<(), (String, Unsupported)> {
    // Lower every site that has a source tree and no kernel yet.
    let mut lowered = Vec::with_capacity(sites.len());
    for (index, site) in sites.iter().enumerate() {
        if site.program.kernel().is_some() {
            continue;
        }
        let Some(source) = site.program.source() else {
            return Err((
                site.name.to_owned(),
                Unsupported("an expression compiled without its source tree".into()),
            ));
        };
        let source: Arc<Expr> = Arc::clone(source);
        let shape = lower(site.program, &source, site.dialect, site.domain)
            .map_err(|unsupported| (site.name.to_owned(), unsupported))?;
        lowered.push((index, shape));
    }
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
        keys.iter()
            .map(|key| cache.get(key).and_then(Weak::upgrade))
            .collect()
    };
    let mut pending: FxHashMap<&ShapeKey, usize> = FxHashMap::default();
    let mut batch: Vec<&Kernel> = Vec::new();
    let mut first_of = Vec::new();
    for (position, key) in keys.iter().enumerate() {
        if shapes[position].is_some() || pending.contains_key(key) {
            continue;
        }
        pending.insert(key, batch.len());
        let shape = &lowered[position].1;
        batch.push(&shape.value);
        batch.push(&shape.linearize);
        first_of.push(position);
    }
    if !batch.is_empty() {
        let kernels = Arc::new(NativeKernels::compile(&batch).map_err(|error| {
            (
                sites[lowered[first_of[0]].0].name.to_owned(),
                Unsupported(format!("the expression kernels did not compile: {error}")),
            )
        })?);
        let mut cache = SHAPES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.retain(|_, shape| shape.strong_count() > 0);
        let mut compiled = FxHashMap::default();
        for (key, entry) in &pending {
            let position = keys
                .iter()
                .position(|candidate| candidate == *key)
                .expect("a pending shape is one of the keys");
            let shape = Arc::new(CompiledShape {
                kernels: Arc::clone(&kernels),
                value: *entry,
                layout: lowered[position].1.layout,
                sdt: lowered[position].1.sdt.clone().into_boxed_slice(),
            });
            cache.insert((*key).clone(), Arc::downgrade(&shape));
            compiled.insert(*key, shape);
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
