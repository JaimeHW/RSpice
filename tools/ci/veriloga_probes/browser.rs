//! Browser JIT allocation probe. Build instructions in run_browser.py.
use rspice_veriloga::{RuntimeCompileReport, VerilogACompiler, device::VerilogADevice, wasm_jit};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use wasm_bindgen::prelude::*;

struct Count;
#[global_allocator]
static HEAP: Count = Count;
static REQUESTS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        REQUESTS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

thread_local! {
    static REPORT: RefCell<Option<RuntimeCompileReport>> = const { RefCell::new(None) };
    static INSTANCE: RefCell<Option<VerilogADevice>> = const { RefCell::new(None) };
}

#[wasm_bindgen]
unsafe extern "C" {
    #[wasm_bindgen(js_namespace = globalThis)]
    fn dispatch(name: &str, offset: u32) -> i32;
}

#[unsafe(no_mangle)]
pub extern "C" fn scalar(
    offset: u32,
    op: i32,
    a: i32,
    b: i32,
    c: i64,
    x: f64,
    y: f64,
    z: f64,
    w: f64,
    t: f64,
) -> f64 {
    wasm_jit::eval_op_v1(offset, op, a, b, c, x, y, z, w, t)
}
#[unsafe(no_mangle)]
pub extern "C" fn slice(offset: u32, op: i32, a: i32, b: i32, c: i64, n: i32) -> f64 {
    wasm_jit::eval_op_slice_v1(offset, op, a, b, c, n)
}
#[unsafe(no_mangle)]
pub extern "C" fn unary(op: i32, x: f64) -> f64 {
    wasm_jit::math1_v1(op, x)
}
#[unsafe(no_mangle)]
pub extern "C" fn binary(op: i32, x: f64, y: f64) -> f64 {
    wasm_jit::math2_v1(op, x, y)
}

#[wasm_bindgen]
pub fn prepare(model: u8) -> Vec<u8> {
    let expression = match model {
        0 => "V(p)*V(p)",
        1 => "sin(V(p))",
        2 => "ddt(V(p))",
        _ => unreachable!(),
    };
    let source =
        format!("module probe(p); inout p; electrical p; analog I(p)<+{expression}; endmodule");
    let report = VerilogACompiler::default()
        .compile_runtime(&source, None)
        .unwrap();
    let module = wasm_jit::compile_model_value_module(&report.model, &report.canonical_ir).unwrap();
    let key = module.cache_key().to_owned();
    wasm_jit::install_browser_dispatcher(move |cache, name, offset| {
        assert_eq!(cache, key);
        Ok(dispatch(name, offset))
    });
    REPORT.set(Some(report));
    module.module().bytes().to_vec()
}

#[wasm_bindgen]
pub fn construct(model: u8) {
    let report = REPORT.take().unwrap();
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("X", report.model, &report.canonical_ir, &[1])
            .unwrap();
    assert!(device.fused_stamp_driver_is_active());
    if model == 2 {
        device.try_begin_analysis(2).unwrap();
        device.set_timestep(0.5);
        device.set_time(0.5);
        device.try_stamp(&[1.0], |_, _, _| {}, |_, _| {}).unwrap();
        device.try_advance_state().unwrap();
        device.set_time(1.0);
    }
    INSTANCE.set(Some(device));
}

#[wasm_bindgen]
pub fn component(stack: bool) -> Vec<u32> {
    REQUESTS.store(0, Relaxed);
    BYTES.store(0, Relaxed);
    for _ in 0..1000 {
        if stack {
            std::hint::black_box(Vec::<f64>::with_capacity(8));
        } else {
            std::hint::black_box(rspice_veriloga::vm::VmContext::default());
        }
    }
    let counts = [REQUESTS.load(Relaxed) as u32, BYTES.load(Relaxed) as u32];
    counts.to_vec()
}

#[wasm_bindgen]
pub fn nested(offset: u32) {
    let inner = wasm_jit::WasmJitRuntimeSession::new(rspice_veriloga::vm::VmContext::new(2));
    let (status, session) = wasm_jit::with_runtime_session(offset, inner, || unreachable!());
    assert!(status.unwrap_err().contains("nested"));
    assert_eq!(session.context().voltages.len(), 2);
}

#[wasm_bindgen]
pub fn reject() {
    INSTANCE.with_borrow_mut(|device| {
        let device = device.as_mut().unwrap();
        assert!(
            device
                .try_stamp(&[9.0], |_, _, _| unreachable!(), |_, _| unreachable!())
                .is_err()
        );
    });
}

#[wasm_bindgen]
pub fn run(count: u32, model: u8) -> Vec<u32> {
    INSTANCE.with_borrow_mut(|device| {
        let device = device.as_mut().unwrap();
        REQUESTS.store(0, Relaxed);
        BYTES.store(0, Relaxed);
        for _ in 0..count {
            let mut slope = 0.0;
            let mut rhs = 0.0;
            device
                .try_stamp(&[1.5], |_, _, v| slope += v, |_, v| rhs += v)
                .unwrap();
            let (expected, current) = match model {
                0 => (3.0, 2.25),
                1 => (1.5_f64.cos(), 1.5_f64.sin()),
                2 => (2.0, 1.0),
                _ => unreachable!(),
            };
            assert!((slope - expected).abs() < 1e-12);
            assert!((rhs - (1.5 * expected - current)).abs() < 1e-12);
        }
        let counts = [REQUESTS.load(Relaxed) as u32, BYTES.load(Relaxed) as u32];
        counts.to_vec()
    })
}
