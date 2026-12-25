//! Test-only transaction trace. The callback is lazy even in a test build.
//! A trace is per test thread, so running other decks in parallel is safe.
use std::cell::RefCell;
thread_local! {
    static LOG: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

pub(crate) fn record(tick: u64, message: impl FnOnce() -> String) {
    LOG.with_borrow_mut(|log| {
        if let Some(lines) = log {
            lines.push(format!("{tick}: {}", message()));
        }
    });
}

pub(super) fn capture(run: impl FnOnce()) -> Vec<String> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            LOG.take();
        }
    }
    let _reset = Reset;
    assert!(LOG.replace(Some(Vec::new())).is_none());
    run();
    LOG.take().unwrap()
}
