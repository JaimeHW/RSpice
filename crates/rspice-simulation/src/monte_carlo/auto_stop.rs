//! When a Monte Carlo run's yield is known.
//!
//! A specification's yield is the share of trials whose output met its
//! limit. It is known once the trials show, at the run's confidence, that it
//! lies above or below the yield target the plan sets in Verify (every
//! trial, where it sets none), and the run stops once every specification's
//! yield is known.
//!
//! The question is asked again after every trial, so it needs a test that
//! holds however often it is asked. An interval made for one look at a fixed
//! number of trials is not one: read after every trial against a yield that
//! stands on its target, a 95 % interval clears the target by chance in 16 %
//! of runs of 100 trials and in 34 % of runs of 1000. The test here weighs
//! the trials seen under every yield above the target, each counted alike,
//! against the target itself. For a yield no higher than the target that
//! ratio is on average never above 1, and by Ville's inequality it reaches
//! 2 / (1 - confidence) at any time, in a run of any length, with a
//! probability of at most half of 1 - confidence. The same holds below the
//! target, so a run states a wrong side for a specification no more often
//! than its confidence allows. The trials must be independent, as random
//! sampling draws them.
//!
//! [`clopper_pearson`] is the interval shown beside a yield: exact for the
//! trials a run holds. It lies clear of the target wherever the yield is
//! known, and may do so earlier.
//!
//! The rule reads the trials in their own order, from the first, and only
//! a run of finished trials with no gap: trials that finish early on
//! another worker wait their turn, so where a run stops does not depend on
//! which worker finished first.

use std::collections::BTreeMap;

/// Which side of the target a known yield lies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YieldKnown {
    Above,
    Below,
}

/// The Clopper-Pearson interval on a pass fraction: `passing` of `total`
/// trials, at a two-sided `confidence_pct`. `None` with no trials.
#[must_use]
pub fn clopper_pearson(passing: u64, total: u64, confidence_pct: f64) -> Option<(f64, f64)> {
    if total == 0 || passing > total || !(0.0..100.0).contains(&confidence_pct) {
        return None;
    }
    let alpha = 1.0 - confidence_pct / 100.0;
    let (x, n) = (passing as f64, total as f64);
    let lower = if passing == 0 {
        0.0
    } else {
        inverse_beta(alpha / 2.0, x, n - x + 1.0)
    };
    let upper = if passing == total {
        1.0
    } else {
        inverse_beta(1.0 - alpha / 2.0, x + 1.0, n - x)
    };
    Some((lower, upper))
}

/// Whether the yield `passing` of `total` is known against `target` (a
/// fraction) at `confidence_pct`, and on which side. The answer keeps its
/// confidence when it is asked after every trial.
#[must_use]
pub fn yield_known(
    passing: u64,
    total: u64,
    target: f64,
    confidence_pct: f64,
) -> Option<YieldKnown> {
    if total == 0 || passing > total || !(0.0..100.0).contains(&confidence_pct) {
        return None;
    }
    // Each side has half the error the confidence leaves.
    let needed = (2.0 / (1.0 - confidence_pct / 100.0)).ln();
    if ln_evidence_above(passing, total, target) >= needed {
        Some(YieldKnown::Above)
    } else if ln_evidence_above(total - passing, total, 1.0 - target) >= needed {
        Some(YieldKnown::Below)
    } else {
        None
    }
}

/// How strongly `hits` of `total` trials speak for a share above `share`:
/// the logarithm of their probability averaged over every share from `share`
/// to 1, relative to their probability at `share` itself.
fn ln_evidence_above(hits: u64, total: u64, share: f64) -> f64 {
    let misses = total - hits;
    // No share lies above 1, and a share of 0 has no hits.
    if share >= 1.0 {
        return f64::NEG_INFINITY;
    }
    if share <= 0.0 {
        return if hits == 0 { 0.0 } else { f64::INFINITY };
    }
    let rest = 1.0 - share;
    let (x, y) = (hits as f64, misses as f64);
    let ln_average = ln_gamma(x + 1.0) + ln_gamma(y + 1.0) - ln_gamma(x + y + 2.0)
        + regularized_beta(rest, y + 1.0, x + 1.0).ln()
        - rest.ln();
    ln_average - x * share.ln() - y * rest.ln()
}

/// The yield counts of every specification over a run of trials.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YieldCounts {
    /// Per specification: trials that met it, and trials that read it.
    pub counts: Vec<(u64, u64)>,
}

impl YieldCounts {
    /// Count one trial: per specification, whether it met it, or `None`
    /// where the trial gave the specification no reading.
    pub fn add(&mut self, verdicts: &[Option<bool>]) {
        if self.counts.len() < verdicts.len() {
            self.counts.resize(verdicts.len(), (0, 0));
        }
        for (count, verdict) in self.counts.iter_mut().zip(verdicts) {
            if let Some(passed) = verdict {
                count.0 += u64::from(*passed);
                count.1 += 1;
            }
        }
    }

    /// Whether every specification's yield is known against `target` at
    /// `confidence_pct`. A run judging no specification never knows.
    #[must_use]
    pub fn every_yield_known(&self, target: f64, confidence_pct: f64) -> bool {
        !self.counts.is_empty() && self.unknown(target, confidence_pct) == 0
    }

    /// How many specifications' yields are not known yet.
    #[must_use]
    pub fn unknown(&self, target: f64, confidence_pct: f64) -> usize {
        self.counts
            .iter()
            .filter(|&&(passing, total)| {
                yield_known(passing, total, target, confidence_pct).is_none()
            })
            .count()
    }
}

/// A run's trials, folded in trial order as they finish.
#[derive(Debug, Clone, Default)]
pub struct TrialFold {
    counts: YieldCounts,
    /// Finished trials that wait for an earlier one, by position.
    waiting: BTreeMap<usize, Vec<Option<bool>>>,
    folded: usize,
}

impl TrialFold {
    /// The trial at `position` (from 0, in trial order) finished with
    /// `verdicts`, one per specification. Returns how many trials the run
    /// stops after, once every yield is known over the unbroken run of
    /// trials folded so far.
    pub fn finish(
        &mut self,
        position: usize,
        verdicts: Vec<Option<bool>>,
        target: f64,
        confidence_pct: f64,
    ) -> Option<usize> {
        if position < self.folded {
            return None;
        }
        self.waiting.insert(position, verdicts);
        while let Some(verdicts) = self.waiting.remove(&self.folded) {
            self.counts.add(&verdicts);
            self.folded += 1;
            if self.counts.every_yield_known(target, confidence_pct) {
                return Some(self.folded);
            }
        }
        None
    }

    /// The trials folded so far.
    #[must_use]
    pub const fn folded(&self) -> usize {
        self.folded
    }

    /// The yield counts over the folded trials.
    #[must_use]
    pub const fn counts(&self) -> &YieldCounts {
        &self.counts
    }
}

/// The trial the run stops after: the first prefix of `verdicts` (each
/// trial's per-specification verdicts, in trial order, `None` for a trial
/// not finished yet) over which every yield is known. Finished trials after
/// an unfinished one are not read.
#[must_use]
pub fn stopping_trial(
    verdicts: &[Option<Vec<Option<bool>>>],
    target: f64,
    confidence_pct: f64,
) -> Option<usize> {
    let mut fold = TrialFold::default();
    for (position, trial) in verdicts.iter().enumerate() {
        let stop = fold.finish(position, trial.clone()?, target, confidence_pct);
        if stop.is_some() {
            return stop;
        }
    }
    None
}

/// The `p` quantile of the Beta(`a`, `b`) distribution, by bisection on the
/// regularized incomplete beta function.
fn inverse_beta(p: f64, a: f64, b: f64) -> f64 {
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for _ in 0..200 {
        let middle = 0.5 * (low + high);
        if regularized_beta(middle, a, b) < p {
            low = middle;
        } else {
            high = middle;
        }
        if high - low < 1e-15 {
            break;
        }
    }
    0.5 * (low + high)
}

/// I_x(a, b) by its continued fraction (Numerical Recipes 6.4), using the
/// symmetry I_x(a, b) = 1 - I_{1-x}(b, a) where the fraction converges
/// slowly.
fn regularized_beta(x: f64, a: f64, b: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let front =
        (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x < (a + 1.0) / (a + b + 2.0) {
        front * beta_fraction(x, a, b) / a
    } else {
        1.0 - front * beta_fraction(1.0 - x, b, a) / b
    }
}

fn beta_fraction(x: f64, a: f64, b: f64) -> f64 {
    const TINY: f64 = 1e-300;
    let (qab, qap, qam) = (a + b, a + 1.0, a - 1.0);
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < TINY {
        d = TINY;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..10_000 {
        let m = f64::from(m);
        let m2 = 2.0 * m;
        let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < TINY {
            d = TINY;
        }
        c = 1.0 + aa / c;
        if c.abs() < TINY {
            c = TINY;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < TINY {
            d = TINY;
        }
        c = 1.0 + aa / c;
        if c.abs() < TINY {
            c = TINY;
        }
        d = 1.0 / d;
        let step = d * c;
        h *= step;
        if (step - 1.0).abs() < 1e-15 {
            break;
        }
    }
    h
}

/// ln Γ(x) by Lanczos' approximation (g = 7, nine terms).
fn ln_gamma(x: f64) -> f64 {
    const G: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        return (std::f64::consts::PI / (std::f64::consts::PI * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let t = x + 7.5;
    let series = G[1..]
        .iter()
        .enumerate()
        .fold(G[0], |sum, (index, g)| sum + g / (x + index as f64 + 1.0));
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + series.ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monte_carlo_clopper_pearson_matches_its_closed_forms() {
        // All pass or none: (alpha/2)^(1/n) closes the open end.
        let (lower, upper) = clopper_pearson(10, 10, 95.0).unwrap();
        assert!((lower - 0.025_f64.powf(0.1)).abs() < 1e-9, "{lower}");
        assert_eq!(upper, 1.0);
        let (lower, upper) = clopper_pearson(0, 10, 95.0).unwrap();
        assert_eq!(lower, 0.0);
        assert!(
            (upper - (1.0 - 0.025_f64.powf(0.1))).abs() < 1e-9,
            "{upper}"
        );
        // 5 of 10 at 95 %: the textbook (0.1871, 0.8129).
        let (lower, upper) = clopper_pearson(5, 10, 95.0).unwrap();
        assert!((lower - 0.187_086).abs() < 1e-5, "{lower}");
        assert!((upper - 0.812_914).abs() < 1e-5, "{upper}");
        assert!(clopper_pearson(0, 0, 95.0).is_none());
    }

    /// The chance that a run whose yield stands exactly on `target` states
    /// a side within `trials` trials: above, and below. Every run is counted
    /// by its binomial probability, none is drawn.
    fn wrong_sides(target: f64, confidence_pct: f64, trials: usize) -> (f64, f64) {
        let known = |passing: usize, total: usize| {
            yield_known(passing as u64, total as u64, target, confidence_pct)
        };
        // The runs still going, by their passing trials. Both limits only
        // move up as the trials add up.
        let mut going = vec![0.0; trials + 1];
        going[0] = 1.0;
        let (mut below_until, mut above_from) = (0, 1);
        let (mut above, mut below) = (0.0, 0.0);
        for total in 1..=trials {
            for passing in (1..=total).rev() {
                going[passing] = going[passing] * (1.0 - target) + going[passing - 1] * target;
            }
            going[0] *= 1.0 - target;
            while above_from <= total && known(above_from, total) != Some(YieldKnown::Above) {
                above_from += 1;
            }
            while known(below_until, total) == Some(YieldKnown::Below) {
                below_until += 1;
            }
            for passing in above_from..=total {
                above += std::mem::take(&mut going[passing]);
            }
            for count in &mut going[..below_until] {
                below += std::mem::take(count);
            }
        }
        (above, below)
    }

    /// A yield exactly on its target lies on neither side, so whatever a run
    /// states of it is wrong. Asked after every one of 2000 trials, that
    /// happens no more often than the confidence allows, half on each side.
    #[test]
    fn a_run_asked_after_every_trial_states_a_wrong_side_no_more_often_than_it_says() {
        for (target, confidence) in [(0.5, 95.0), (0.9, 95.0), (0.99, 95.0), (0.9, 80.0)] {
            let (above, below) = wrong_sides(target, confidence, 2000);
            let allowed = 0.5 * (1.0 - confidence / 100.0);
            assert!(
                above <= allowed && below <= allowed,
                "{target} at {confidence} %: {above} above, {below} below, {allowed} allowed"
            );
            // It does decide: a rule that never spoke would pass as well.
            assert!(above + below > 0.2 * allowed, "{above} {below}");
        }
    }

    /// With every trial passing the average is
    /// `(1 - t^(n+1)) / ((n+1) (1-t) t^n)` for a target `t`; the yield is
    /// known at the first `n` where it reaches 40, for 95 %.
    #[test]
    fn a_yield_of_passing_trials_is_known_from_its_closed_form() {
        for target in [0.5_f64, 0.9, 0.95, 0.99] {
            let average = |n: i32| {
                (1.0 - target.powi(n + 1)) / (f64::from(n + 1) * (1.0 - target) * target.powi(n))
            };
            let first = (1..).find(|n| average(*n) >= 40.0).expect("it grows");
            let known = |n: i32| yield_known(n as u64, n as u64, target, 95.0);
            assert_eq!(known(first), Some(YieldKnown::Above), "{target} at {first}");
            assert_eq!(known(first - 1), None, "{target} before {first}");
            // No trial passing says the same of the opposite target.
            assert_eq!(
                yield_known(0, first as u64, 1.0 - target, 95.0),
                Some(YieldKnown::Below)
            );
        }
        assert_eq!(yield_known(0, 0, 0.9, 95.0), None);
        // One miss settles a target of every trial, one hit a target of none.
        assert_eq!(yield_known(6, 7, 1.0, 95.0), Some(YieldKnown::Below));
        assert_eq!(yield_known(7, 7, 1.0, 95.0), None);
        assert_eq!(yield_known(1, 7, 0.0, 95.0), Some(YieldKnown::Above));
    }

    /// A synthetic yield of 0.9 against a 0.8 target: trial `i` passes
    /// where the golden-ratio sequence's `i`-th point is below 0.9, a known
    /// pass fraction with no randomness.
    #[test]
    fn monte_carlo_auto_stop_ends_once_the_yield_is_known_with_its_interval_clear() {
        let golden = 0.618_033_988_749_894_9_f64;
        let pass = |trial: usize| ((trial as f64 + 1.0) * golden).fract() < 0.9;
        let verdicts: Vec<Option<Vec<Option<bool>>>> = (0..2000)
            .map(|trial| Some(vec![Some(pass(trial)), Some(true)]))
            .collect();
        for confidence in [90.0, 95.0, 99.0] {
            let stop = stopping_trial(&verdicts, 0.8, confidence).expect("the yield is known");
            let passing = (0..stop).filter(|trial| pass(*trial)).count() as u64;
            let (lower, _) = clopper_pearson(passing, stop as u64, confidence).unwrap();
            assert!(lower > 0.8, "stopped at {stop} with {lower}");
            for earlier in 1..stop {
                let passing = (0..earlier).filter(|trial| pass(*trial)).count() as u64;
                assert_eq!(
                    yield_known(passing, earlier as u64, 0.8, confidence),
                    None,
                    "{confidence} %: known at {earlier}, before the stop at {stop}"
                );
            }
        }
        // Higher confidence needs more trials.
        let at_90 = stopping_trial(&verdicts, 0.8, 90.0).unwrap();
        let at_99 = stopping_trial(&verdicts, 0.8, 99.0).unwrap();
        assert!(at_99 > at_90, "{at_90} then {at_99}");
    }

    #[test]
    fn monte_carlo_auto_stop_reads_only_the_unbroken_run_of_finished_trials() {
        let mut verdicts: Vec<Option<Vec<Option<bool>>>> =
            (0..400).map(|_| Some(vec![Some(true)])).collect();
        let complete = stopping_trial(&verdicts, 0.9, 95.0).expect("all pass");
        // An unfinished trial before the stop holds the decision, whatever
        // finished after it.
        verdicts[complete / 2] = None;
        assert_eq!(stopping_trial(&verdicts, 0.9, 95.0), None);
        // A run with no specification never knows its yield.
        let unjudged: Vec<Option<Vec<Option<bool>>>> = (0..400).map(|_| Some(vec![])).collect();
        assert_eq!(stopping_trial(&unjudged, 0.9, 95.0), None);
        // Against every trial (no target set), the first failure tells.
        let mut failing: Vec<Option<Vec<Option<bool>>>> =
            (0..50).map(|_| Some(vec![Some(true)])).collect();
        failing[6] = Some(vec![Some(false)]);
        assert_eq!(stopping_trial(&failing, 1.0, 95.0), Some(7));
    }

    #[test]
    fn monte_carlo_trials_finishing_out_of_order_stop_where_in_order_ones_do() {
        let verdicts: Vec<Vec<Option<bool>>> =
            (0..400).map(|trial| vec![Some(trial % 10 != 3)]).collect();
        let in_order = stopping_trial(
            &verdicts.iter().cloned().map(Some).collect::<Vec<_>>(),
            0.7,
            95.0,
        )
        .expect("known");
        // Pairs of trials finish swapped: the later one first.
        let mut fold = TrialFold::default();
        let mut stop = None;
        for pair in (0..400).step_by(2) {
            for position in [pair + 1, pair] {
                stop = stop.or(fold.finish(position, verdicts[position].clone(), 0.7, 95.0));
            }
        }
        assert_eq!(stop, Some(in_order));
    }
}
