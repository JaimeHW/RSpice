//! Opt-in, per-thread allocation accounting for integration-test binaries.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default)]
pub struct AllocationStats {
    pub calls: usize,
    pub bytes: usize,
    live: usize,
    pub peak: usize,
}

thread_local! {
    static ALLOCATION_BYTES: Cell<Option<AllocationStats>> = const { Cell::new(None) };
}

struct CountingAllocator;

fn count(released: usize, bytes: usize) {
    let _ = ALLOCATION_BYTES.try_with(|counter| {
        if let Some(mut stats) = counter.get() {
            stats.calls += usize::from(bytes > 0);
            stats.bytes = stats.bytes.saturating_add(bytes);
            stats.live = stats.live.saturating_sub(released).saturating_add(bytes);
            stats.peak = stats.peak.max(stats.live);
            counter.set(Some(stats));
        }
    });
}

// SAFETY: Every operation is forwarded unchanged to System; accounting uses
// only nonallocating thread-local Cell operations.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(0, layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(0, layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(layout.size(), 0);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(layout.size(), size);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Count requested bytes, including reallocations, only during this operation.
pub fn measured<T>(operation: impl FnOnce() -> T) -> (T, usize) {
    let (result, stats) = measured_stats(operation);
    (result, stats.bytes)
}

/// Peak live bytes are meaningful for a single-threaded operation that only
/// frees allocations it made itself. Reallocation replaces the original size.
pub fn measured_stats<T>(operation: impl FnOnce() -> T) -> (T, AllocationStats) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ALLOCATION_BYTES.with(|counter| counter.set(None));
        }
    }
    ALLOCATION_BYTES.with(|counter| {
        assert!(
            counter.get().is_none(),
            "allocation measurements cannot nest"
        );
        counter.set(Some(AllocationStats::default()));
    });
    let _reset = Reset;
    let result = operation();
    let bytes = ALLOCATION_BYTES.with(|counter| counter.get().unwrap());
    (result, bytes)
}
