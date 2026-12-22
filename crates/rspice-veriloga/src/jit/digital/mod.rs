//! Digital processes, tasks and functions compiled to machine code, or in
//! the browser to WebAssembly.
//!
//! One kernel per process, per routine, per event expression a function
//! evaluates where it waits, and per function the host evaluates itself. The
//! lowering ([`lower`]) is shared and holds
//! every semantic decision; a backend translates its LIR ([`lir`]) for one
//! instruction set: x86-64 and AArch64 in `crate::native`, WebAssembly in
//! `wasm`. The driver ([`runtime`]) runs kernels for the host exactly where
//! the interpreter used to run: it takes and returns the same resume states,
//! outcomes and errors.

pub(crate) mod helpers;
pub(crate) mod lir;
pub(crate) mod lower;
#[cfg(feature = "digital-oracle")]
pub(crate) mod oracle;
pub(crate) mod reads;
pub(crate) mod runtime;
#[cfg(all(
    feature = "wasm-jit",
    any(target_arch = "wasm32", feature = "digital-oracle-wasm")
))]
pub(crate) mod wasm;
#[cfg(feature = "digital-oracle-wasm")]
mod wasm_oracle;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use rustc_hash::FxHashMap;

use crate::canonical_ir::cfg::CfgFunction;
use crate::canonical_ir::digital::CanonicalDigitalPlan;
use crate::canonical_ir::digital_eval::DigitalEventProgram;
use crate::canonical_ir::digital_evaluator::DigitalSite;
use crate::canonical_ir::ids::ValueId;
use crate::jit::{JitError, JitResult};

pub use runtime::{DigitalKernelScratch, DigitalProgram};

use lower::LoweredKernel;
use runtime::Kernel;

/// Compile every process and routine of `plan`, and every function its host
/// evaluates, or refuse it whole.
///
/// A plan compiled once is shared: a host and its clones, or two hosts of
/// the same design, run the same kernels.
pub fn compile(plan: &CanonicalDigitalPlan) -> JitResult<Arc<DigitalProgram>> {
    static COMPILED: Mutex<Option<HashMap<[u8; 32], Weak<DigitalProgram>>>> = Mutex::new(None);
    let identity = plan.content_identity;
    if identity == [0; 32] {
        // An unsealed plan has no identity to share a program by.
        return build(plan).map(Arc::new);
    }
    {
        let compiled = COMPILED.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(program) = compiled
            .as_ref()
            .and_then(|compiled| compiled.get(&identity))
            .and_then(Weak::upgrade)
        {
            return Ok(program);
        }
    }
    let program = Arc::new(build(plan)?);
    let mut compiled = COMPILED.lock().unwrap_or_else(|poison| poison.into_inner());
    let compiled = compiled.get_or_insert_with(HashMap::new);
    compiled.retain(|_, program| program.strong_count() > 0);
    compiled.insert(identity, Arc::downgrade(&program));
    Ok(program)
}

fn build(plan: &CanonicalDigitalPlan) -> JitResult<DigitalProgram> {
    for (index, process) in plan.processes.iter().enumerate() {
        if usize::from(process.id) != index {
            return Err(JitError::InvalidCanonicalIr {
                model: "digital".into(),
                detail: format!("process {index} carries id {}", usize::from(process.id)).into(),
            });
        }
    }
    for (index, routine) in plan.routines.iter().enumerate() {
        if routine.id.index() != index {
            return Err(JitError::InvalidCanonicalIr {
                model: "digital".into(),
                detail: format!("routine {index} carries id {}", routine.id.index()).into(),
            });
        }
    }
    let fourstate_reals = plan.signals.iter().any(|signal| {
        signal.kind.resolution()
            == Some(crate::canonical_ir::digital::DigitalRealResolution::FourState)
    });
    let mut lowered: Vec<LoweredKernel> = plan
        .processes
        .iter()
        .map(|process| lower::lower(plan, &process.function, fourstate_reals))
        .chain(
            plan.routines
                .iter()
                .map(|routine| lower::lower(plan, &routine.function, fourstate_reals)),
        )
        .collect();
    let routine_base = plan.processes.len();
    let mut evaluators = FxHashMap::default();
    for_each_evaluator(plan, |site, function| {
        evaluators.entry(site).or_insert_with(|| {
            lowered.push(lower::lower(plan, function, fourstate_reals));
            lowered.len() - 1
        });
    });
    // Flatten: the top-level kernels keep their places, and each one's event
    // expressions follow after all of them.
    let mut functions = Vec::new();
    let mut kernels: Vec<Kernel> = Vec::new();
    let mut pending: Vec<(usize, Vec<LoweredKernel>)> = Vec::new();
    for lowered in lowered {
        let index = kernels.len();
        functions.push(lowered.lir);
        kernels.push(lowered.kernel);
        pending.push((index, lowered.nested));
    }
    while let Some((owner, nested)) = pending.pop() {
        for lowered in nested {
            let index = kernels.len();
            functions.push(lowered.lir);
            kernels.push(lowered.kernel);
            kernels[owner].nested.push(index);
            pending.push((index, lowered.nested));
        }
    }
    if functions.is_empty() {
        // Nets and drivers alone: nothing runs, so nothing is published.
        return Ok(DigitalProgram {
            identity: plan.content_identity,
            kernels,
            routine_base,
            evaluators,
            _image: Box::new(()),
        });
    }
    #[cfg(all(
        feature = "wasm-jit",
        target_arch = "wasm32",
        not(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))
    ))]
    if !crate::wasm_jit::kernel_installer_present() {
        // A browser whose WebAssembly JIT did not qualify can install no
        // module, as it can compile no model: its processes keep the
        // interpreter, as its models and expressions do.
        return Ok(DigitalProgram {
            identity: plan.content_identity,
            kernels,
            routine_base,
            evaluators,
            _image: Box::new(wasm::Interpreted),
        });
    }
    #[cfg(any(
        all(feature = "wasm-jit", target_arch = "wasm32"),
        feature = "digital-oracle-wasm"
    ))]
    for kernel in &mut kernels {
        kernel.index_descriptors();
    }
    let published = publish(&functions, &kernels)?;
    for (kernel, entry) in kernels.iter_mut().zip(published.entries) {
        kernel.code = Some(entry);
    }
    Ok(DigitalProgram {
        identity: plan.content_identity,
        kernels,
        routine_base,
        evaluators,
        _image: published.keep,
    })
}

/// Call `add` with every function of `plan` its host evaluates outside its
/// processes, in the plan's order.
fn for_each_evaluator(plan: &CanonicalDigitalPlan, mut add: impl FnMut(DigitalSite, &CfgFunction)) {
    for (index, observer) in plan.observers.iter().enumerate() {
        add(DigitalSite::Observer(index), &observer.function);
    }
    for (index, entry) in plan.overrides.iter().enumerate() {
        if let Some(value) = &entry.value {
            add(DigitalSite::Override(index), &value.evaluator.function);
        }
    }
    for (index, delay) in plan.delays.expressions.iter().enumerate() {
        add(DigitalSite::Delay(index), &delay.evaluator.function);
    }
    for (index, event) in plan.analog_event_expressions.iter().enumerate() {
        add(
            DigitalSite::AnalogEvent(index),
            &event.value.evaluator.function,
        );
    }
    let mut events = |function: &CfgFunction, site: &dyn Fn(ValueId) -> DigitalSite| {
        for term in function.event_expressions().into_iter().flatten() {
            // An expression no wait can capture is refused where it is
            // reached.
            if let Ok(program) = DigitalEventProgram::prepare(function, term.value) {
                add(site(term.value), &program.function);
            }
        }
    };
    for process in &plan.processes {
        events(&process.function, &|value| {
            DigitalSite::ProcessEvent(process.id, value)
        });
    }
    for routine in &plan.routines {
        events(&routine.function, &|value| {
            DigitalSite::RoutineEvent(routine.id, value)
        });
    }
}

/// Published kernels: each one's entry, in order, and whatever keeps their
/// code alive.
struct Published {
    entries: Vec<runtime::KernelFn>,
    keep: Box<dyn std::any::Any + Send + Sync>,
}

// One `publish` per configuration: an oracle configuration's backend first,
// then the host's own.

/// Entries at `starts` in `memory`, which keeps them alive.
#[cfg(all(
    feature = "native",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))
))]
fn native_entries(
    memory: crate::native::runtime::ExecutableMemory,
    starts: &[usize],
) -> JitResult<Published> {
    let entries = starts
        .iter()
        .map(|start| {
            let pointer = memory.ptr_at(*start)?;
            // Safety: `start` is where the backend placed a kernel with
            // exactly this signature.
            Ok(unsafe { std::mem::transmute::<*const u8, runtime::KernelFn>(pointer) })
        })
        .collect::<JitResult<Vec<_>>>()?;
    Ok(Published {
        entries,
        keep: Box::new(memory),
    })
}

#[cfg(all(
    feature = "native",
    target_arch = "x86_64",
    not(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))
))]
fn publish(functions: &[lir::Function], _kernels: &[Kernel]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let image = crate::native::x64::digital::publish(&functions)?;
    native_entries(image.memory, &image.starts)
}

#[cfg(all(
    feature = "native",
    target_arch = "aarch64",
    not(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))
))]
fn publish(functions: &[lir::Function], _kernels: &[Kernel]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let image = crate::native::aarch64::digital::publish(&functions)?;
    native_entries(image.memory, &image.starts)
}

/// One module, installed in the browser worker's function table.
#[cfg(all(
    feature = "wasm-jit",
    target_arch = "wasm32",
    not(any(feature = "digital-oracle-a64", feature = "digital-oracle-wasm"))
))]
fn publish(functions: &[lir::Function], lowered: &[Kernel]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let kernels = wasm::BrowserKernels::install(&functions, lowered)?;
    Ok(Published {
        entries: kernels.entries(),
        keep: Box::new(kernels),
    })
}

/// The AArch64 kernels, interpreted word by word: the oracle's check of that
/// backend on any host.
#[cfg(all(feature = "digital-oracle-a64", not(feature = "digital-oracle-wasm")))]
fn publish(functions: &[lir::Function], _kernels: &[Kernel]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let encoded = crate::native::aarch64::digital::encode(&functions)?;
    Ok(Published {
        entries: vec![emulated_a64 as runtime::KernelFn; functions.len()],
        keep: Box::new(crate::native::aarch64::digital_emulator::EmulatedKernels::new(encoded)),
    })
}

/// Every kernel's entry under [`publish`]'s emulation: the kernel the context
/// is running, interpreted.
///
/// # Safety
/// As calling the kernel natively.
#[cfg(all(feature = "digital-oracle-a64", not(feature = "digital-oracle-wasm")))]
unsafe extern "C" fn emulated_a64(
    context: *mut std::ffi::c_void,
    cells: *mut runtime::Cell,
    entry: u32,
) -> u64 {
    // Safety: the driver passes its running context; the program and kernel
    // it names outlive the call, and are read before any helper runs.
    let (program, index) = unsafe { runtime::running(context) };
    let image = program
        ._image
        .downcast_ref::<crate::native::aarch64::digital_emulator::EmulatedKernels>()
        .expect("an emulated program keeps its emulated kernels");
    // Safety: the caller's contract.
    unsafe { image.run(index, context, cells, entry) }
}

/// The browser's module, run in an independent engine on the host: the
/// oracle's check of the WebAssembly backend.
#[cfg(feature = "digital-oracle-wasm")]
fn publish(functions: &[lir::Function], lowered: &[Kernel]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let (entries, kernels) = wasm_oracle::publish(&functions, lowered)?;
    Ok(Published {
        entries,
        keep: Box::new(kernels),
    })
}

#[cfg(not(any(
    all(
        feature = "native",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(feature = "wasm-jit", target_arch = "wasm32"),
    feature = "digital-oracle-a64",
    feature = "digital-oracle-wasm"
)))]
fn publish(_functions: &[lir::Function], _kernels: &[Kernel]) -> JitResult<Published> {
    Err(JitError::UnsupportedTarget {
        target: std::env::consts::ARCH.into(),
        reason: "digital processes have no code generator for this target".into(),
    })
}
