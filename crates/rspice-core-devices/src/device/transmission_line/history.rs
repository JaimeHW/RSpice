//! A line's accepted history as a queue whose copies share its contents.
use std::collections::VecDeque;
use std::ops::Index;
use std::sync::Arc;

/// Samples in one shared block.
const BLOCK: usize = 64;

/// A queue of samples, appended at the back and dropped from the front.
///
/// Every physical event copies the circuit to publish its left limit, and
/// each line then holds every event of its window, so copying the samples
/// themselves cost the square of the line count. A copy shares the blocks,
/// and an append copies at most the last one.
#[derive(Debug, Clone)]
pub(super) struct History<T> {
    blocks: VecDeque<Arc<Vec<T>>>,
    /// Samples already dropped from the first block.
    dropped: usize,
    len: usize,
}

impl<T: Copy> History<T> {
    pub(super) const fn new() -> Self {
        Self {
            blocks: VecDeque::new(),
            dropped: 0,
            len: 0,
        }
    }

    pub(super) const fn len(&self) -> usize {
        self.len
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn get(&self, index: usize) -> Option<&T> {
        (index < self.len).then(|| {
            let at = self.dropped + index;
            &self.blocks[at / BLOCK][at % BLOCK]
        })
    }

    pub(super) fn front(&self) -> Option<&T> {
        self.get(0)
    }

    pub(super) fn back(&self) -> Option<&T> {
        self.get(self.len.checked_sub(1)?)
    }

    pub(super) fn back_mut(&mut self) -> Option<&mut T> {
        self.blocks
            .back_mut()
            .and_then(|block| Arc::make_mut(block).last_mut())
    }

    pub(super) fn push_back(&mut self, sample: T) {
        match self.blocks.back_mut() {
            Some(block) if block.len() < BLOCK => Arc::make_mut(block).push(sample),
            _ => self.blocks.push_back(Arc::new(vec![sample])),
        }
        self.len += 1;
    }

    pub(super) fn pop_front(&mut self) {
        if self.len == 0 {
            return;
        }
        self.dropped += 1;
        self.len -= 1;
        if self.len == 0 {
            self.clear();
        } else if self.dropped == BLOCK {
            self.blocks.pop_front();
            self.dropped = 0;
        }
    }

    /// Drops the sample before the last.
    pub(super) fn remove_second_last(&mut self) {
        let Some(&last) = self.back().filter(|_| self.len >= 2) else {
            return;
        };
        if let Some(block) = self.blocks.back_mut() {
            Arc::make_mut(block).pop();
            if block.is_empty() {
                self.blocks.pop_back();
            }
        }
        self.len -= 1;
        if let Some(previous) = self.back_mut() {
            *previous = last;
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::new();
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator + Clone {
        (0..self.len).map(|index| &self[index])
    }

    /// The first index whose sample fails `before`, which holds on a prefix.
    pub(super) fn partition_point(&self, mut before: impl FnMut(&T) -> bool) -> usize {
        let (mut low, mut high) = (0, self.len);
        while low < high {
            let middle = low + (high - low) / 2;
            if before(&self[middle]) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}

impl<T: Copy> Index<usize> for History<T> {
    type Output = T;

    fn index(&self, index: usize) -> &T {
        assert!(index < self.len, "history index {index} of {}", self.len);
        let at = self.dropped + index;
        &self.blocks[at / BLOCK][at % BLOCK]
    }
}

impl<T: Copy> Extend<T> for History<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, samples: I) {
        for sample in samples {
            self.push_back(sample);
        }
    }
}

impl<T: Copy> FromIterator<T> for History<T> {
    fn from_iter<I: IntoIterator<Item = T>>(samples: I) -> Self {
        let mut history = Self::new();
        history.extend(samples);
        history
    }
}

#[cfg(test)]
mod tests {
    use super::{BLOCK, History};
    use std::collections::VecDeque;

    /// The queue answers as a `VecDeque` given the same operations does, and
    /// a copy keeps what it held whatever its original does next.
    #[test]
    fn a_history_is_a_queue_and_its_copies_are_their_own() {
        let mut queue = VecDeque::new();
        let mut history = History::new();
        let mut copies = Vec::new();
        for step in 0..6 * BLOCK {
            queue.push_back(step);
            history.push_back(step);
            if step % 7 == 3 {
                *queue.back_mut().unwrap() += 1000;
                *history.back_mut().unwrap() += 1000;
            }
            if step % 11 == 5 && queue.len() > 1 {
                queue.remove(queue.len() - 2);
                history.remove_second_last();
            }
            // Drop slower, then faster, than samples arrive.
            for _ in 0..(step % 3) / 2 + usize::from(step > 4 * BLOCK) * 2 {
                queue.pop_front();
                history.pop_front();
            }
            assert_eq!(history.len(), queue.len());
            assert_eq!(history.front(), queue.front());
            assert_eq!(history.back(), queue.back());
            assert!(history.iter().eq(queue.iter()));
            assert!(history.iter().rev().eq(queue.iter().rev()));
            assert_eq!(history.get(queue.len()), None);
            if step % 50 == 0 {
                copies.push((history.clone(), queue.clone()));
            }
        }
        for (history, queue) in &copies {
            assert!(history.iter().eq(queue.iter()));
        }
        let sorted: History<usize> = (0..3 * BLOCK).collect();
        for bound in [0, 1, BLOCK, 2 * BLOCK + 5, 3 * BLOCK, 4 * BLOCK] {
            assert_eq!(
                sorted.partition_point(|&sample| sample < bound),
                bound.min(3 * BLOCK)
            );
        }
    }
}
