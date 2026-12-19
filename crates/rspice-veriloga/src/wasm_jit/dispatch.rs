//! Synchronous bridge from the primary solver module to installed secondary modules.

use std::cell::RefCell;

type BrowserDispatcher = dyn Fn(&str, &str, u32) -> Result<i32, String>;

/// The worker's synchronous install of a module of compiled expressions:
/// its bytes, cache key, kernel count, ABI version and emitter version, to
/// the handle its calls name.
type KernelInstaller = dyn Fn(&[u8], &str, u32, u32, u32) -> Result<u32, String>;

/// The worker's end of a run whose kernel call broke the contract: it throws
/// the message to the worker, which answers it as the run's error.
pub type KernelFailure = fn(&str) -> !;

thread_local! {
    static BROWSER_DISPATCHER: RefCell<Option<Box<BrowserDispatcher>>> = const { RefCell::new(None) };
    static KERNEL_INSTALLER: RefCell<Option<Box<KernelInstaller>>> = const { RefCell::new(None) };
    static KERNEL_FAILURE: std::cell::Cell<Option<KernelFailure>> =
        const { std::cell::Cell::new(None) };
}

/// Install the worker's installer of compiled behavioural expressions.
/// `install` compiles and instantiates a module synchronously, as a
/// dedicated worker may, so kernels compile when the solver compiles them,
/// at a circuit build or during an analysis, as they do natively. It places
/// the module's kernels, in order, in fresh slots of this module's function
/// table and answers the first slot: the solver then calls a kernel
/// directly, without leaving WebAssembly, because an expression is evaluated
/// far more often than a model entry, and cheaply. A slot whose module the
/// worker evicted holds a function answering
/// [`super::WASM_JIT_STATUS_UNKNOWN_KERNEL`], and a module installed again
/// returns to its own slots, so a call never reaches another module's
/// kernel. `fail` ends a run whose kernel call broke the contract, with the
/// message.
///
/// Installation replaces any previous pair after a worker package reload.
pub fn install_browser_kernel_installer(
    install: impl Fn(&[u8], &str, u32, u32, u32) -> Result<u32, String> + 'static,
    fail: KernelFailure,
) {
    KERNEL_INSTALLER.with(|slot| *slot.borrow_mut() = Some(Box::new(install)));
    KERNEL_FAILURE.with(|slot| slot.set(Some(fail)));
}

/// Whether the worker installs modules of compiled expressions: it does once
/// its WebAssembly JIT qualified. A host without one keeps the evaluator, as
/// every unqualified host does.
pub(crate) fn kernel_installer_present() -> bool {
    KERNEL_INSTALLER.with(|slot| slot.borrow().is_some())
}

/// End the run: a kernel call broke the contract, as `message` says.
#[cold]
pub(crate) fn fail_kernel_call(message: &str) -> ! {
    match KERNEL_FAILURE.with(std::cell::Cell::get) {
        Some(fail) => fail(message),
        None => panic!("{message}"),
    }
}

/// Install `module`, of `kernels` compiled expressions and identified by
/// `cache_key`, in the worker now, and answer the function-table slot of its
/// first kernel.
pub(crate) fn install_kernel_module(
    module: &[u8],
    cache_key: &str,
    kernels: u32,
) -> Result<u32, String> {
    KERNEL_INSTALLER.with(|slot| {
        let slot = slot.borrow();
        let install = slot
            .as_ref()
            .ok_or_else(|| "the browser's kernel installer is not installed".to_owned())?;
        install(
            module,
            cache_key,
            kernels,
            super::WASM_JIT_ABI_VERSION,
            super::WASM_JIT_EMITTER_VERSION,
        )
    })
}

/// Call kernel `index` of the module whose first kernel sits in function
/// table slot `handle`, on the frame at `frame_offset`, answering its status.
#[inline]
pub(crate) fn dispatch_kernel_entry(handle: u32, index: u32, frame_offset: u32) -> i32 {
    type Kernel = extern "C" fn(u32) -> i32;
    let slot = handle
        .checked_add(index)
        .expect("a kernel module's slots lie inside the function table") as usize;
    // SAFETY: on WebAssembly a function pointer is its function-table slot,
    // and the installer answered `handle` with the module's kernels, or the
    // unknown-kernel answer of an evicted module, in the slots from there,
    // each a function of one frame offset to a status. The engine checks
    // the slot and the signature at the call, so even a wrong number traps
    // rather than reaching anything else.
    let kernel = unsafe { std::mem::transmute::<usize, Kernel>(slot) };
    kernel(frame_offset)
}

/// Install the worker-owned synchronous secondary-module dispatcher.
///
/// Installation replaces any previous callback after a worker package reload.
/// The callback receives an authenticated model cache key, exact export name,
/// and primary-memory evaluation-frame offset.
pub fn install_browser_dispatcher(
    dispatcher: impl Fn(&str, &str, u32) -> Result<i32, String> + 'static,
) {
    BROWSER_DISPATCHER.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(dispatcher));
    });
}

pub(crate) fn dispatch_model_entry(
    cache_key: &str,
    export_name: &str,
    frame_offset: u32,
) -> Result<i32, String> {
    super::run_models::refuse_while_collecting(cache_key, export_name)?;
    BROWSER_DISPATCHER.with(|slot| {
        let slot = slot.borrow();
        let dispatcher = slot
            .as_ref()
            .ok_or_else(|| "browser WASM JIT dispatcher is not installed".to_owned())?;
        dispatcher(cache_key, export_name, frame_offset)
    })
}
