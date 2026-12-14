//! The runtime calls a compiled kernel makes.
//!
//! Every helper is `extern "C" fn(context, descriptor) -> status`. The
//! descriptor is an immutable parameter block the lowering built for one
//! call site — the instruction's operands and constants — and the function is
//! a separate monomorphization per kind of work, so a call site always calls
//! the code for exactly its instruction: nothing here decides at run time
//! what an instruction is.
//!
//! A helper returns [`status::CONTINUE`] to let the kernel go on, or a status
//! that stops it, with the details in [`KernelContext::pending`]. A panic is
//! caught at the boundary and resumed by the driver once the kernel has
//! returned, so it unwinds through Rust frames only.

use std::ffi::c_void;
use std::panic::AssertUnwindSafe;

use crate::canonical_ir::digital_eval::{DigitalEvalError, DigitalScalar};
use crate::canonical_ir::ids::ValueId;

use super::runtime::{KernelContext, Pending};

/// What a kernel returns to its driver.
pub(crate) mod status {
    pub(crate) const CONTINUE: u64 = 0;
    pub(crate) const RETURN: u64 = 1;
    pub(crate) const SUSPEND: u64 = 2;
    pub(crate) const HALT: u64 = 3;
    pub(crate) const FORK: u64 = 4;
    pub(crate) const DISABLE: u64 = 5;
    pub(crate) const CALL_FUNCTION: u64 = 6;
    pub(crate) const CALL_TASK: u64 = 7;
    pub(crate) const ANALOG: u64 = 8;
    pub(crate) const ERROR: u64 = 9;
    pub(crate) const PANIC: u64 = 10;
}

/// The work of one call site.
pub(crate) trait Helper: Send + Sync + 'static {
    fn run(&self, context: &mut KernelContext<'_>) -> u64;
}

/// The machine entry of helper `H`.
///
/// # Safety
/// `context` is the running kernel's context and `descriptor` the address of
/// an `H` the kernel owns.
pub(crate) unsafe extern "C" fn trampoline<H: Helper>(
    context: *mut c_void,
    descriptor: u64,
) -> u64 {
    // Safety: the caller's contract.
    let context = unsafe { &mut *(context as *mut KernelContext<'_>) };
    let descriptor = unsafe { &*(descriptor as usize as *const H) };
    match std::panic::catch_unwind(AssertUnwindSafe(|| descriptor.run(context))) {
        Ok(status) => status,
        Err(payload) => {
            context.pending = Pending::Panic(payload);
            status::PANIC
        }
    }
}

/// The address a kernel calls to run helper `H`.
pub(crate) fn entry_of<H: Helper>() -> usize {
    trampoline::<H> as *const () as usize
}

/// One block entered.
///
/// # Safety
/// `context` is the running kernel's context.
pub(crate) unsafe extern "C" fn poll(context: *mut c_void, block: u64) -> u64 {
    // Safety: the caller's contract.
    let context = unsafe { &mut *(context as *mut KernelContext<'_>) };
    match std::panic::catch_unwind(AssertUnwindSafe(|| context.poll(block))) {
        Ok(status) => status,
        Err(payload) => {
            context.pending = Pending::Panic(payload);
            status::PANIC
        }
    }
}

/// An instruction that computes a value: run `compute`, store its result.
pub(crate) struct Node<F> {
    pub(crate) id: ValueId,
    pub(crate) compute: F,
}

impl<F> Helper for Node<F>
where
    F: for<'a, 'r> Fn(&'a mut KernelContext<'r>) -> Result<DigitalScalar, DigitalEvalError>
        + Send
        + Sync
        + 'static,
{
    fn run(&self, context: &mut KernelContext<'_>) -> u64 {
        match (self.compute)(context).and_then(|value| context.define(self.id, value)) {
            Ok(()) => status::CONTINUE,
            Err(error) => context.fail(error),
        }
    }
}

/// Anything else: run `act`, which answers the status itself.
pub(crate) struct Action<F> {
    pub(crate) act: F,
}

impl<F> Helper for Action<F>
where
    F: for<'a, 'r> Fn(&'a mut KernelContext<'r>) -> Result<u64, DigitalEvalError>
        + Send
        + Sync
        + 'static,
{
    fn run(&self, context: &mut KernelContext<'_>) -> u64 {
        match (self.act)(context) {
            Ok(status) => status,
            Err(error) => context.fail(error),
        }
    }
}
