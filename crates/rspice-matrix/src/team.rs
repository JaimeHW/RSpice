//! A few threads that stay ready between short pieces of work.
//!
//! A Newton iteration of a circuit with a thousand transistors has tens of
//! microseconds of work to share, several times over, with serial work in
//! between. A pool that puts its threads to sleep in between spends longer
//! waking them than they then run. A [`WorkerTeam`] belongs to one analysis:
//! its threads watch for the next piece of work for a moment before they
//! sleep, and the caller never waits for one that has not started.

use std::any::Any;
use std::cell::UnsafeCell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long an idle worker watches for work before it sleeps: longer than the
/// serial part of a Newton iteration, short beside anything a user sees.
const WATCH: Duration = Duration::from_micros(500);

/// The number of workers inside the current work, in the low bits of the
/// state; one bit above them says whether more may join, and the rest count
/// the pieces of work begun.
const INSIDE: u64 = 0xFFFF;
const OPEN: u64 = 1 << 16;
const PIECE: u64 = 1 << 17;

type Work = *const (dyn Fn(usize) + Sync);

struct Shared {
    state: AtomicU64,
    /// The next unclaimed task of the current work.
    next: AtomicUsize,
    /// What the workers run: written while the state is closed and empty,
    /// read only by a worker counted inside.
    work: UnsafeCell<Option<(Work, usize)>>,
    asleep: AtomicUsize,
    stop: AtomicBool,
    panic: Mutex<Option<Box<dyn Any + Send>>>,
}

// SAFETY: `work` is the only field that is not `Sync` by itself. It is written
// by the one owner of the team (`WorkerTeam::run` takes `&mut self`) while no
// worker is inside and none can join, and read by workers that joined after
// that write; joining acquires what opening released. The function it points
// to is `Sync`.
unsafe impl Sync for Shared {}
// SAFETY: as above; the pointer is never used outside the call that set it.
unsafe impl Send for Shared {}

/// Threads that share the work of one owner. They start with the first work
/// there is to share, and dropping the team ends them.
pub struct WorkerTeam {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    workers: usize,
}

/// A team that several holders take turns with. The default is no more than
/// the caller.
#[derive(Debug, Clone)]
pub struct SharedTeam(Arc<Mutex<WorkerTeam>>);

impl SharedTeam {
    /// A team of up to `workers`, the caller included.
    pub fn new(workers: usize) -> Self {
        Self(Arc::new(Mutex::new(WorkerTeam::new(workers))))
    }

    /// The team, once no other holder has it.
    pub fn lock(&self) -> MutexGuard<'_, WorkerTeam> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether both are the same team.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for SharedTeam {
    fn default() -> Self {
        Self::new(1)
    }
}

impl std::fmt::Debug for WorkerTeam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerTeam")
            .field("workers", &self.workers())
            .finish()
    }
}

/// Closes the work to newcomers and waits for the workers inside, also when
/// the caller's own share of it panics: they run borrowed code.
struct Finish<'a>(&'a Shared);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.fetch_and(!OPEN, Ordering::AcqRel);
        while state & INSIDE != 0 {
            std::hint::spin_loop();
            state = self.0.state.load(Ordering::Acquire);
        }
    }
}

impl WorkerTeam {
    /// A team of up to `workers`, the caller included.
    pub fn new(workers: usize) -> Self {
        let shared = Arc::new(Shared {
            state: AtomicU64::new(0),
            next: AtomicUsize::new(0),
            work: UnsafeCell::new(None),
            asleep: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            panic: Mutex::new(None),
        });
        Self {
            shared,
            threads: Vec::new(),
            workers: workers.clamp(1, INSIDE as usize),
        }
    }

    /// Threads that may share the work, the caller included.
    pub fn workers(&self) -> usize {
        self.workers
    }

    /// Whether there has been work to share.
    pub fn has_started(&self) -> bool {
        !self.threads.is_empty()
    }

    /// Start the team's threads. Where the system refuses one the team stays
    /// smaller; a team of one runs its work on the caller.
    fn start(&mut self) {
        for index in 1..self.workers {
            let shared = Arc::clone(&self.shared);
            let thread = std::thread::Builder::new()
                .name(format!("rspice-team-{index}"))
                .spawn(move || serve(&shared));
            match thread {
                Ok(thread) => self.threads.push(thread),
                Err(_) => {
                    self.workers = index;
                    return;
                }
            }
        }
    }

    /// Run `task(0)` to `task(tasks - 1)`, each once, on whichever threads are
    /// free, and return when all have finished. A panicking task panics here.
    pub fn run(&mut self, tasks: usize, task: &(dyn Fn(usize) + Sync)) {
        if tasks > 1 && self.threads.is_empty() {
            self.start();
        }
        if self.threads.is_empty() || tasks < 2 {
            (0..tasks).for_each(task);
            return;
        }
        let shared = &*self.shared;
        // One left by a call whose caller panicked too is not this call's.
        *shared.panic.lock().unwrap_or_else(PoisonError::into_inner) = None;
        // SAFETY: only the lifetime changes. `finish` below outlasts every use
        // of the pointer: it is dropped before this call returns or unwinds,
        // and then no worker is inside and none can join.
        let work: Work = unsafe {
            std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), Work>(std::ptr::from_ref(
                task,
            ))
        };
        // SAFETY: the state is closed and empty between calls, so no worker
        // reads this.
        unsafe { *shared.work.get() = Some((work, tasks)) };
        shared.next.store(0, Ordering::Relaxed);
        let finish = Finish(shared);
        shared.state.fetch_add(PIECE | OPEN, Ordering::SeqCst);
        if shared.asleep.load(Ordering::SeqCst) > 0 {
            for thread in &self.threads {
                thread.thread().unpark();
            }
        }
        claim(shared, task, tasks);
        drop(finish);
        let panic = shared
            .panic
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(panic) = panic {
            resume_unwind(panic);
        }
    }

    /// Run `work` once on every element of `items`, sharing them out.
    pub fn for_each_mut<T: Send>(&mut self, items: &mut [T], work: impl Fn(usize, &mut T) + Sync) {
        struct Items<T>(*mut T);
        // SAFETY: the pointer only hands different elements to different
        // threads, which `T: Send` allows.
        unsafe impl<T: Send> Sync for Items<T> {}
        impl<T> Items<T> {
            fn at(&self, index: usize) -> *mut T {
                self.0.wrapping_add(index)
            }
        }
        let count = items.len();
        let items = Items(items.as_mut_ptr());
        self.run(count, &|index| {
            // SAFETY: `run` passes every index below `count` once, so this is
            // the only reference to the element, and `items` stays borrowed
            // until `run` returns.
            work(index, unsafe { &mut *items.at(index) });
        });
    }
}

impl Drop for WorkerTeam {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for thread in self.threads.drain(..) {
            thread.thread().unpark();
            // A worker catches its tasks' panics, so it has none of its own.
            let _ = thread.join();
        }
    }
}

fn claim(shared: &Shared, task: &(dyn Fn(usize) + Sync), tasks: usize) {
    loop {
        let index = shared.next.fetch_add(1, Ordering::Relaxed);
        if index >= tasks {
            return;
        }
        task(index);
    }
}

/// One worker's life: join each piece of work it notices in time.
fn serve(shared: &Shared) {
    let mut served = 0;
    while let Some(piece) = next_piece(shared, served) {
        served = piece;
        // SAFETY: this thread is counted inside, so the work is set and stays
        // borrowed until it leaves.
        let (work, tasks) = unsafe { (*shared.work.get()).expect("open work is set") };
        // SAFETY: as above.
        let task = unsafe { &*work };
        let outcome = catch_unwind(AssertUnwindSafe(|| claim(shared, task, tasks)));
        if let Err(panic) = outcome {
            // The rest of the work is abandoned, as the caller will panic.
            shared.next.store(tasks, Ordering::Relaxed);
            *shared.panic.lock().unwrap_or_else(PoisonError::into_inner) = Some(panic);
        }
        shared.state.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Wait for work after `served` and join it. None when the team ends.
fn next_piece(shared: &Shared, served: u64) -> Option<u64> {
    let mut idle_since: Option<Instant> = None;
    let mut spins = 0_u32;
    loop {
        let state = shared.state.load(Ordering::Acquire);
        let piece = state / PIECE;
        if state & OPEN != 0 && piece != served {
            if shared
                .state
                .compare_exchange_weak(state, state + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some(piece);
            }
            continue;
        }
        if shared.stop.load(Ordering::Relaxed) {
            return None;
        }
        std::hint::spin_loop();
        spins = spins.wrapping_add(1);
        if !spins.is_multiple_of(64) {
            continue;
        }
        if idle_since.get_or_insert_with(Instant::now).elapsed() < WATCH {
            continue;
        }
        // Announce the sleep before the last look: the owner opens its work
        // before it asks who is asleep, so one of the two sees the other.
        shared.asleep.fetch_add(1, Ordering::SeqCst);
        let state = shared.state.load(Ordering::SeqCst);
        let waiting = state & OPEN != 0 && state / PIECE != served;
        if !waiting && !shared.stop.load(Ordering::SeqCst) {
            std::thread::park();
        }
        shared.asleep.fetch_sub(1, Ordering::SeqCst);
        idle_since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every task runs once, whoever takes it, over pieces that follow each
    /// other at once and pieces that find the workers asleep.
    #[test]
    fn a_team_runs_every_task_once() {
        for workers in [1, 2, 5] {
            let mut team = WorkerTeam::new(workers);
            assert_eq!(team.workers(), workers);
            let mut counts = vec![0_usize; 97];
            for round in 0..2000 {
                if round % 500 == 499 {
                    std::thread::sleep(WATCH * 5);
                }
                team.for_each_mut(&mut counts, |index, count| *count += index + 1);
            }
            for (index, &count) in counts.iter().enumerate() {
                assert_eq!(count, 2000 * (index + 1), "{workers} workers");
            }
        }
    }

    /// A task's panic reaches the caller after the others have let go of what
    /// they borrow, and the team serves the next piece.
    #[test]
    fn a_panicking_task_panics_in_the_caller_and_leaves_the_team_usable() {
        let mut team = WorkerTeam::new(4);
        for bad in [0, 7, 63] {
            let mut seen = vec![false; 64];
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                team.for_each_mut(&mut seen, |index, seen| {
                    assert!(index != bad, "task {bad}");
                    *seen = true;
                });
            }));
            assert!(outcome.is_err());
            assert!(!seen[bad]);
            team.for_each_mut(&mut seen, |_, seen| *seen = true);
            assert!(seen.iter().all(|&seen| seen));
        }
    }
}
