//! Heap accounting for the tests that measure what a run holds.
//!
//! Every allocation goes through [`System`]; a thread measuring itself also
//! counts what it holds, so a test can compare the most heap two runs of a
//! deck held at once. Other threads, and this one when it is not measuring,
//! pay one thread-local read per allocation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// The bytes this thread holds above where its measurement began, and the
    /// most it held, while it measures.
    static HELD: Cell<Option<(isize, isize)>> = const { Cell::new(None) };
}

fn note(bytes: isize) {
    let _ = HELD.try_with(|held| {
        if let Some((now, most)) = held.get() {
            let now = now.saturating_add(bytes);
            held.set(Some((now, most.max(now))));
        }
    });
}

struct Counting;

fn signed(bytes: usize) -> isize {
    isize::try_from(bytes).unwrap_or(isize::MAX)
}

// SAFETY: every operation is forwarded unchanged to `System`; the accounting
// touches only a const-initialised thread-local `Cell` and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(signed(layout.size()));
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(signed(layout.size()));
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note(-signed(layout.size()));
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        note(signed(size) - signed(layout.size()));
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What `operation` returns, and the most heap this thread held at once while
/// it ran, in bytes above what it held when it began.
pub(crate) fn peak_heap<T>(operation: impl FnOnce() -> T) -> (T, usize) {
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            HELD.with(|held| held.set(None));
        }
    }
    HELD.with(|held| {
        assert!(held.get().is_none(), "heap measurements cannot nest");
        held.set(Some((0, 0)));
    });
    let stop = Stop;
    let value = operation();
    let most = HELD.with(|held| held.get().map_or(0, |(_, most)| most));
    drop(stop);
    (value, usize::try_from(most).unwrap_or(0))
}
