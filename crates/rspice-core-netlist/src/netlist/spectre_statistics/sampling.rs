//! How a trial's latent draws spread over each variable's distribution.
//!
//! Every method keeps the sampler counter based: a draw is a pure function
//! of the seed, the trial, the scope, the instance and the variable, so a
//! trial draws the same values whichever worker runs it and in whatever
//! order the trials finish.
//!
//! - Random draws each variable independently from the trial's stream.
//! - Latin hypercube cuts each variable's probability range into as many
//!   equally likely strata as the design has trials. Trial `r` takes stratum
//!   `pi(r)` of every variable, where `pi` is a permutation of the trials
//!   keyed by the seed and the variable, so each stratum is drawn exactly
//!   once and the strata of different variables are paired at random. The
//!   point inside the stratum is a keyed uniform jitter.
//! - Low discrepancy is a scrambled Halton sequence over the process
//!   variables: variable `d` (in canonical name order) reads the radical
//!   inverse of the trial in the `d`-th prime base, every digit put through a
//!   permutation keyed by the seed, the variable and the digit's place
//!   (random digit scrambling). Halton is chosen over Sobol because it needs
//!   no table of direction numbers, takes any number of variables, and stays
//!   evenly spread at every trial count, which is what a run that stops
//!   when its yield is known needs; the scrambling breaks up the correlation
//!   between neighbouring high prime bases that limits the plain sequence.
//!   Mismatch variables are one per device, an unbounded count with no
//!   fixed order, so they are padded with the Latin hypercube above.

use super::{SpectreVariationScope, hash_bytes, hash_combine, splitmix64, uniform_from_bits};
use crate::Value;

/// How a trial's draws spread over each variable's distribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpectreSampling {
    /// Independent pseudo-random draws.
    #[default]
    Random,
    /// `strata` equally likely strata per variable; trial `r` (from 0, below
    /// `strata`) draws one stratum of each.
    LatinHypercube { strata: u64 },
    /// Scrambled Halton over the process variables, mismatch padded with a
    /// Latin hypercube of `strata`.
    LowDiscrepancy { strata: u64 },
}

impl SpectreSampling {
    /// The strata a Latin hypercube or its padding cuts each variable into.
    #[must_use]
    pub const fn strata(self) -> Option<u64> {
        match self {
            Self::Random => None,
            Self::LatinHypercube { strata } | Self::LowDiscrepancy { strata } => Some(strata),
        }
    }
}

/// The key a variable's Latin hypercube permutation follows: the seed, the
/// scope, the instance and the variable, and never the trial.
pub(super) fn design_key(
    seed: u64,
    scope: SpectreVariationScope,
    instance: Option<&str>,
    identity: u64,
) -> u64 {
    let mut key = splitmix64(seed ^ 0x4C48_5344_4553_4947);
    key = hash_combine(
        key,
        match scope {
            SpectreVariationScope::Process => 1,
            SpectreVariationScope::Mismatch => 2,
        },
    );
    if let Some(instance) = instance {
        key = hash_bytes(key, instance.to_ascii_uppercase().as_bytes());
    }
    hash_combine(key, identity)
}

/// Trial `run`'s uniform draw in a Latin hypercube of `strata` keyed by
/// `key`: inside stratum `pi(run)`, at a keyed jitter.
#[must_use]
pub fn latin_hypercube_uniform(key: u64, run: u64, strata: u64) -> Value {
    let strata = strata.max(1);
    let cell = permute(run % strata, strata, key);
    let jitter = uniform_from_bits(splitmix64(
        key ^ run.wrapping_mul(0xD6E8_FEB8_6659_FD93) ^ 0x4A49_5454_4552,
    ));
    open_unit((cell as Value + jitter) / strata as Value)
}

/// The radical inverse of `index` in `base`: its digits mirrored about the
/// point. Index 1, 2, 3 read 1/2, 1/4, 3/4 in base 2: the Halton sequence's
/// coordinate in that base.
#[must_use]
pub fn radical_inverse(base: u64, mut index: u64) -> Value {
    let inverse = 1.0 / base as Value;
    let mut scale = inverse;
    let mut value = 0.0;
    while index > 0 {
        value += (index % base) as Value * scale;
        index /= base;
        scale *= inverse;
    }
    value
}

/// Trial `run`'s coordinate on the `dimension`-th scrambled Halton axis:
/// the radical inverse of `run + 1` in the `dimension`-th prime, each digit
/// permuted by a permutation of the base's digits keyed by `key` and the
/// digit's place. Digits continue past the index's own with permuted zeros
/// until the place falls below double precision, so the scrambled point is
/// uniform within the elementary interval its leading digits name.
#[must_use]
pub fn scrambled_halton(dimension: usize, run: u64, key: u64) -> Value {
    let base = nth_prime(dimension);
    let inverse = 1.0 / base as Value;
    let mut scale = inverse;
    let mut index = run.wrapping_add(1);
    let mut value = 0.0;
    let mut place = 0_u64;
    while scale > Value::EPSILON * 0.5 {
        let digit = index % base;
        index /= base;
        let digit_key = hash_combine(key, place.wrapping_add(0x4841_4C54_4F4E));
        value += permute(digit, base, digit_key) as Value * scale;
        scale *= inverse;
        place += 1;
    }
    open_unit(value)
}

/// The `n`-th prime, from 2 at `n = 0`.
#[must_use]
pub fn nth_prime(n: usize) -> u64 {
    let mut count = 0;
    let mut candidate = 1_u64;
    loop {
        candidate += 1;
        if (2..)
            .take_while(|divisor| divisor * divisor <= candidate)
            .all(|divisor| !candidate.is_multiple_of(divisor))
        {
            if count == n {
                return candidate;
            }
            count += 1;
        }
    }
}

/// A bijection of `0..n` keyed by `key`: a four-round Feistel network on the
/// smallest even bit width that holds `n`, walked until it lands below `n`.
#[must_use]
pub fn permute(value: u64, n: u64, key: u64) -> u64 {
    if n <= 1 {
        return 0;
    }
    let bits = (u64::BITS - (n - 1).leading_zeros()).max(2);
    let bits = bits + bits % 2;
    let half = bits / 2;
    let mask = (1_u64 << half) - 1;
    let mut x = value;
    loop {
        let (mut left, mut right) = (x >> half, x & mask);
        for round in 0..4_u64 {
            let mixed = splitmix64(key ^ round.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ right) & mask;
            (left, right) = (right, left ^ mixed);
        }
        x = (left << half) | right;
        if x < n {
            return x;
        }
    }
}

/// `value` kept strictly inside (0, 1), where the inverse normal is finite.
fn open_unit(value: Value) -> Value {
    value.clamp(Value::EPSILON * 0.5, 1.0 - Value::EPSILON * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::{
        ParamContext, SpectreDistribution, SpectreSpread, SpectreStatisticalCoordinate,
        SpectreStatisticsPlan, SpectreVariation, SpectreVariationScope as Scope,
        standard_normal_cdf,
    };

    const NOMINAL: Value = 1.0;
    const SIGMA: Value = 0.1;

    fn plan(scope: Scope) -> (SpectreStatisticsPlan, ParamContext) {
        let variation = |parameter: &str| SpectreVariation {
            line: 1,
            scope,
            parameter: parameter.to_owned(),
            distribution: SpectreDistribution::Gaussian,
            spread: SpectreSpread::StandardDeviation(SIGMA.to_string()),
            percent: false,
            bounds: None,
        };
        let plan = SpectreStatisticsPlan {
            variations: vec![variation("vth"), variation("tox"), variation("rsh")],
            ..Default::default()
        };
        let mut params = ParamContext::new();
        for name in ["vth", "tox", "rsh"] {
            params.set(name, NOMINAL);
        }
        (plan, params)
    }

    fn at(run: u64, sampling: SpectreSampling) -> SpectreStatisticalCoordinate {
        SpectreStatisticalCoordinate {
            seed: 12345,
            monte_carlo_run: run,
            temperature_celsius: 27.0,
            axes: Vec::new(),
            sampling,
        }
    }

    /// Every trial's value of every variable, process or one instance's
    /// mismatch.
    fn trials(scope: Scope, sampling: SpectreSampling, runs: u64) -> Vec<Vec<Value>> {
        let (plan, params) = plan(scope);
        (0..runs)
            .map(|run| {
                let drawn = match scope {
                    Scope::Process => plan.sample_process(&params, &at(run, sampling)),
                    Scope::Mismatch => {
                        plan.sample_mismatch(&params, &Default::default(), "M1", &at(run, sampling))
                    }
                }
                .expect("a draw");
                drawn.into_values().collect()
            })
            .collect()
    }

    #[test]
    fn monte_carlo_latin_hypercube_trials_fill_each_stratum_of_each_parameter_once() {
        let runs = 40;
        for scope in [Scope::Process, Scope::Mismatch] {
            for sampling in [
                SpectreSampling::LatinHypercube { strata: runs },
                SpectreSampling::LowDiscrepancy { strata: runs },
            ] {
                if scope == Scope::Process
                    && matches!(sampling, SpectreSampling::LowDiscrepancy { .. })
                {
                    continue;
                }
                let drawn = trials(scope, sampling, runs);
                for variable in 0..3 {
                    let mut hits = vec![0; runs as usize];
                    for trial in &drawn {
                        let u = standard_normal_cdf((trial[variable] - NOMINAL) / SIGMA);
                        hits[(u * runs as Value) as usize] += 1;
                    }
                    assert!(
                        hits.iter().all(|&count| count == 1),
                        "{scope:?} {sampling:?} {hits:?}"
                    );
                }
            }
        }
    }

    /// The sample mean and standard deviation of a Gaussian parameter over
    /// 2000 trials agree with its nominal value and sigma to four standard
    /// errors: sigma/sqrt(n) for the mean, sigma/sqrt(2n) for the deviation.
    #[test]
    fn monte_carlo_gaussian_parameter_over_2000_trials_has_the_set_mean_and_sigma() {
        let runs = 2000_u64;
        let n = runs as Value;
        let mean_tolerance = 4.0 * SIGMA / n.sqrt();
        let sigma_tolerance = 4.0 * SIGMA / (2.0 * n).sqrt();
        for sampling in [
            SpectreSampling::Random,
            SpectreSampling::LatinHypercube { strata: runs },
            SpectreSampling::LowDiscrepancy { strata: runs },
        ] {
            let drawn = trials(Scope::Process, sampling, runs);
            for variable in 0..3 {
                let values: Vec<Value> = drawn.iter().map(|trial| trial[variable]).collect();
                let mean = values.iter().sum::<Value>() / n;
                let sigma =
                    (values.iter().map(|v| (v - mean).powi(2)).sum::<Value>() / (n - 1.0)).sqrt();
                assert!(
                    (mean - NOMINAL).abs() < mean_tolerance,
                    "{sampling:?}: mean {mean}"
                );
                assert!(
                    (sigma - SIGMA).abs() < sigma_tolerance,
                    "{sampling:?}: sigma {sigma}"
                );
            }
        }
    }

    #[test]
    fn monte_carlo_trials_draw_the_same_values_at_any_pool_width_and_order() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU64, Ordering};
        let runs = 64_u64;
        for sampling in [
            SpectreSampling::Random,
            SpectreSampling::LatinHypercube { strata: runs },
            SpectreSampling::LowDiscrepancy { strata: runs },
        ] {
            let serial = trials(Scope::Process, sampling, runs);
            for width in [1, 3, 8] {
                let (plan, params) = plan(Scope::Process);
                let next = AtomicU64::new(0);
                let slots: Vec<Mutex<Option<Vec<Value>>>> =
                    (0..runs).map(|_| Mutex::new(None)).collect();
                std::thread::scope(|scope| {
                    for _ in 0..width {
                        scope.spawn(|| {
                            loop {
                                // Take the trials from the far end, so finishing
                                // order is the reverse of the serial one.
                                let taken = next.fetch_add(1, Ordering::SeqCst);
                                if taken >= runs {
                                    break;
                                }
                                let run = runs - 1 - taken;
                                let drawn =
                                    plan.sample_process(&params, &at(run, sampling)).unwrap();
                                *slots[run as usize].lock().unwrap() =
                                    Some(drawn.into_values().collect());
                            }
                        });
                    }
                });
                let parallel: Vec<Vec<Value>> = slots
                    .into_iter()
                    .map(|slot| slot.into_inner().unwrap().unwrap())
                    .collect();
                assert_eq!(parallel, serial, "{sampling:?} at width {width}");
            }
        }
    }

    #[test]
    fn monte_carlo_halton_matches_its_published_first_points() {
        // Halton (1960): base 2 and base 3 from index 1.
        let base_two = [0.5, 0.25, 0.75, 0.125, 0.625, 0.375, 0.875, 0.0625];
        let base_three = [
            1.0 / 3.0,
            2.0 / 3.0,
            1.0 / 9.0,
            4.0 / 9.0,
            7.0 / 9.0,
            2.0 / 9.0,
            5.0 / 9.0,
            8.0 / 9.0,
        ];
        for (index, (two, three)) in base_two.iter().zip(base_three).enumerate() {
            let index = index as u64 + 1;
            assert!((radical_inverse(2, index) - two).abs() < 1e-15);
            assert!((radical_inverse(3, index) - three).abs() < 1e-15);
        }
        assert_eq!(
            (0..6).map(nth_prime).collect::<Vec<_>>(),
            [2, 3, 5, 7, 11, 13]
        );
    }

    #[test]
    fn monte_carlo_scrambled_halton_keeps_one_point_per_elementary_interval() {
        // The first b^k points of a digit-scrambled Halton axis still fall
        // one in each interval of width b^-k, as the plain sequence's do.
        for (dimension, base) in [(0, 2_u64), (1, 3), (4, 11)] {
            let count = base * base;
            let mut cells = vec![0; count as usize];
            for run in 0..count {
                let value = scrambled_halton(dimension, run, 0x5EED);
                assert!(value > 0.0 && value < 1.0);
                cells[(value * count as Value) as usize] += 1;
            }
            assert!(
                cells.iter().all(|&hits| hits == 1),
                "base {base}: {cells:?}"
            );
        }
        assert_ne!(
            scrambled_halton(0, 3, 1),
            scrambled_halton(0, 3, 2),
            "the seed scrambles the digits"
        );
    }

    #[test]
    fn monte_carlo_latin_hypercube_draws_every_stratum_once() {
        for strata in [1_u64, 2, 7, 50, 333] {
            for key in [1_u64, 0xFEED, u64::MAX] {
                let mut hits = vec![0; strata as usize];
                for run in 0..strata {
                    let value = latin_hypercube_uniform(key, run, strata);
                    hits[(value * strata as Value) as usize] += 1;
                }
                assert!(hits.iter().all(|&count| count == 1), "{strata} strata");
            }
        }
    }

    #[test]
    fn monte_carlo_permutation_is_a_bijection_for_every_size() {
        for n in [2_u64, 3, 5, 16, 17, 1000] {
            let mut seen = vec![false; n as usize];
            for value in 0..n {
                let image = permute(value, n, 42);
                assert!(!seen[image as usize]);
                seen[image as usize] = true;
            }
        }
    }
}
