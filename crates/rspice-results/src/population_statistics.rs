//! Descriptive statistics of a sampled population that every reader of one
//! states alike: the shape (G1, G2), process capability, and the normal
//! distribution a histogram is fitted with and a probability plot is read
//! against.

/// The mean of a non-empty set.
fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// Whether the finite values of `values` differ by more than their own
/// rounding. The mean of values that are all one number is not always that
/// number, as ten times 0.1 adds up to 0.9999999999999999, and what each then
/// lies from it is no spread to work a capability or a shape out of.
#[must_use]
pub fn has_spread(values: &[f64]) -> bool {
    let (min, max) = values
        .iter()
        .filter(|value| value.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(*value), high.max(*value))
        });
    max - min > 4.0 * f64::EPSILON * max.abs().max(min.abs())
}

/// Pearson's r over paired samples; `None` where either has no spread.
pub fn correlation(xs: &[f64], ys: &[f64]) -> Option<f64> {
    if xs.len() != ys.len() || xs.len() < 2 || !has_spread(xs) || !has_spread(ys) {
        return None;
    }
    let (mean_x, mean_y) = (mean(xs)?, mean(ys)?);
    let (mut covariance, mut variance_x, mut variance_y) = (0.0, 0.0, 0.0);
    for (x, y) in xs.iter().zip(ys) {
        let (dx, dy) = (x - mean_x, y - mean_y);
        covariance += dx * dy;
        variance_x += dx * dx;
        variance_y += dy * dy;
    }
    let denominator = (variance_x * variance_y).sqrt();
    (denominator > 0.0).then(|| (covariance / denominator).clamp(-1.0, 1.0))
}

/// The mean and the second, third and fourth central moments over n, when
/// the set has any spread at all.
fn central_moments(values: &[f64]) -> Option<(f64, f64, f64)> {
    let mean = mean(values)?;
    if !has_spread(values) {
        return None;
    }
    let n = values.len() as f64;
    let (mut m2, mut m3, mut m4) = (0.0, 0.0, 0.0);
    for value in values {
        let d = value - mean;
        let d2 = d * d;
        m2 += d2;
        m3 += d2 * d;
        m4 += d2 * d2;
    }
    let (m2, m3, m4) = (m2 / n, m3 / n, m4 / n);
    (m2 > 0.0 && m2.is_finite() && m3.is_finite() && m4.is_finite()).then_some((m2, m3, m4))
}

/// Sample skewness as the adjusted Fisher-Pearson coefficient G1, the one
/// Excel's SKEW, SAS, SPSS and `scipy.stats.skew(bias=False)` print:
/// g1 · √(n(n − 1)) / (n − 2). `None` below three samples, where G1 is not
/// defined, and for a set with no spread.
pub fn skewness(values: &[f64]) -> Option<f64> {
    let n = values.len();
    if n < 3 {
        return None;
    }
    let (m2, m3, _) = central_moments(values)?;
    let n = n as f64;
    let g1 = m3 / m2.powf(1.5);
    let value = g1 * (n * (n - 1.0)).sqrt() / (n - 2.0);
    value.is_finite().then_some(value)
}

/// Sample excess kurtosis as G2, the one Excel's KURT, SAS, SPSS and
/// `scipy.stats.kurtosis(bias=False)` print: ((n + 1) g2 + 6)(n − 1) /
/// ((n − 2)(n − 3)), with g2 = m4 / m2² − 3. Zero for a normal population.
/// `None` below four samples, where G2 is not defined, and for a set with no
/// spread.
pub fn excess_kurtosis(values: &[f64]) -> Option<f64> {
    let n = values.len();
    if n < 4 {
        return None;
    }
    let (m2, _, m4) = central_moments(values)?;
    let n = n as f64;
    let g2 = m4 / (m2 * m2) - 3.0;
    let value = ((n + 1.0) * g2 + 6.0) * (n - 1.0) / ((n - 2.0) * (n - 3.0));
    value.is_finite().then_some(value)
}

/// Process capability against a lower and an upper limit, either optional.
///
/// Cp is the specification width over six sigma and exists only for a
/// two-sided specification. Cpk is the distance from the mean to the nearer
/// limit in three-sigma units; with one limit it is that limit's one-sided
/// index (Cpu or Cpl), which is what a capability study of a single-limit
/// process publishes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Capability {
    pub cp: Option<f64>,
    pub cpk: Option<f64>,
}

pub fn capability(mean: f64, sigma: f64, lower: Option<f64>, upper: Option<f64>) -> Capability {
    if !(sigma.is_finite() && sigma > 0.0 && mean.is_finite()) {
        return Capability::default();
    }
    let lower = lower.filter(|value| value.is_finite());
    let upper = upper.filter(|value| value.is_finite());
    let cp = match (lower, upper) {
        (Some(lower), Some(upper)) if upper > lower => Some((upper - lower) / (6.0 * sigma)),
        _ => None,
    };
    let cpu = upper.map(|upper| (upper - mean) / (3.0 * sigma));
    let cpl = lower.map(|lower| (mean - lower) / (3.0 * sigma));
    let cpk = match (cpu, cpl) {
        (Some(cpu), Some(cpl)) => Some(cpu.min(cpl)),
        (one, None) | (None, one) => one,
    };
    Capability {
        cp: cp.filter(|value| value.is_finite()),
        cpk: cpk.filter(|value| value.is_finite()),
    }
}

/// The standard normal density.
pub fn normal_pdf(z: f64) -> f64 {
    const NORMALIZER: f64 = 0.398_942_280_401_432_7; // 1 / sqrt(2π)
    NORMALIZER * (-0.5 * z * z).exp()
}

/// The standard normal cumulative distribution, Φ(z), to a double's
/// precision in both tails.
pub fn normal_cdf(z: f64) -> f64 {
    0.5 * libm::erfc(-z / std::f64::consts::SQRT_2)
}

/// The standard normal quantile, Φ⁻¹(p), for 0 < p < 1: Acklam's rational
/// approximation polished by one Halley step against [`normal_cdf`], which
/// leaves it at a double's precision.
pub fn normal_quantile(p: f64) -> Option<f64> {
    if !(p > 0.0 && p < 1.0) {
        return None;
    }
    const A: [f64; 6] = [
        -3.969_683_028_665_376e1,
        2.209_460_984_245_205e2,
        -2.759_285_104_469_687e2,
        1.383_577_518_672_69e2,
        -3.066_479_806_614_716e1,
        2.506_628_277_459_239,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e1,
        1.615_858_368_580_409e2,
        -1.556_989_798_598_866e2,
        6.680_131_188_771_972e1,
        -1.328_068_155_288_572e1,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -3.223_964_580_411_365e-1,
        -2.400_758_277_161_838,
        -2.549_732_539_343_734,
        4.374_664_141_464_968,
        2.938_163_982_698_783,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        3.224_671_290_700_398e-1,
        2.445_134_137_142_996,
        3.754_408_661_907_416,
    ];
    const LOW: f64 = 0.024_25;
    let tail = |q: f64| {
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    };
    let mut x = if p < LOW {
        tail((-2.0 * p.ln()).sqrt())
    } else if p > 1.0 - LOW {
        -tail((-2.0 * (1.0 - p).ln()).sqrt())
    } else {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    };
    let error = normal_cdf(x) - p;
    let u = error / normal_pdf(x);
    x -= u / (1.0 + 0.5 * x * u);
    x.is_finite().then_some(x)
}

/// A normal probability plot: each sorted sample against the standard
/// normal quantile of its plotting position, and how straight the points
/// lie.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbabilityPlot {
    /// (theoretical quantile, sample), the samples ascending.
    pub points: Vec<(f64, f64)>,
    /// The probability-plot correlation coefficient: Pearson's r of the
    /// points. 1 is a perfectly normal sample. `None` with no spread.
    pub correlation: Option<f64>,
}

/// Filliben's plotting positions, the ones `scipy.stats.probplot` uses:
/// 1 − 0.5^(1/n) for the smallest sample, 0.5^(1/n) for the largest, and
/// (i − 0.3175) / (n + 0.365) between.
pub fn plotting_positions(n: usize) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    let last = 0.5_f64.powf(1.0 / n as f64);
    (1..=n)
        .map(|i| {
            if i == n {
                last
            } else if i == 1 {
                1.0 - last
            } else {
                (i as f64 - 0.3175) / (n as f64 + 0.365)
            }
        })
        .collect()
}

/// The normal probability plot of an already sorted, finite sample set.
pub fn normal_probability_plot(sorted: &[f64]) -> Option<ProbabilityPlot> {
    if sorted.is_empty() {
        return None;
    }
    let quantiles = plotting_positions(sorted.len())
        .into_iter()
        .map(normal_quantile)
        .collect::<Option<Vec<_>>>()?;
    let correlation = correlation(&quantiles, sorted);
    Some(ProbabilityPlot {
        points: quantiles.into_iter().zip(sorted.iter().copied()).collect(),
        correlation,
    })
}

/// Filliben's lower 5 % points of the normal probability-plot correlation
/// (Technometrics 17, 1975, table 1), from 3 samples to 100.
const PPCC_FIVE_PERCENT: [(usize, f64); 58] = [
    (3, 0.879),
    (4, 0.868),
    (5, 0.879),
    (6, 0.888),
    (7, 0.898),
    (8, 0.906),
    (9, 0.912),
    (10, 0.918),
    (11, 0.923),
    (12, 0.928),
    (13, 0.932),
    (14, 0.935),
    (15, 0.939),
    (16, 0.941),
    (17, 0.944),
    (18, 0.946),
    (19, 0.949),
    (20, 0.951),
    (21, 0.952),
    (22, 0.954),
    (23, 0.956),
    (24, 0.957),
    (25, 0.959),
    (26, 0.960),
    (27, 0.961),
    (28, 0.962),
    (29, 0.963),
    (30, 0.964),
    (31, 0.965),
    (32, 0.966),
    (33, 0.967),
    (34, 0.967),
    (35, 0.968),
    (36, 0.969),
    (37, 0.970),
    (38, 0.970),
    (39, 0.971),
    (40, 0.972),
    (41, 0.972),
    (42, 0.973),
    (43, 0.973),
    (44, 0.974),
    (45, 0.974),
    (46, 0.975),
    (47, 0.975),
    (48, 0.976),
    (49, 0.976),
    (50, 0.977),
    (55, 0.979),
    (60, 0.980),
    (65, 0.981),
    (70, 0.982),
    (75, 0.983),
    (80, 0.984),
    (85, 0.985),
    (90, 0.985),
    (95, 0.986),
    (100, 0.987),
];

/// The probability-plot correlation under which `n` samples are not normal
/// at the 5 % level: Filliben's table to 100 samples, a count between two
/// of its rows read on the line between them; past it, Royston's (1993)
/// approximation for the Shapiro-Francia W', which the correlation's square
/// is, and which meets the table at 100. `None` under 3 samples.
#[must_use]
pub fn ppcc_critical_value(n: usize) -> Option<f64> {
    if n < 3 {
        return None;
    }
    if let Some(at) = PPCC_FIVE_PERCENT.iter().position(|(rows, _)| *rows >= n) {
        let (above, high) = PPCC_FIVE_PERCENT[at];
        if above == n || at == 0 {
            return Some(high);
        }
        let (below, low) = PPCC_FIVE_PERCENT[at - 1];
        let share = (n - below) as f64 / (above - below) as f64;
        return Some(low + (high - low) * share);
    }
    // ln(1 - W') is normal with this mean and spread; 1.6449 is its upper
    // 5 % point.
    let ln = (n as f64).ln();
    let mu = -1.2725 + 1.0521 * (ln.ln() - ln);
    let sigma = 1.0308 - 0.26758 * (ln.ln() + 2.0 / ln);
    Some((1.0 - (mu + 1.644_853_626_951_472_2 * sigma).exp()).sqrt())
}

/// What the probability-plot correlation test says of a sample's normality.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalityTest {
    /// The probability-plot correlation of the sample.
    pub correlation: f64,
    /// The correlation under which the sample is not normal at 5 %.
    pub critical: f64,
}

impl NormalityTest {
    /// Whether the sample is consistent with a normal population at 5 %.
    #[must_use]
    pub fn normal(&self) -> bool {
        self.correlation >= self.critical
    }
}

/// Filliben's probability-plot correlation test of normality at 5 % over the
/// finite values of `values`, in any order; `None` under 3 of them or with
/// no spread.
#[must_use]
pub fn ppcc_normality(values: &[f64]) -> Option<NormalityTest> {
    let mut sorted = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    sorted.sort_by(f64::total_cmp);
    let critical = ppcc_critical_value(sorted.len())?;
    let correlation = normal_probability_plot(&sorted)?.correlation?;
    Some(NormalityTest {
        correlation,
        critical,
    })
}

/// The `p` quantile of Student's t with `degrees` degrees of freedom;
/// `None` outside 0 < p < 1 or without a degree of freedom.
#[must_use]
pub fn student_t_quantile(p: f64, degrees: f64) -> Option<f64> {
    if !(p > 0.0 && p < 1.0 && degrees > 0.0) {
        return None;
    }
    if p < 0.5 {
        return student_t_quantile(1.0 - p, degrees).map(|t| -t);
    }
    // P(T <= t) for t >= 0.
    let below =
        |t: f64| 1.0 - 0.5 * regularized_beta(degrees / (degrees + t * t), degrees * 0.5, 0.5);
    invert(below, p)
}

/// The `p` quantile of the chi-square distribution with `degrees` degrees
/// of freedom; `None` outside 0 < p < 1 or without a degree of freedom.
#[must_use]
pub fn chi_square_quantile(p: f64, degrees: f64) -> Option<f64> {
    if !(p > 0.0 && p < 1.0 && degrees > 0.0) {
        return None;
    }
    invert(|x| regularized_gamma(degrees * 0.5, x * 0.5), p)
}

/// The x >= 0 at which the rising `cdf` reaches `p`, by bisection.
fn invert(cdf: impl Fn(f64) -> f64, p: f64) -> Option<f64> {
    let mut high = 1.0_f64;
    while cdf(high) < p {
        high *= 2.0;
        if !high.is_finite() {
            return None;
        }
    }
    let mut low = 0.0_f64;
    for _ in 0..200 {
        let middle = 0.5 * (low + high);
        if cdf(middle) < p {
            low = middle;
        } else {
            high = middle;
        }
        if high - low <= 1e-15 * high.max(1.0) {
            break;
        }
    }
    Some(0.5 * (low + high))
}

/// ln Γ(x) for x > 0, by Lanczos's approximation (g = 7, nine terms).
fn ln_gamma(x: f64) -> f64 {
    const TERMS: [f64; 9] = [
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
        let pi = std::f64::consts::PI;
        return (pi / (pi * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let t = x + 7.5;
    let sum = TERMS
        .iter()
        .enumerate()
        .skip(1)
        .fold(TERMS[0], |sum, (index, term)| {
            sum + term / (x + index as f64)
        });
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + sum.ln()
}

/// The regularized incomplete beta I_x(a, b), by its continued fraction
/// (Numerical Recipes 6.4) on whichever side it converges fast.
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
    let guard = |value: f64| if value.abs() < TINY { TINY } else { value };
    let (sum, plus, minus) = (a + b, a + 1.0, a - 1.0);
    let mut c = 1.0;
    let mut d = 1.0 / guard(1.0 - sum * x / plus);
    let mut h = d;
    for m in 1..10_000 {
        let m = f64::from(m);
        let twice = 2.0 * m;
        let even = m * (b - m) * x / ((minus + twice) * (a + twice));
        d = 1.0 / guard(1.0 + even * d);
        c = guard(1.0 + even / c);
        h *= d * c;
        let odd = -(a + m) * (sum + m) * x / ((a + twice) * (plus + twice));
        d = 1.0 / guard(1.0 + odd * d);
        c = guard(1.0 + odd / c);
        let step = d * c;
        h *= step;
        if (step - 1.0).abs() < 1e-16 {
            break;
        }
    }
    h
}

/// The regularized lower incomplete gamma P(a, x): its series below a + 1,
/// its continued fraction above (Numerical Recipes 6.2).
fn regularized_gamma(a: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let front = (-x + a * x.ln() - ln_gamma(a)).exp();
    if x < a + 1.0 {
        let (mut term, mut sum, mut at) = (1.0 / a, 1.0 / a, a);
        for _ in 0..10_000 {
            at += 1.0;
            term *= x / at;
            sum += term;
            if term.abs() < sum.abs() * 1e-16 {
                break;
            }
        }
        return sum * front;
    }
    const TINY: f64 = 1e-300;
    let guard = |value: f64| if value.abs() < TINY { TINY } else { value };
    let mut b = x + 1.0 - a;
    let mut c = 1.0 / TINY;
    let mut d = 1.0 / b;
    let mut h = d;
    for i in 1..10_000 {
        let i = f64::from(i);
        let an = -i * (i - a);
        b += 2.0;
        d = 1.0 / guard(an * d + b);
        c = guard(b + an / c);
        let step = d * c;
        h *= step;
        if (step - 1.0).abs() < 1e-16 {
            break;
        }
    }
    1.0 - front * h
}

#[cfg(test)]
mod tests;
