//! Process-wide cooperative abort.
//!
//! Ctrl-C and `--timeout` share one flag that the engine polls during long
//! analyses (transient and DC sweeps check it via `run_*_with_abort`). The
//! first interrupt requests a clean stop at the next safe point; a second
//! interrupt force-quits. The recorded reason maps to the conventional exit
//! codes: 130 for an interrupt, 124 for a timeout.
//!
//! The same flag is the completion latch. A run that ends under its own power
//! claims the flag as [`COMPLETE`], which is what stops the timeout thread
//! from announcing a cancellation for a run that had already finished: the
//! timer only speaks when its own claim wins, and a claim can only win while a
//! run is still in progress.
//!
//! The timer is retired as well as latched out. [`TimeoutGuard`] wakes it and
//! joins it, so the only thread this module starts is bounded by the region it
//! was armed for and no sleeper is left running through process teardown.

use rspice_core::abort_signal::AbortSignal;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const NONE: u8 = 0;
const INTERRUPT: u8 = 1;
const TIMEOUT: u8 = 2;
/// The cancellable region ended without being cancelled. Terminal, like the
/// two abort reasons: nothing may claim the flag afterwards.
const COMPLETE: u8 = 3;

/// Whether the run publishes its results once, as one set.
static PUBLISHES_ONCE: AtomicBool = AtomicBool::new(false);

static STATE: AtomicU8 = AtomicU8::new(NONE);
// Like STATE, the command's timeout region is one-shot. Polling this absolute
// deadline does not depend on when the operating system starts the timer thread.
static DEADLINE: OnceLock<Instant> = OnceLock::new();
// The completion latch must not make repeated Ctrl-C ineffective during
// final diagnostics or other blocking work after the cancellable region.
static INTERRUPT_SEEN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    Interrupt,
    Timeout,
}

/// Claim the shared flag for `value`, reporting whether this caller won.
///
/// The flag is single-assignment: the first claim wins and every later one is
/// refused, so a timeout firing after Ctrl-C cannot change the exit code and
/// neither can announce anything about a run that already completed.
fn claim(state: &AtomicU8, value: u8) -> bool {
    state
        .compare_exchange(NONE, value, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

/// Request a cooperative stop, returning whether the handler must force exit.
/// Keep interrupt history separate from the run's immutable outcome: a first
/// interrupt after completion leaves the outcome intact, but a second must
/// still let the user terminate a process stuck in final bookkeeping.
fn should_force_exit_on_interrupt(state: &AtomicU8, interrupt_seen: &AtomicBool) -> bool {
    if interrupt_seen.swap(true, Ordering::SeqCst) {
        return true;
    }
    !claim(state, INTERRUPT) && state.load(Ordering::SeqCst) != COMPLETE
}

/// End the cancellable region before publishing its verdict. Polling first
/// covers deadlines whose timer thread has not yet run. If the timer or
/// Ctrl-C wins the race with completion, retain its reason in every receipt.
pub fn finish() -> Option<AbortReason> {
    polled_state();
    claim(&STATE, COMPLETE);
    reason()
}

/// Note that the run publishes its results once, as one set.
pub fn publishes_once() {
    PUBLISHES_ONCE.store(true, Ordering::Relaxed);
}

/// The recorded abort reason, if any, asked right before a set of results is
/// published. Where that set is all the run publishes, the run ends here: a
/// deadline that expires while the files are put in place would report a
/// timeout of a run whose results are there.
pub fn before_publication() -> Option<AbortReason> {
    if PUBLISHES_ONCE.load(Ordering::Relaxed) {
        finish()
    } else {
        reason()
    }
}

/// The recorded abort reason, if any.
pub fn reason() -> Option<AbortReason> {
    match polled_state() {
        INTERRUPT => Some(AbortReason::Interrupt),
        TIMEOUT => Some(AbortReason::Timeout),
        _ => None,
    }
}

fn claim_expired_deadline(state: &AtomicU8, deadline: Instant, now: Instant) -> bool {
    now >= deadline && claim(state, TIMEOUT)
}

#[inline]
fn polled_state() -> u8 {
    let state = STATE.load(Ordering::Relaxed);
    if state == NONE
        && let Some(deadline) = DEADLINE.get()
    {
        claim_expired_deadline(&STATE, *deadline, Instant::now());
        STATE.load(Ordering::Relaxed)
    } else {
        state
    }
}

/// Abort signal handed to the engine: aborted once a reason is recorded.
///
/// A completed run is not an aborted one, so [`COMPLETE`] reads as "keep
/// going" — anything still running after the latch closes (final artifact
/// bookkeeping, for instance) must not be told to stop.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessAbort;

impl AbortSignal for ProcessAbort {
    #[inline]
    fn is_aborted(&self) -> bool {
        matches!(polled_state(), INTERRUPT | TIMEOUT)
    }

    fn abort_reason(&self) -> rspice_core::AbortReason {
        process_abort_reason()
    }

    fn observes_transient_samples(&self) -> bool {
        false
    }
}

/// The engine's view of why this process is stopping.
///
/// The engine's inner loops raise a reason-free stop because only the owner of
/// the flag knows what set it. This is that owner, so the reason it records is
/// what re-labels a propagated stop as a cancellation or an expired budget.
/// No recorded reason means nothing asked for a stop, and a stop that arrives
/// anyway is treated as a cancellation.
pub fn process_abort_reason() -> rspice_core::AbortReason {
    match reason() {
        Some(AbortReason::Timeout) => rspice_core::AbortReason::TimeLimit,
        Some(AbortReason::Interrupt) | None => rspice_core::AbortReason::Cancelled,
    }
}

/// Abort signal that also drives a progress bar from the engine's
/// completed-fraction reports.
pub struct ProgressAbort<'a> {
    bar: &'a indicatif::ProgressBar,
}

impl<'a> ProgressAbort<'a> {
    /// `bar` should have a length of [`Self::SCALE`].
    pub const SCALE: u64 = 1000;

    pub fn new(bar: &'a indicatif::ProgressBar) -> Self {
        Self { bar }
    }
}

impl AbortSignal for ProgressAbort<'_> {
    #[inline]
    fn is_aborted(&self) -> bool {
        matches!(polled_state(), INTERRUPT | TIMEOUT)
    }

    fn abort_reason(&self) -> rspice_core::AbortReason {
        process_abort_reason()
    }

    fn observes_transient_samples(&self) -> bool {
        false
    }

    fn observe_progress(&self, fraction: f64) {
        self.bar
            .set_position((fraction * Self::SCALE as f64) as u64);
    }
}

/// Install the Ctrl-C handler. Safe to call once per process; errors are
/// ignored (the default handler then terminates the process, which is the
/// pre-existing behavior).
#[cfg(not(windows))]
pub fn install_interrupt_handler() {
    let _ = ctrlc::set_handler(|| {
        if should_force_exit_on_interrupt(&STATE, &INTERRUPT_SEEN) {
            // Second interrupt: the user wants out now.
            std::process::exit(130);
        }
    });
}

/// Windows already dispatches console-control callbacks on a system-managed
/// thread. Register directly instead of asking `ctrlc` to allocate a
/// semaphore and permanently spawn another waiter thread for every short CLI
/// invocation.
#[cfg(windows)]
pub fn install_interrupt_handler() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    // SAFETY: `windows_console_control_handler` has the required static
    // `PHANDLER_ROUTINE` ABI and accesses only process-lifetime atomics.
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(windows_console_control_handler), 1);
    }
}

#[cfg(windows)]
unsafe extern "system" fn windows_console_control_handler(control_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};

    if !matches!(control_type, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        return 0;
    }
    if should_force_exit_on_interrupt(&STATE, &INTERRUPT_SEEN) {
        std::process::exit(130);
    }
    1
}

/// Latch a timer thread can wait on and its owner can release early.
type RetireLatch = (Mutex<bool>, Condvar);

/// Wait until `deadline` unless the latch is released first, then try to claim
/// `state` for the timeout.
///
/// Returns whether this timer is the caller that must announce the timeout:
/// `true` only when the deadline arrived while a run was still in progress.
/// A retired timer, a run that finished first, and a run already stopping for
/// Ctrl-C all return `false`, so exactly one message can ever be printed.
fn await_deadline(state: &AtomicU8, deadline: Instant, latch: &RetireLatch) -> bool {
    let (retired, wake) = latch;
    // A poisoned latch means the owner panicked while retiring the timer; the
    // run is over either way, so the timer stays silent.
    let Ok(guard) = retired.lock() else {
        return false;
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let Ok((guard, elapsed)) = wake.wait_timeout_while(guard, remaining, |retired| !*retired)
    else {
        return false;
    };
    // Release the latch before claiming, so retiring the timer never waits on
    // this thread's diagnostic.
    drop(guard);
    elapsed.timed_out() && claim(state, TIMEOUT)
}

/// The armed timer and the latch that retires it.
struct Timer {
    latch: Arc<RetireLatch>,
    thread: std::thread::JoinHandle<()>,
}

/// Closes the completion latch and retires the timer when the cancellable
/// region ends.
///
/// Hold one for exactly as long as `--timeout` is allowed to cancel work.
/// Dropping it claims the shared flag, so a run that finished on its own
/// refuses a later timeout claim, and then wakes and joins the timer thread,
/// so no thread armed for the region outlives it.
#[must_use = "the timeout stays armed only while its guard is alive"]
pub struct TimeoutGuard {
    timer: Option<Timer>,
}

impl Drop for TimeoutGuard {
    fn drop(&mut self) {
        claim(&STATE, COMPLETE);
        let Some(timer) = self.timer.take() else {
            return;
        };
        let (retired, wake) = &*timer.latch;
        if let Ok(mut retired) = retired.lock() {
            *retired = true;
        }
        wake.notify_all();
        // The timer either is waiting on the latch it was just released from
        // or is already returning, so this join does not wait out the
        // deadline. A panicked timer is joined just the same.
        let _ = timer.thread.join();
    }
}

/// Arm a representable deadline. The command's normal error renderer owns the
/// timeout diagnostic, so JSON mode emits exactly one structured failure.
pub fn arm_timeout(seconds: f64) -> Result<TimeoutGuard, crate::cli::CliError> {
    let started = Instant::now();
    let deadline = Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|duration| !duration.is_zero())
        .and_then(|duration| started.checked_add(duration))
        .ok_or_else(|| crate::cli::CliError::InvalidArgument {
            message: "--timeout must be a positive, representable duration".to_string(),
            suggestion: Some("use a smaller positive timeout in seconds".to_string()),
        })?;
    DEADLINE
        .set(deadline)
        .map_err(|_| crate::cli::CliError::InternalError {
            message: "the process timeout region is already armed".into(),
        })?;
    let latch: Arc<RetireLatch> = Arc::new((Mutex::new(false), Condvar::new()));
    let waited = Arc::clone(&latch);
    let thread = std::thread::Builder::new()
        .name("rspice-timeout".into())
        .spawn(move || {
            await_deadline(&STATE, deadline, &waited);
        })
        .map_err(|error| {
            claim(&STATE, COMPLETE);
            crate::cli::CliError::from(error)
        })?;
    Ok(TimeoutGuard {
        timer: Some(Timer { latch, thread }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_an_expired_deadline_does_not_need_a_timer_thread() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(1);
        let state = AtomicU8::new(NONE);
        assert!(!claim_expired_deadline(&state, deadline, started));
        assert_eq!(state.load(Ordering::SeqCst), NONE);
        assert!(claim_expired_deadline(&state, deadline, deadline));
        assert_eq!(state.load(Ordering::SeqCst), TIMEOUT);
        for terminal in [COMPLETE, INTERRUPT, TIMEOUT] {
            let state = AtomicU8::new(terminal);
            assert!(!claim_expired_deadline(&state, deadline, deadline));
            assert_eq!(state.load(Ordering::SeqCst), terminal);
        }
    }

    #[test]
    fn repeated_interrupts_force_exit_even_after_completion() {
        for initial in [NONE, COMPLETE] {
            let state = AtomicU8::new(initial);
            let seen = AtomicBool::new(false);
            assert!(!should_force_exit_on_interrupt(&state, &seen));
            let expected = if initial == NONE { INTERRUPT } else { COMPLETE };
            assert_eq!(state.load(Ordering::SeqCst), expected);
            assert!(should_force_exit_on_interrupt(&state, &seen));
            assert_eq!(state.load(Ordering::SeqCst), expected);
        }
    }

    #[test]
    fn interrupt_force_exits_a_run_already_stopping_for_another_reason() {
        for initial in [TIMEOUT, INTERRUPT] {
            let state = AtomicU8::new(initial);
            let seen = AtomicBool::new(false);
            assert!(should_force_exit_on_interrupt(&state, &seen));
            assert_eq!(state.load(Ordering::SeqCst), initial);
        }
    }

    #[test]
    fn a_completed_run_refuses_a_later_timeout_claim() {
        let state = AtomicU8::new(NONE);
        assert!(claim(&state, COMPLETE));
        assert!(
            !claim(&state, TIMEOUT),
            "a timeout firing after the run completed must not be recorded, so a \
             timer that reached its deadline first prints nothing"
        );
        assert_eq!(state.load(Ordering::SeqCst), COMPLETE);
    }

    #[test]
    fn a_timeout_that_wins_refuses_the_completion_latch() {
        let state = AtomicU8::new(NONE);
        assert!(claim(&state, TIMEOUT));
        assert!(
            !claim(&state, COMPLETE),
            "a run cancelled by its deadline must not overwrite the recorded reason"
        );
        assert_eq!(state.load(Ordering::SeqCst), TIMEOUT);
    }

    /// A deadline no test may reach, so only the retire latch can end a wait.
    const UNREACHABLE_DEADLINE: Duration = Duration::from_secs(3_600);

    fn retire(latch: &RetireLatch) {
        let (retired, wake) = latch;
        *retired.lock().expect("retire latch") = true;
        wake.notify_all();
    }

    #[test]
    fn retiring_the_timer_ends_its_wait_without_claiming_the_flag() {
        let state = AtomicU8::new(NONE);
        let latch: Arc<RetireLatch> = Arc::new((Mutex::new(false), Condvar::new()));
        let waited = Arc::clone(&latch);
        // Retire the timer before it starts waiting, exactly as a run that
        // finishes before its deadline does.
        retire(&latch);

        assert!(
            !await_deadline(&state, Instant::now() + UNREACHABLE_DEADLINE, &waited),
            "a retired timer must not announce a timeout"
        );
        assert_eq!(
            state.load(Ordering::SeqCst),
            NONE,
            "a retired timer must leave the shared flag to the run that retired it"
        );
    }

    #[test]
    fn a_retired_timer_returns_instead_of_outliving_its_run() {
        let state = Arc::new(AtomicU8::new(NONE));
        let latch: Arc<RetireLatch> = Arc::new((Mutex::new(false), Condvar::new()));
        let waited = Arc::clone(&latch);
        let timed = Arc::clone(&state);
        let thread = std::thread::spawn(move || {
            await_deadline(&timed, Instant::now() + UNREACHABLE_DEADLINE, &waited)
        });

        retire(&latch);

        // Joining is the assertion: without the latch this thread would still
        // be sleeping an hour from now, and the process would exit around it.
        assert!(
            !thread.join().expect("join the retired timer"),
            "a retired timer must not announce a timeout"
        );
        assert_eq!(state.load(Ordering::SeqCst), NONE);
    }

    #[test]
    fn an_expired_deadline_claims_the_flag_for_the_timeout() {
        let state = AtomicU8::new(NONE);
        let latch: Arc<RetireLatch> = Arc::new((Mutex::new(false), Condvar::new()));

        assert!(
            await_deadline(&state, Instant::now(), &latch),
            "an expired deadline that wins the claim must announce the timeout"
        );
        assert_eq!(state.load(Ordering::SeqCst), TIMEOUT);
    }

    #[test]
    fn an_expired_deadline_stays_silent_once_the_run_has_completed() {
        let state = AtomicU8::new(NONE);
        let latch: Arc<RetireLatch> = Arc::new((Mutex::new(false), Condvar::new()));
        assert!(claim(&state, COMPLETE));

        assert!(
            !await_deadline(&state, Instant::now(), &latch),
            "a deadline that expires after the run completed must print nothing"
        );
        assert_eq!(state.load(Ordering::SeqCst), COMPLETE);
    }

    #[test]
    fn the_first_abort_reason_wins_over_every_later_claim() {
        let state = AtomicU8::new(NONE);
        assert!(claim(&state, INTERRUPT));
        assert!(!claim(&state, TIMEOUT));
        assert!(!claim(&state, COMPLETE));
        assert_eq!(state.load(Ordering::SeqCst), INTERRUPT);
    }
}
