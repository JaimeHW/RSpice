//! A run's guard on its drive: a write that would take the drive below the reserve pauses the
//! run, every writer of it, until Resume finds room; Resume without room keeps it paused; a run
//! stopped while paused writes on; and a guard that looks again by itself writes on once there is
//! room, saying when it paused and when it went on.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{DiskGuard, FreeSpace, MemoryIo, SegmentIo, Stopped, WatchedIo};

const MIB: u64 = 1 << 20;
const RESERVE: u64 = 64 * MIB;

fn drive(free: &Arc<AtomicU64>) -> FreeSpace {
    let free = Arc::clone(free);
    Arc::new(move || Some(free.load(Ordering::Acquire)))
}

fn never_stopped() -> Stopped {
    Arc::new(|| false)
}

/// A writer of the run on its own thread: it writes `bytes` at the end of a new segment, and says
/// when the write returned.
fn writer(
    guard: &Arc<DiskGuard>,
    free: &Arc<AtomicU64>,
    stopped: Stopped,
    bytes: usize,
) -> (
    std::thread::JoinHandle<std::io::Result<()>>,
    Arc<AtomicBool>,
) {
    let mut io =
        WatchedIo::new(MemoryIo::new(), drive(free)).with_guard(Some((Arc::clone(guard), stopped)));
    let done = Arc::new(AtomicBool::new(false));
    let said = Arc::clone(&done);
    let handle = std::thread::spawn(move || {
        let written = io.write_at(0, &vec![7; bytes]);
        said.store(true, Ordering::Release);
        written
    });
    (handle, done)
}

/// Wait, a while at most, for `ready`.
fn until(ready: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while !ready() {
        if started.elapsed() > Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn a_run_pauses_at_the_reserve_every_writer_of_it_and_resume_writes_on_only_with_room() {
    let free = Arc::new(AtomicU64::new(RESERVE + MIB / 2));
    let guard = Arc::new(DiskGuard::new(drive(&free), RESERVE));
    let (first, first_done) = writer(&guard, &free, never_stopped(), MIB as usize);
    assert!(
        until(|| guard.paused().is_some()),
        "the write past the reserve pauses the run"
    );
    assert_eq!(guard.paused(), Some(RESERVE + MIB / 2));
    // Another writer of the run waits at its next write, whatever it writes.
    let (second, second_done) = writer(&guard, &free, never_stopped(), 1);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!first_done.load(Ordering::Acquire) && !second_done.load(Ordering::Acquire));

    // Resume with the drive still low looks again and stays paused at what it has now.
    free.store(RESERVE + MIB / 4, Ordering::Release);
    assert!(!guard.resume());
    assert_eq!(guard.paused(), Some(RESERVE + MIB / 4));

    free.store(RESERVE + 16 * MIB, Ordering::Release);
    assert!(guard.resume(), "room above the reserve: the run writes on");
    first
        .join()
        .unwrap()
        .expect("the paused write is made, not lost");
    second.join().unwrap().expect("so is the other writer's");
    assert_eq!(guard.paused(), None);
}

#[test]
fn a_run_stopped_while_it_is_paused_writes_on_and_stops() {
    let free = Arc::new(AtomicU64::new(RESERVE));
    let guard = Arc::new(DiskGuard::new(drive(&free), RESERVE));
    let stop = Arc::new(AtomicBool::new(false));
    let stopped: Stopped = {
        let stop = Arc::clone(&stop);
        Arc::new(move || stop.load(Ordering::Acquire))
    };
    let (paused, done) = writer(&guard, &free, stopped, MIB as usize);
    assert!(until(|| guard.paused().is_some()));
    assert!(!done.load(Ordering::Acquire));
    stop.store(true, Ordering::Release);
    assert!(until(|| done.load(Ordering::Acquire)), "Stop ends the wait");
    paused
        .join()
        .unwrap()
        .expect("the drive has room for the write, if not for the reserve");
}

#[test]
fn a_guard_that_looks_again_by_itself_writes_on_once_there_is_room_and_says_so() {
    let free = Arc::new(AtomicU64::new(RESERVE / 2));
    let said = Arc::new(Mutex::new(Vec::new()));
    let guard = Arc::new(
        DiskGuard::new(drive(&free), RESERVE)
            .rechecking_every(Duration::from_millis(10))
            .saying({
                let said = Arc::clone(&said);
                move |paused| said.lock().unwrap().push(paused)
            }),
    );
    let (paused, done) = writer(&guard, &free, never_stopped(), MIB as usize);
    assert!(until(|| guard.paused().is_some()));
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !done.load(Ordering::Acquire),
        "looking again at a low drive keeps it paused"
    );
    free.store(RESERVE * 2, Ordering::Release);
    assert!(
        until(|| done.load(Ordering::Acquire)),
        "the run writes on by itself"
    );
    paused.join().unwrap().unwrap();
    assert_eq!(*said.lock().unwrap(), [Some(RESERVE / 2), None]);
}
