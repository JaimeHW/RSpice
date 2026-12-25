//! Share a pending compilation without retaining executable pages after
//! the last user drops the program.

use super::{JitError, JitResult};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

type Identity = [u8; 32];
type Job<T> = OnceLock<JitResult<Arc<T>>>;

enum Entry<T> {
    Building(Weak<Job<T>>),
    Ready(Weak<T>),
}

pub(super) struct Cache<T>(Mutex<HashMap<Identity, Entry<T>>>);

thread_local! {
    static ACTIVE: RefCell<Vec<Identity>> = const { RefCell::new(Vec::new()) };
}

struct ActiveBuild;

impl Drop for ActiveBuild {
    fn drop(&mut self) {
        ACTIVE.with_borrow_mut(|stack| stack.pop());
    }
}

impl<T> Cache<T> {
    pub(super) fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    pub(super) fn get_or_build(
        &self,
        identity: Identity,
        build: impl FnOnce() -> JitResult<T>,
    ) -> JitResult<Arc<T>> {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Entry::Ready(program)) = entries.get(&identity)
            && let Some(program) = program.upgrade()
        {
            return Ok(program);
        }
        let pending = match entries.get(&identity) {
            Some(Entry::Building(job)) => job.upgrade(),
            _ => None,
        };
        let compile = || {
            ACTIVE.with_borrow_mut(|stack| stack.push(identity));
            let _guard = ActiveBuild;
            build().map(Arc::new)
        };
        let job = if let Some(job) = pending {
            drop(entries);
            // A nested compiler never waits for another compiler. In
            // particular, a synchronous host callback must not wait on
            // its own installation or form an A -> B -> A wait cycle.
            let (nested, recursive) =
                ACTIVE.with_borrow(|stack| (!stack.is_empty(), stack.contains(&identity)));
            if recursive {
                return Err(JitError::InternalCompilerError {
                    model: "digital".into(),
                    detail: "recursive compilation of the same digital plan".into(),
                });
            }
            if nested {
                return compile();
            }
            job
        } else {
            entries.retain(|_, entry| match entry {
                Entry::Building(job) => job.strong_count() != 0,
                Entry::Ready(program) => program.strong_count() != 0,
            });
            let job = Arc::new(OnceLock::new());
            entries.insert(identity, Entry::Building(Arc::downgrade(&job)));
            drop(entries);
            job
        };

        // OnceLock releases waiters on unwind. A failed result lives only
        // for this group of callers. The next group can retry immediately.
        job.get_or_init(|| {
            let result = compile();
            let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(program) = &result {
                entries.insert(identity, Entry::Ready(Arc::downgrade(program)));
            } else {
                entries.remove(&identity);
            }
            result
        })
        .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn same_identity_builds_once_and_releases_the_image() {
        let cache = Cache::new();
        let calls = AtomicUsize::new(0);
        let start = Barrier::new(4);
        let programs = std::thread::scope(|scope| {
            let threads = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        cache
                            .get_or_build([1; 32], || Ok(calls.fetch_add(1, Ordering::Relaxed)))
                            .unwrap()
                    })
                })
                .collect::<Vec<_>>();
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(programs.iter().all(|p| Arc::ptr_eq(p, &programs[0])));
        let old = Arc::downgrade(&programs[0]);
        drop(programs);
        assert!(old.upgrade().is_none());
        for n in 2..64 {
            cache.get_or_build([n; 32], || Ok(1)).unwrap();
        }
        assert_eq!(cache.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn distinct_compilations_progress_independently_and_recursion_does_not_block() {
        let cache = Cache::new();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                cache.get_or_build([2; 32], || {
                    tx.send(()).unwrap();
                    Ok(2)
                })
            });
            let first = cache.get_or_build([1; 32], || {
                rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                assert!(cache.get_or_build([1; 32], || Ok(9)).is_err());
                Ok(1)
            });
            assert_eq!(*first.unwrap(), 1);
            assert_eq!(*other.join().unwrap().unwrap(), 2);
        });
    }

    #[test]
    fn failed_or_unwound_compilation_does_not_poison_a_later_attempt() {
        let cache = Cache::new();
        let result = cache.get_or_build([1; 32], || Err(JitError::OutOfMemory { bytes: 1 }));
        assert!(matches!(result, Err(JitError::OutOfMemory { bytes: 1 })));
        assert!(
            std::panic::catch_unwind(|| cache.get_or_build([1; 32], || panic!("cancelled")))
                .is_err()
        );
        assert_eq!(*cache.get_or_build([1; 32], || Ok(7)).unwrap(), 7);
    }
}
