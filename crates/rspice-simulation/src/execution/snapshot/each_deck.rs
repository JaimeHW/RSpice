//! One piece of work on each distinct deck of a run, several at once.
//!
//! Preparing a run reads every deck its tasks execute twice: to bind what
//! each saves, and to build it as the engine will. A Monte Carlo run has a
//! deck for every trial, and on a process kit each takes most of a second to
//! parse, so one after another they were most of the wait between pressing
//! Run and the first result.

use rspice_core::abort_signal::AbortSignal;

/// `work` on each of `decks`, as many at once as `at_once` says, with
/// `ended` told on this thread of each, by its index, as it ends. What they
/// gave is in the order of `decks`.
///
/// A refusal ends the pass: no later deck is begun, and the pass refuses
/// with the first in the order of `decks`, as one taking them in turn would.
/// A constant function or a loop the work evaluates asks `abort`, as on the
/// thread that prepares the run.
pub(super) fn each_deck<D: Send, R: Send, E: Send>(
    decks: Vec<D>,
    at_once: usize,
    abort: &dyn AbortSignal,
    work: impl Fn(D) -> Result<R, E> + Sync,
    mut ended: impl FnMut(usize),
) -> Result<Vec<R>, E> {
    #[cfg(not(target_arch = "wasm32"))]
    if at_once.min(decks.len()) > 1 {
        return on_threads(decks, at_once, abort, &work, ended);
    }
    let _ = (at_once, abort);
    decks
        .into_iter()
        .enumerate()
        .map(|(index, deck)| {
            let given = work(deck)?;
            ended(index);
            Ok(given)
        })
        .collect()
}

/// The threads are the pass's own. Those the tasks of a run share may each
/// be held for hours by a run already solving, and the run being prepared
/// would wait for one.
#[cfg(not(target_arch = "wasm32"))]
fn on_threads<D: Send, R: Send, E: Send>(
    decks: Vec<D>,
    at_once: usize,
    abort: &dyn AbortSignal,
    work: &(impl Fn(D) -> Result<R, E> + Sync),
    mut ended: impl FnMut(usize),
) -> Result<Vec<R>, E> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError, mpsc};

    let mut given: Vec<Option<Result<R, E>>> = decks.iter().map(|_| None).collect();
    let threads = at_once.min(decks.len());
    let waiting = Mutex::new(decks.into_iter().enumerate());
    let refused = AtomicBool::new(false);
    // Each thread takes the next deck, so the decks begun are always the
    // first of them, and a refusal leaves unread only decks after it.
    let take_decks = |results: mpsc::Sender<(usize, Result<R, E>)>| {
        rspice_core::engine::with_loop_abort(abort, || {
            while !refused.load(Ordering::Relaxed) {
                let next = waiting
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .next();
                let Some((index, deck)) = next else {
                    break;
                };
                let result = work(deck);
                if result.is_err() {
                    refused.store(true, Ordering::Relaxed);
                }
                if results.send((index, result)).is_err() {
                    break;
                }
            }
        });
    };
    std::thread::scope(|scope| {
        let (sender, results) = mpsc::channel();
        let started = (0..threads)
            .filter(|index| {
                let sender = sender.clone();
                std::thread::Builder::new()
                    .name(format!("rspice-deck-{index}"))
                    .spawn_scoped(scope, || take_decks(sender))
                    .is_ok()
            })
            .count();
        if started == 0 {
            take_decks(sender);
        } else {
            drop(sender);
        }
        for (index, result) in results {
            if result.is_ok() {
                ended(index);
            }
            given[index] = Some(result);
        }
    });
    given.into_iter().flatten().collect()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rspice_core::NoAbort;
    use std::sync::Barrier;

    #[test]
    fn decks_are_worked_on_at_once_and_given_in_their_order() {
        let together = Barrier::new(3);
        let mut ended = Vec::new();
        let given = each_deck(
            vec![0, 1, 2],
            8,
            &NoAbort,
            |deck: usize| {
                together.wait();
                Ok::<_, ()>(deck * 10)
            },
            |index| ended.push(index),
        );
        assert_eq!(given, Ok(vec![0, 10, 20]));
        ended.sort_unstable();
        assert_eq!(ended, [0, 1, 2]);
    }

    #[test]
    fn the_first_refusal_in_the_decks_order_is_the_passs() {
        // Deck 2 refuses first; deck 1, begun before it, refuses after.
        let later = Barrier::new(2);
        let given = each_deck(
            (0..64).collect(),
            3,
            &NoAbort,
            |deck: usize| match deck {
                0 => Ok(()),
                1 => {
                    later.wait();
                    Err(1)
                }
                2 => {
                    later.wait();
                    Err(2)
                }
                _ => Ok(()),
            },
            |_| {},
        );
        assert_eq!(given, Err(1));
    }
}
