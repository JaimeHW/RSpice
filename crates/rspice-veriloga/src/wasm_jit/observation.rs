//! A module's named variables, published by a module of their own.
//!
//! An evaluation publishes only the variables its equations read. The first
//! request to read the others back compiles this module, and the worker
//! installs it then and there, as it installs the kernels an analysis
//! compiles: the solver is not stopped for it, and a run that reads nothing
//! back compiles nothing.

use super::{WasmJitError, WasmJitResult, codegen};
use crate::canonical_ir::CanonicalIrArtifact;
use crate::codegen::CompiledModel;
#[cfg(any(target_arch = "wasm32", test))]
use std::sync::atomic::{AtomicU32, Ordering};

/// One model's observation: a single export writing every named variable.
#[derive(Debug)]
pub(crate) struct WasmJitObservation {
    module: Vec<u8>,
    #[cfg(target_arch = "wasm32")]
    cache_key: String,
    /// The function-table slot the worker answered, zero until it is asked.
    #[cfg(target_arch = "wasm32")]
    slot: AtomicU32,
}

impl WasmJitObservation {
    pub(crate) fn compile(
        model: &CompiledModel,
        artifact: &CanonicalIrArtifact,
    ) -> WasmJitResult<Self> {
        let plan = crate::jit::plan_builder::build_observation_plan(model, artifact)
            .map_err(|error| WasmJitError::Planning(error.to_string()))?;
        let module = codegen::emit_verified_value_program_set(&[plan.program.borrow()])?;
        Ok(Self {
            #[cfg(target_arch = "wasm32")]
            cache_key: blake3::hash(&module).to_hex().to_string(),
            module,
            #[cfg(target_arch = "wasm32")]
            slot: Default::default(),
        })
    }

    /// The bytes the worker installs.
    #[cfg(test)]
    pub(crate) fn module(&self) -> &[u8] {
        &self.module
    }

    /// Call the export on the frame at `frame_offset` and answer its status,
    /// installing the module when the worker does not hold it.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn call(&self, frame_offset: u32) -> Result<i32, String> {
        call_installed(
            &self.slot,
            || super::install_kernel_module(&self.module, &self.cache_key, 1),
            |slot| super::dispatch_kernel_entry(slot, 0, frame_offset),
        )
    }
}

/// `call` on the slot the module is installed in, zero before it is, with
/// `install` answering a new one: on the first call, and once more when the
/// worker evicted the module since. An eviction during the call itself is an
/// error, since installing again could go on for ever.
#[cfg(any(target_arch = "wasm32", test))]
fn call_installed(
    slot: &AtomicU32,
    install: impl Fn() -> Result<u32, String>,
    call: impl Fn(u32) -> i32,
) -> Result<i32, String> {
    let install = || {
        let installed = install()?;
        slot.store(installed, Ordering::Relaxed);
        Ok::<_, String>(installed)
    };
    let held = match slot.load(Ordering::Relaxed) {
        0 => install()?,
        held => held,
    };
    let status = match call(held) {
        super::WASM_JIT_STATUS_UNKNOWN_KERNEL => call(install()?),
        status => status,
    };
    if status == super::WASM_JIT_STATUS_UNKNOWN_KERNEL {
        return Err("the browser worker evicted the observation module as it was called".into());
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::super::{WASM_JIT_STATUS_OK, WASM_JIT_STATUS_UNKNOWN_KERNEL};
    use super::*;
    use std::cell::RefCell;

    /// A worker holding the slots of `held`, and what it was asked.
    struct Worker {
        held: RefCell<Vec<u32>>,
        installs: RefCell<u32>,
        /// Whether an installed module is gone before it is called.
        evicts: bool,
    }

    impl Worker {
        fn call(&self, slot: &AtomicU32) -> Result<i32, String> {
            call_installed(
                slot,
                || {
                    *self.installs.borrow_mut() += 1;
                    let installed = 10 + *self.installs.borrow();
                    if !self.evicts {
                        self.held.borrow_mut().push(installed);
                    }
                    Ok(installed)
                },
                |slot| {
                    if self.held.borrow().contains(&slot) {
                        WASM_JIT_STATUS_OK
                    } else {
                        WASM_JIT_STATUS_UNKNOWN_KERNEL
                    }
                },
            )
        }
    }

    #[test]
    fn an_evicted_observation_is_installed_again_once() {
        let slot = AtomicU32::new(0);
        let worker = Worker {
            held: Default::default(),
            installs: Default::default(),
            evicts: false,
        };
        for (evict, installs) in [(false, 1), (false, 1), (true, 2), (false, 2)] {
            if evict {
                worker.held.borrow_mut().clear();
            }
            assert_eq!(worker.call(&slot), Ok(WASM_JIT_STATUS_OK));
            assert_eq!(*worker.installs.borrow(), installs);
        }
        let evicting = Worker {
            evicts: true,
            ..worker
        };
        evicting.held.borrow_mut().clear();
        assert!(evicting.call(&slot).unwrap_err().contains("evicted"));
        assert_eq!(*evicting.installs.borrow(), 3, "installed again once");
    }
}
