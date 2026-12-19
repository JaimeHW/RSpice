//! Digital processes, tasks and functions compiled to machine code.
//!
//! One kernel per process, per routine, and per event expression a function
//! evaluates where it waits. The lowering ([`lower`]) is shared and holds
//! every semantic decision; a backend translates its LIR ([`lir`]) for one
//! instruction set: x86-64 and AArch64 in `crate::native`. The driver
//! ([`runtime`]) runs kernels for the host exactly where the interpreter used
//! to run: it takes and returns the same resume states, outcomes and errors.

pub(crate) mod helpers;
pub(crate) mod lir;
pub(crate) mod lower;
#[cfg(feature = "digital-oracle")]
pub(crate) mod oracle;
pub(crate) mod reads;
pub(crate) mod runtime;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use crate::canonical_ir::digital::CanonicalDigitalPlan;
use crate::jit::{JitError, JitResult};

pub use runtime::{DigitalKernelScratch, DigitalProgram};

use lower::LoweredKernel;
use runtime::Kernel;

/// Compile every process and routine of `plan`, or refuse it whole.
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
    let lowered: Vec<LoweredKernel> = plan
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
            _image: Box::new(()),
        });
    }
    let published = publish(&functions)?;
    for (kernel, entry) in kernels.iter_mut().zip(published.entries) {
        kernel.code = Some(entry);
    }
    Ok(DigitalProgram {
        identity: plan.content_identity,
        kernels,
        routine_base,
        _image: published.keep,
    })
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
    not(feature = "digital-oracle-a64")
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
    not(feature = "digital-oracle-a64")
))]
fn publish(functions: &[lir::Function]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let image = crate::native::x64::digital::publish(&functions)?;
    native_entries(image.memory, &image.starts)
}

#[cfg(all(
    feature = "native",
    target_arch = "aarch64",
    not(feature = "digital-oracle-a64")
))]
fn publish(functions: &[lir::Function]) -> JitResult<Published> {
    let functions: Vec<&lir::Function> = functions.iter().collect();
    let image = crate::native::aarch64::digital::publish(&functions)?;
    native_entries(image.memory, &image.starts)
}

/// The AArch64 kernels, interpreted word by word: the oracle's check of that
/// backend on any host.
#[cfg(feature = "digital-oracle-a64")]
fn publish(functions: &[lir::Function]) -> JitResult<Published> {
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
#[cfg(feature = "digital-oracle-a64")]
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

#[cfg(not(any(
    all(
        feature = "native",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    feature = "digital-oracle-a64"
)))]
fn publish(_functions: &[lir::Function]) -> JitResult<Published> {
    Err(JitError::UnsupportedTarget {
        target: std::env::consts::ARCH.into(),
        reason: "digital processes have no code generator for this target".into(),
    })
}
