//! `rand`, `random` and `white`: noise that is a pure function of its
//! argument and seed.

use crate::Value;

/// Which of the seeded noise functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SeededRandom {
    /// `rand(x)`: one sample held across each unit interval.
    Rand,
    /// `random(x)`: consecutive samples joined linearly (QSPICE).
    Random,
    /// `white(x)`: centred samples joined by smoothsteps (LTspice).
    White,
}

/// Seed of `rand`, `random` and `white` when neither the call nor the deck
/// names one: the deck's own default seed.
pub const DEFAULT_RANDOM_SEED: Value = 1.0;

/// `rand(x)`, `random(x)` or `white(x)` under `seed`, with its slope in `x`.
///
/// Each integer `k` owns one uniform sample `u(k)` in [0, 1), a hash of `k`
/// and the seed, so a waveform is a pure function of its argument and replays
/// identically under rollback, restarts and repeated runs. `rand` holds
/// `u(floor(x))` across the unit interval; `random` joins consecutive samples
/// linearly (QSPICE); `white` joins `u(k) - 0.5` with zero-slope smoothsteps
/// (LTspice), band-limited noise in [-0.5, 0.5].
#[doc(hidden)]
pub fn seeded_random(kind: SeededRandom, seed: Value, x: Value) -> (Value, Value) {
    if !x.is_finite() {
        return (Value::NAN, Value::NAN);
    }
    let floor = x.floor();
    let fraction = x - floor;
    // Saturating casts keep astronomically large arguments on a sample.
    let index = floor as i64;
    let seed = if seed == 0.0 { 0 } else { seed.to_bits() };
    let sample = |k: i64| {
        let mixed = splitmix64(seed ^ splitmix64(k as u64));
        (mixed >> 11) as Value * (1.0 / (1u64 << 53) as Value)
    };
    match kind {
        SeededRandom::Rand => (sample(index), 0.0),
        SeededRandom::Random => {
            let (start, end) = (sample(index), sample(index.saturating_add(1)));
            (start + (end - start) * fraction, end - start)
        }
        SeededRandom::White => {
            let start = sample(index) - 0.5;
            let span = sample(index.saturating_add(1)) - 0.5 - start;
            let shape = fraction * fraction * (3.0 - 2.0 * fraction);
            let slope = 6.0 * fraction * (1.0 - fraction);
            (start + span * shape, span * slope)
        }
    }
}

fn splitmix64(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
