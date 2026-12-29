//! Exact bit occupancy and edge counts for long intervals of a PRBS.

use super::Register;

impl Register {
    /// The high bits in `[start, start + len)` and the changes on leaving
    /// those bits, including a transition at the right boundary.
    pub(in super::super) fn dwell_counts(&self, start: u64, len: u64) -> [u64; 2] {
        #[cfg(not(target_family = "wasm"))]
        if len >= 4096 {
            return self.cached_counts(start, len);
        }
        self.count_interval(start, len)
    }

    // Consecutive analog samples commonly change only one or two bits.
    // Keep four recent intervals per thread. An eviction, a move to a
    // different thread or unavailable thread storage just costs a recount.
    #[cfg(not(target_family = "wasm"))]
    fn cached_counts(&self, start: u64, len: u64) -> [u64; 2] {
        #[derive(Clone, Copy)]
        struct Window {
            register: Register,
            start: u64,
            end: u64,
            counts: [u64; 2],
        }
        thread_local! {
            static RECENT: std::cell::Cell<[Option<Window>; 4]> = const { std::cell::Cell::new([None; 4]) };
        }
        let end = start + len;
        let Ok(mut slots) = RECENT.try_with(std::cell::Cell::get) else {
            return self.count_interval(start, len);
        };
        let hit = slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let old = (*slot)?;
                let distance = start
                    .abs_diff(old.start)
                    .saturating_add(end.abs_diff(old.end));
                (old.register == *self && distance < len).then_some((i, old, distance))
            })
            .min_by_key(|&(_, _, distance)| distance);
        let (index, counts) = if let Some((index, old, _)) = hit {
            // The distance test ensures the intervals overlap. Add the
            // newly covered bits and subtract those leaving the window.
            let mut counts = old.counts;
            for (a, b) in [(start, old.start), (old.end, end)] {
                if a != b {
                    let delta = self.count_interval(a.min(b), a.abs_diff(b));
                    for j in 0..2 {
                        if a < b {
                            counts[j] += delta[j];
                        } else {
                            counts[j] -= delta[j];
                        }
                    }
                }
            }
            (index, counts)
        } else {
            (slots.len() - 1, self.count_interval(start, len))
        };
        slots[..=index].rotate_right(1);
        slots[0] = Some(Window {
            register: *self,
            start,
            end,
            counts,
        });
        let _ = RECENT.try_with(|slot| slot.set(slots));
        counts
    }

    fn count_interval(&self, start: u64, len: u64) -> [u64; 2] {
        if len == 0 {
            return [0; 2];
        }
        if len < 2048 {
            let mut bits = self.bits_starting_at(start);
            let mut before = bits.next().unwrap_or(false);
            let mut totals = [0_u64; 2];
            for now in bits.take(len as usize) {
                totals[0] += u64::from(before);
                totals[1] += u64::from(before != now);
                before = now;
            }
            return totals;
        }
        self.count_blocks(start, len)
    }

    // Build one lookup table for many regularly spaced intervals. Each
    // lookup supplies 32 sampled bits and the state following those bits.
    pub(in super::super) fn count_spaced(
        &self,
        spacing: u64,
    ) -> impl FnMut(Option<u64>, u64) -> u64 + '_ {
        let step = self.power_of_x(spacing);
        let mut table = [[0_u64; 256]; 4];
        for k in 0..self.length {
            let mut state = 1_u64 << k;
            let mut word = 0;
            for i in 0..32 {
                word |= (state & 1) << i;
                state = self.jump(state, step);
            }
            let value = (state << 32) | word;
            let byte = &mut table[k as usize / 8];
            let weight = 1_usize << (k % 8);
            for index in 0..weight {
                byte[index + weight] = byte[index] ^ value;
            }
        }
        let (mut state, mut word, mut available) = (0u32, 0u64, 0u64);
        move |start, mut len| {
            // Continue a partly consumed word across adjacent intervals.
            if let Some(index) = start {
                state = self.window_at(index) as u32;
                available = 0;
            }
            let mut high = 0;
            while len > 0 {
                if available == 0 {
                    let [a, b, c, d] = state.to_le_bytes();
                    let data = table[0][a as usize]
                        ^ table[1][b as usize]
                        ^ table[2][c as usize]
                        ^ table[3][d as usize];
                    word = data & u64::from(u32::MAX);
                    state = (data >> 32) as u32;
                    available = 32;
                }
                let used = len.min(available);
                high += u64::from((word & ((1 << used) - 1)).count_ones());
                word >>= used;
                available -= used;
                len -= used;
            }
            high
        }
    }

    #[cold]
    fn count_blocks(&self, start: u64, len: u64) -> [u64; 2] {
        // A byte lookup gives that byte's contribution to the following
        // 32 bits. Build it from the regular output words, including the
        // ignored high inputs of shorter registers.
        let mut next = [[0_u32; 256]; 4];
        // The register shifts and XORs its taps, so a word from several
        // set inputs is the XOR of the words from the individual inputs.
        for k in 0..32 {
            let byte = &mut next[k / 8];
            let weight = 1_usize << (k % 8);
            let future = if k < self.length as usize {
                (self.word(1_u64 << k).0 >> 32) as u32
            } else {
                0
            };
            for index in 0..weight {
                byte[index + weight] = byte[index] ^ future;
            }
        }
        let mut word = self.word(self.window_at(start)).0 as u32;
        let (mut highs, mut changes) = (0_u64, 0_u64);
        for _ in 0..len / 32 {
            let [a, b, c, d] = word.to_le_bytes();
            let after = next[0][a as usize]
                ^ next[1][b as usize]
                ^ next[2][c as usize]
                ^ next[3][d as usize];
            highs += u64::from(word.count_ones());
            changes += u64::from((word ^ (word >> 1) ^ (after << 31)).count_ones());
            word = after;
        }
        let mask = (1_u32 << (len % 32)) - 1;
        highs += u64::from((word & mask).count_ones());
        changes += u64::from(((word ^ (word >> 1)) & mask).count_ones());
        [highs, changes]
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Register, standard_taps};

    #[test]
    fn sampled_bit_counts_continue_partial_words_and_restart_at_gaps() {
        for taps in [standard_taps(32).unwrap(), &[20, 17, 11, 7, 2, 1]] {
            let register = Register::new(taps, 3).unwrap();
            let bits = register.bits().take(20000).collect::<Vec<_>>();
            for spacing in [1usize, 12, 67] {
                let mut count = register.count_spaced(spacing as u64);
                for start in [253, 3] {
                    let mut at = start;
                    for length in [3, 28, 2, 1, 31, 32, 33, 99] {
                        let expected = (0..length).filter(|i| bits[at + i * spacing]).count();
                        let resume = (at == start).then_some(start as u64);
                        assert_eq!(count(resume, length as u64), expected as u64);
                        at += length * spacing;
                    }
                }
            }
        }
    }

    #[test]
    fn long_and_reused_counts_match_direct_output_words() {
        for taps in [
            standard_taps(31).unwrap(),
            standard_taps(32).unwrap(),
            &[32, 17, 11, 7, 2, 1],
        ] {
            for seed in [1, 5] {
                let register = Register::new(taps, seed).unwrap();
                let bits = register.bits().take(20_000).collect::<Vec<_>>();
                for (start, len) in [
                    (0, 2047),
                    (0, 2048),
                    (12, 4096),
                    (13, 4097),
                    (7, 6015),
                    (2048, 4096),
                    (0, 15_023),
                ] {
                    let window = &bits[start..=start + len];
                    let highs = window[..len].iter().filter(|&&bit| bit).count();
                    let changes = window.windows(2).filter(|pair| pair[0] != pair[1]).count();
                    assert_eq!(
                        register.dwell_counts(start as u64, len as u64),
                        [highs as u64, changes as u64]
                    );
                }
            }
        }
    }
}
