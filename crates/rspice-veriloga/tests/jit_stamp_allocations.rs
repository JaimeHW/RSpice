//! Keep this as a single-test binary. The allocator counts process-wide calls.
#![cfg(all(feature = "native", not(target_arch = "wasm32")))]

mod support;
use rspice_veriloga::vm::VerilogAEvaluationMode;
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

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

fn measure(label: &str, budget: usize, mut op: impl FnMut()) {
    for _ in 0..16 {
        op();
    }
    let now = std::time::Instant::now();
    REQUESTS.store(0, Relaxed);
    BYTES.store(0, Relaxed);
    for _ in 0..1000 {
        op();
    }
    let elapsed = now.elapsed();
    let result = (REQUESTS.load(Relaxed), BYTES.load(Relaxed));
    println!(
        "{label} over 1,000 iterations: {} allocator requests, {} bytes requested in {elapsed:?}",
        result.0, result.1
    );
    assert!(result.0 <= budget, "{label} exceeded {budget} requests");
}

#[test]
fn host_allocation_counts() {
    let fixture = support::DeviceFixture::compile(
        "module simple(p,n); inout p,n; electrical p,n; analog I(p,n)<+ V(p,n)*V(p,n); endmodule",
    );
    let mut dev = fixture.device("X", &[1, 0]);
    measure("native try_stamp", 0, || {
        dev.try_stamp(
            black_box(&[1.0]),
            |r, c, v| {
                black_box((r, c, v));
            },
            |r, v| {
                black_box((r, v));
            },
        )
        .unwrap();
    });
    measure("native StaticDaeProbe", 4000, || {
        dev.try_stamp_with_mode(
            black_box(&[1.0]),
            |r, c, v| {
                black_box((r, c, v));
            },
            |r, v| {
                black_box((r, v));
            },
            VerilogAEvaluationMode::StaticDaeProbe,
        )
        .unwrap();
    });
    // A stamp callback may probe a different device while the first still
    // owns its scratch image. Both must retain their own voltages and Jacobian.
    let mut nested = fixture.device("Y", &[1, 0]);
    for _ in 0..2 {
        let mut outer_slope = 0.0;
        let mut inner_slope = 0.0;
        dev.try_stamp_with_mode(
            &[2.0],
            |_, _, slope| {
                outer_slope += slope;
                nested
                    .try_stamp_with_mode(
                        &[3.0],
                        |_, _, value| inner_slope += value,
                        |_, _| {},
                        VerilogAEvaluationMode::StaticDaeProbe,
                    )
                    .unwrap();
            },
            |_, _| {},
            VerilogAEvaluationMode::StaticDaeProbe,
        )
        .unwrap();
        assert_eq!((outer_slope, inner_slope), (4.0, 6.0));
    }
}
