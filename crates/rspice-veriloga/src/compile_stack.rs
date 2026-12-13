//! The stack the compiler's recursive phases run on.
//!
//! Parsing, semantic analysis, lowering and code generation recurse over the
//! syntax tree. The parser bounds that tree's depth
//! ([`crate::parser::MAX_STATEMENT_NESTING`] and its neighbours), but a tree at
//! those bounds still needs more stack than a caller's thread may have: a
//! spawned thread gets 2 MiB, a Windows main thread 1 MiB, and unoptimized
//! frames are several times larger than optimized ones. So the compiler runs
//! those phases on a thread of its own, sized for the bounds in every profile,
//! whatever thread called it.

use std::cell::{Cell, RefCell};
use std::panic::AssertUnwindSafe;
use std::sync::Mutex;

use smol_str::SmolStr;

use crate::error::{CompileError, CompileResult};
use crate::source::Span;

/// Address space reserved for a compile thread's stack. Pages are committed
/// only as they are touched, so a shallow model costs no more than it did on
/// the caller's stack. The built-in generator runs the same phases on the same
/// reservation.
const COMPILE_STACK_BYTES: usize = 256 * 1024 * 1024;

thread_local! {
    static ON_COMPILE_STACK: Cell<bool> = const { Cell::new(false) };
    /// What the compile on this thread is reading, for the error a fault in
    /// the compiler becomes.
    static READING: RefCell<Reading> = const {
        RefCell::new(Reading {
            module: None,
            span: None,
        })
    };
}

/// The module a compile is reading, and the statement or declaration in it.
struct Reading {
    module: Option<SmolStr>,
    span: Option<Span>,
}

/// Note that the compile on this thread has started on module `name`.
pub(crate) fn reading_module(name: &SmolStr, span: Span) {
    READING.with_borrow_mut(|reading| {
        reading.module = Some(name.clone());
        reading.span = Some(span);
    });
}

/// Note that the compile on this thread has reached `span`.
pub(crate) fn reading_at(span: Span) {
    READING.with_borrow_mut(|reading| reading.span = Some(span));
}

/// The error a panic of the compile on this thread becomes: the compile ends
/// with one error at what it was reading, and its caller (a check that runs
/// as the source is typed, a run) carries on.
fn fault() -> CompileError {
    READING.with_borrow_mut(|reading| CompileError::Fault {
        module: reading.module.take().map(String::from),
        span: reading.span.take(),
    })
}

/// Run `work`, turning a panic in it into [`fault`].
fn caught<T>(work: impl FnOnce() -> CompileResult<T>) -> CompileResult<T> {
    READING.with_borrow_mut(|reading| {
        reading.module = None;
        reading.span = None;
    });
    std::panic::catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(fault()))
}

/// Run `work` on a compile thread, or inline when already on one.
///
/// A panic in `work` ends it with one error naming the module and the line
/// it was reading. Where threads cannot be spawned (a browser build has
/// none), `work` runs inline on the caller's stack, which the parser's
/// bounds are chosen to fit.
pub(crate) fn run<T: Send>(work: impl FnOnce() -> CompileResult<T> + Send) -> CompileResult<T> {
    if ON_COMPILE_STACK.get() {
        return work();
    }
    let work = Mutex::new(Some(work));
    let take = || {
        work.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("compile work runs once")
    };
    // The caller's abort hook goes with the work: a constant function or a
    // loop the phases evaluate (a generate bound, a parameter's value) stops
    // with the caller's run or job, not only at the next phase.
    rspice_veriloga_runtime::loop_abort::with_current_hook(|hook| {
        std::thread::scope(|scope| {
            let spawned = std::thread::Builder::new()
                .name("rspice-veriloga-compile".to_owned())
                .stack_size(COMPILE_STACK_BYTES)
                .spawn_scoped(scope, || {
                    ON_COMPILE_STACK.set(true);
                    caught(|| rspice_veriloga_runtime::loop_abort::with_hook(hook, take()))
                });
            match spawned {
                Ok(thread) => thread.join().unwrap_or_else(|_| Err(fault())),
                Err(_) => caught(take()),
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_runs_once_on_one_compile_thread_and_nested_work_stays_on_it() {
        let outer = run(|| {
            let outer = std::thread::current().id();
            let inner = run(|| Ok(std::thread::current().id()))?;
            Ok((outer, inner))
        })
        .unwrap();
        assert_eq!(outer.0, outer.1);
        assert_ne!(outer.0, std::thread::current().id());
    }

    #[test]
    fn the_callers_abort_hook_reaches_the_compile_thread() {
        use rspice_veriloga_runtime::loop_abort::{aborted, with_hook};
        assert!(!run(|| Ok(aborted())).unwrap());
        assert!(with_hook(&|| true, || run(|| Ok(aborted()))).unwrap());
    }

    #[test]
    fn a_panic_in_the_work_is_one_error_at_what_it_was_reading() {
        let span = Span::new(crate::source::SourceId::new(0), 7, 9);
        let error = run(|| -> CompileResult<()> {
            reading_module(&SmolStr::new("amp"), Span::new(span.source, 0, 1));
            reading_at(span);
            panic!("compile work failed")
        })
        .expect_err("the panic must end the compile with an error");
        assert!(matches!(
            &error,
            CompileError::Fault { module: Some(module), span: Some(at) }
                if module == "amp" && *at == span
        ));
        // The thread that asked carries on and can compile again.
        assert_eq!(run(|| Ok(1)).unwrap(), 1);
    }
}
