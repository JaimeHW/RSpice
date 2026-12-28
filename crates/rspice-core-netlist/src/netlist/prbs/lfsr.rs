//! The shift register behind a [`super::Prbs`]: its bits, the standard
//! maximal-length taps, and the bit at any index without stepping to it.
//!
//! A register is read as HSPICE and Spectre read it. Stage 1 is the input
//! end and stage `length` the output. At each bit the register shifts one
//! stage towards the output and stage 1 takes the XOR of the tapped stages,
//! so a tap list states the recurrence `s(n) = XOR over taps t of s(n - t)`
//! and its largest tap is the register length. The seed, written in binary
//! with its most significant digit first, is the register from stage 1 to
//! the output, so its least significant bit is the first bit out.

mod counts;

use std::sync::{Mutex, OnceLock, TryLockError};

/// Fewest stages a register has.
pub const MIN_LENGTH: u32 = 2;
/// Most stages a register has, Spectre's `registerlength` range.
pub const MAX_LENGTH: u32 = 32;

/// Maximal-length taps for 2 to 32 stages, largest first. ITU-T O.150 sets
/// those of its test sequences: 9 (x^9+x^5+1), 11 (x^11+x^9+1), 15
/// (x^15+x^14+1), 20 (x^20+x^3+1), 23 (x^23+x^18+1), 29 (x^29+x^27+1) and 31
/// (x^31+x^28+1); 7 is the x^7+x^6+1 of IEEE 802.3 and OIF-CEI. The rest
/// are the maximal-length taps of Xilinx XAPP052.
const STANDARD_TAPS: [&[u32]; 31] = [
    &[2, 1],
    &[3, 2],
    &[4, 3],
    &[5, 3],
    &[6, 5],
    &[7, 6],
    &[8, 6, 5, 4],
    &[9, 5],
    &[10, 7],
    &[11, 9],
    &[12, 6, 4, 1],
    &[13, 4, 3, 1],
    &[14, 5, 3, 1],
    &[15, 14],
    &[16, 15, 13, 4],
    &[17, 14],
    &[18, 11],
    &[19, 6, 2, 1],
    &[20, 3],
    &[21, 19],
    &[22, 21],
    &[23, 18],
    &[24, 23, 22, 17],
    &[25, 22],
    &[26, 6, 2, 1],
    &[27, 5, 2, 1],
    &[28, 25],
    &[29, 27],
    &[30, 6, 4, 1],
    &[31, 28],
    &[32, 22, 2, 1],
];

/// The maximal-length taps of a `length`-stage register, largest first, or
/// `None` outside 2 to 32 stages.
#[must_use]
pub fn standard_taps(length: u32) -> Option<&'static [u32]> {
    STANDARD_TAPS
        .get(usize::try_from(length.checked_sub(MIN_LENGTH)?).ok()?)
        .copied()
}

/// A Fibonacci shift register and the seed it starts from.
///
/// Bits are handled as a window: bit `i` of a window at index `n` is
/// `s(n + i)`, for the register's `length` bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Register {
    length: u32,
    /// Bit `length - t` for each tap `t`: the bits of a window the next bit
    /// is the XOR of. It is also `x^length` reduced by the register's
    /// characteristic polynomial `x^length + sum of x^(length - t)`.
    feedback: u64,
    /// The window at index 0.
    seed: u64,
}

impl Register {
    /// A register with `taps` (any order) loaded with the low `length` bits
    /// of `seed`, where `length` is the largest tap.
    pub(super) fn new(taps: &[u32], seed: u64) -> Result<Self, String> {
        let Some(&length) = taps.iter().max() else {
            return Err("needs its feedback taps, for example [7, 6]".to_owned());
        };
        if !(MIN_LENGTH..=MAX_LENGTH).contains(&length) {
            return Err(format!(
                "has a largest tap of {length}, but the largest tap is the register length, \
                 which must be from {MIN_LENGTH} to {MAX_LENGTH}"
            ));
        }
        let mut feedback = 0u64;
        for &tap in taps {
            if tap == 0 {
                return Err("has a tap of 0; taps count stages from 1".to_owned());
            }
            let bit = 1u64 << (length - tap);
            if feedback & bit != 0 {
                return Err(format!("lists tap {tap} twice"));
            }
            feedback |= bit;
        }
        let mask = (1u64 << length) - 1;
        if seed & mask == 0 {
            return Err(format!(
                "has seed {seed}, which loads an all-zero {length}-stage register; the low \
                 {length} bits of the seed must not all be zero"
            ));
        }
        Ok(Self {
            length,
            feedback,
            seed: seed & mask,
        })
    }

    pub(super) const fn length(&self) -> u32 {
        self.length
    }

    /// The seed as the register holds it.
    pub(super) const fn seed(&self) -> u64 {
        self.seed
    }

    /// The taps, largest first.
    pub(super) fn taps(&self) -> Vec<u32> {
        (0..self.length)
            .filter(|bit| self.feedback >> bit & 1 == 1)
            .map(|bit| self.length - bit)
            .collect()
    }

    /// The window one bit on.
    #[inline]
    fn step(&self, window: u64) -> u64 {
        let next = u64::from((window & self.feedback).count_ones() & 1);
        (window >> 1) | (next << (self.length - 1))
    }

    /// The 64 bits from `window`'s first on, and the window after them.
    fn word(&self, mut window: u64) -> (u64, u64) {
        let mut bits = 0u64;
        for index in 0..64 {
            bits |= (window & 1) << index;
            window = self.step(window);
        }
        (bits, window)
    }

    /// Every bit from index 0 on.
    pub(super) fn bits(&self) -> Bits<'_> {
        self.bits_starting_at(0)
    }

    /// Jump once, then walk consecutive bits at the usual cost.
    pub(super) fn bits_starting_at(&self, index: u64) -> Bits<'_> {
        Bits {
            register: self,
            window: if index == 0 {
                self.seed
            } else {
                self.window_at(index)
            },
        }
    }

    /// `x * r`, reduced.
    #[inline]
    fn times_x(&self, residue: u64) -> u64 {
        let shifted = residue << 1;
        if shifted >> self.length & 1 == 1 {
            shifted ^ (1u64 << self.length) ^ self.feedback
        } else {
            shifted
        }
    }

    /// `a * b`, reduced.
    fn product(&self, a: u64, b: u64) -> u64 {
        let mut product = 0u64;
        for bit in 0..self.length {
            if a >> bit & 1 == 1 {
                product ^= b << bit;
            }
        }
        for degree in (self.length..2 * self.length - 1).rev() {
            if product >> degree & 1 == 1 {
                product ^= (1u64 << degree) ^ (self.feedback << (degree - self.length));
            }
        }
        product
    }

    /// `x^n` reduced by the characteristic polynomial: the weights that make
    /// `s(n + j)` the XOR of the `s(i + j)` its bits `i` select.
    fn power_of_x(&self, n: u64) -> u64 {
        let mut residue = 1u64;
        for bit in (0..u64::BITS - n.leading_zeros()).rev() {
            residue = self.product(residue, residue);
            if n >> bit & 1 == 1 {
                residue = self.times_x(residue);
            }
        }
        residue
    }

    /// The window at index `n`, without stepping to it.
    pub(super) fn window_at(&self, n: u64) -> u64 {
        self.jump(self.seed, self.power_of_x(n))
    }

    /// The window `n` bits after `window`, given `x^n` reduced by the
    /// characteristic polynomial: bit `i` of the result is
    /// `s(n + i) = sum over k of [x^(n+i)]_k s(k)`.
    fn jump(&self, window: u64, mut residue: u64) -> u64 {
        let mut jumped = 0u64;
        for index in 0..self.length {
            jumped |= u64::from((residue & window).count_ones() & 1) << index;
            residue = self.times_x(residue);
        }
        jumped
    }

    /// Whether every non-zero seed runs through all `2^length - 1` states:
    /// `x` has that order modulo the characteristic polynomial.
    pub(super) fn is_maximal(&self) -> bool {
        let states = (1u64 << self.length) - 1;
        self.power_of_x(states) == 1
            && distinct_prime_factors(states)
                .into_iter()
                .all(|factor| self.power_of_x(states / factor) != 1)
    }

    /// How many bits the sequence takes to repeat. Shifting permutes the
    /// register's states, so the seed always comes back, within
    /// `2^length - 1` bits. Outside a maximal register that count is found by
    /// stepping up to a square root of it and jumping the rest of the way.
    pub(super) fn period(&self) -> u64 {
        let states = (1u64 << self.length) - 1;
        if self.is_maximal() {
            return states;
        }
        // The first window after the seed that matches one of `stride`
        // consecutive windows from the seed closes the cycle: a jump of
        // `i * stride` bits landing on window `j` repeats after
        // `i * stride - j` bits, and no smaller `i` can match.
        let stride = (states as f64).sqrt().ceil() as u64;
        let mut near = std::collections::HashMap::with_capacity(stride as usize);
        let mut window = self.seed;
        for offset in 0..stride {
            if offset > 0 && window == self.seed {
                return offset;
            }
            near.insert(window, offset);
            window = self.step(window);
        }
        let leap = self.power_of_x(stride);
        let mut window = self.seed;
        let mut travelled = 0u64;
        loop {
            window = self.jump(window, leap);
            travelled += stride;
            if let Some(offset) = near.get(&window) {
                return travelled - offset;
            }
        }
    }

    /// 64 bits from index `start` on, bit `i` being `s(start + i)`.
    pub(super) fn bits_from(&self, memo: &Memo, start: u64) -> u64 {
        let word = start / 64;
        let offset = start % 64;
        let read = |words: &Words| {
            let index = usize::try_from(word - words.first).unwrap_or(0);
            let low = words.bits[index] >> offset;
            if offset == 0 {
                low
            } else {
                low | words.bits[index + 1] << (64 - offset)
            }
        };
        match memo.words.try_lock() {
            Ok(mut slot) => read(self.cover(&mut slot, word)),
            Err(TryLockError::Poisoned(poisoned)) => {
                read(self.cover(&mut poisoned.into_inner(), word))
            }
            // Another thread is reading this source: work from a jump.
            Err(TryLockError::WouldBlock) => read(&Words::at(self, word)),
        }
    }

    /// The memo's words, moved to hold `word` and the word after it.
    fn cover<'a>(&self, slot: &'a mut Option<Words>, word: u64) -> &'a Words {
        let words = match slot.take() {
            Some(words) if word >= words.first && word <= words.first + 1 => words,
            Some(mut words) if word > words.first && word - words.first <= WALK_WORDS => {
                while words.first + 1 < word {
                    words.advance(self);
                }
                words
            }
            _ => Words::at(self, word),
        };
        slot.insert(words)
    }
}

/// How far ahead, in words, stepping the memo forward is cheaper than a jump.
const WALK_WORDS: u64 = 16;

/// Three consecutive 64-bit words of the sequence and the window after them.
#[derive(Clone, Copy)]
struct Words {
    first: u64,
    bits: [u64; 3],
    next: u64,
}

impl Words {
    fn at(register: &Register, first: u64) -> Self {
        let window = register.window_at(first.saturating_mul(64));
        let (zero, window) = register.word(window);
        let (one, window) = register.word(window);
        let (two, next) = register.word(window);
        Self {
            first,
            bits: [zero, one, two],
            next,
        }
    }

    fn advance(&mut self, register: &Register) {
        let (bits, next) = register.word(self.next);
        self.bits = [self.bits[1], self.bits[2], bits];
        self.next = next;
        self.first += 1;
    }
}

/// What a source works out once and keeps: the words of its sequence it
/// last read, and its period. A copy starts empty, and nothing here shows
/// in the source's debug text, which identities are built from.
#[derive(Default)]
pub(super) struct Memo {
    words: Mutex<Option<Words>>,
    pub(super) period: OnceLock<u64>,
    /// Bit starting at the reduced delay on a temporary replay. Authored
    /// sources always start with bit zero.
    pub(super) clock_origin: u64,
}

impl Clone for Memo {
    fn clone(&self) -> Self {
        Self {
            clock_origin: self.clock_origin,
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for Memo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Memo")
    }
}

impl Memo {
    /// Forget the words read, as after a poisoned lock.
    #[cfg(test)]
    pub(super) fn clear(&self) {
        *self
            .words
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// The sequence from the selected window on, one bit at a time.
pub(super) struct Bits<'a> {
    register: &'a Register,
    window: u64,
}

impl Iterator for Bits<'_> {
    type Item = bool;

    #[inline]
    fn next(&mut self) -> Option<bool> {
        let bit = self.window & 1 == 1;
        self.window = self.register.step(self.window);
        Some(bit)
    }
}

/// The distinct primes dividing `n`.
fn distinct_prime_factors(mut n: u64) -> Vec<u64> {
    let mut factors = Vec::new();
    let mut divisor = 2u64;
    while divisor * divisor <= n {
        if n.is_multiple_of(divisor) {
            factors.push(divisor);
            while n.is_multiple_of(divisor) {
                n /= divisor;
            }
        }
        divisor += 1;
    }
    if n > 1 {
        factors.push(n);
    }
    factors
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every standard tap set is maximal: its sequence runs through every
    /// non-zero state before it repeats.
    #[test]
    fn every_standard_tap_set_is_maximal() {
        for length in MIN_LENGTH..=MAX_LENGTH {
            let taps = standard_taps(length).expect("a standard tap set for every length");
            assert_eq!(taps[0], length, "the first tap of {taps:?} is the length");
            let register = Register::new(taps, 1).expect("standard taps build a register");
            assert!(register.is_maximal(), "taps {taps:?} are not maximal");
        }
        assert_eq!(standard_taps(1), None);
        assert_eq!(standard_taps(33), None);
    }

    /// A register that is not maximal is found out, and its seed's cycle is
    /// counted: taps [6] only rotate the six stages.
    #[test]
    fn a_register_that_is_not_maximal_counts_its_cycle() {
        let rotate = Register::new(&[6], 0b101010).expect("a rotating register");
        assert!(!rotate.is_maximal());
        assert_eq!(
            rotate.period(),
            2,
            "101010 rotates back to itself in two bits"
        );
        let rotate = Register::new(&[6], 0b000001).expect("a rotating register");
        assert_eq!(rotate.period(), 6);
        // x^4 + x^2 + 1 = (x^2 + x + 1)^2 is reducible.
        let reducible = Register::new(&[4, 2], 1).expect("a reducible register");
        assert!(!reducible.is_maximal());
    }

    /// A 16-stage register whose recurrence is that of PRBS7 times that of
    /// PRBS9, `(1 + x^6 + x^7)(1 + x^5 + x^9)` in delays, plays the sum of a
    /// 127-bit and a 511-bit sequence, which repeats after 127 * 511 bits:
    /// longer than the steps taken before the jumps start.
    #[test]
    fn a_long_cycle_outside_a_maximal_register_is_counted_exactly() {
        let product = Register::new(&[16, 15, 12, 11, 9, 7, 6, 5], 1).expect("a 16-stage register");
        assert!(!product.is_maximal());
        let mut window = product.step(product.seed());
        let mut stepped = 1u64;
        while window != product.seed() {
            window = product.step(window);
            stepped += 1;
        }
        assert_eq!(stepped, 127 * 511);
        assert_eq!(product.period(), stepped);
    }

    /// The jump lands on the same window as stepping there, at every index
    /// up to a few periods and far beyond.
    #[test]
    fn a_jump_lands_where_stepping_does() {
        for taps in [
            &[7u32, 6][..],
            &[5, 2],
            &[10, 9, 6, 3, 1],
            &[31, 28],
            &[32, 22, 2, 1],
        ] {
            let register = Register::new(taps, 0x5a5a_5a5b).expect("a register");
            let mut window = register.seed;
            for index in 0..600u64 {
                assert_eq!(
                    register.window_at(index),
                    window,
                    "taps {taps:?} index {index}"
                );
                window = register.step(window);
            }
            let far = 1_000_003u64;
            let mut window = register.seed;
            for _ in 0..far {
                window = register.step(window);
            }
            assert_eq!(register.window_at(far), window, "taps {taps:?} index {far}");
        }
    }

    /// Reads from the memo, forward, backward and far away, agree with a
    /// straight walk of the sequence.
    #[test]
    fn the_memo_reads_what_the_sequence_holds() {
        let register = Register::new(&[9, 5], 0x1ff).expect("PRBS9");
        let sequence: Vec<bool> = register.bits().take(20_000).collect();
        let memo = Memo::default();
        let expect = |start: usize| {
            (0..64).fold(0u64, |bits, index| {
                bits | u64::from(sequence[start + index]) << index
            })
        };
        let mut starts: Vec<usize> = (0..19_000).step_by(37).collect();
        starts.extend([18_000, 64, 63, 0, 5_000, 4_999, 128, 127, 12_345, 191, 192]);
        for start in starts {
            assert_eq!(
                register.bits_from(&memo, start as u64),
                expect(start),
                "bits from {start}"
            );
        }
        memo.clear();
        assert_eq!(register.bits_from(&memo, 1_000), expect(1_000));
    }

    #[test]
    fn prime_factors_of_register_state_counts() {
        assert_eq!(distinct_prime_factors((1 << 6) - 1), vec![3, 7]);
        assert_eq!(distinct_prime_factors((1 << 31) - 1), vec![2_147_483_647]);
        assert_eq!(
            distinct_prime_factors((1 << 32) - 1),
            vec![3, 5, 17, 257, 65_537]
        );
    }
}
