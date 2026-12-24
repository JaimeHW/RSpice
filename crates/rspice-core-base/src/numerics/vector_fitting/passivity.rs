//! Passivity of the fitted model: found by searches of its gain, the last of
//! them the Hamiltonian test, and enforced by small residue changes.
//!
//! **Finding.** A scattering model is passive when no singular value of
//! `S(jω)` exceeds 1 at any frequency. Two searches cover every frequency.
//! One goes from DC up at points as close as it takes for none of the model's
//! gain to fit between two ([`close_points`]). The other is for a model
//! without delays whose constant term is itself passive: the frequencies
//! where a singular value crosses 1 are exactly the imaginary eigenvalues of
//! its Hamiltonian matrix (Grivet-Talocia 2004), out of band too. Every band
//! between crossings is then sampled at its middle, alongside the data's
//! frequencies and a grid that runs a decade past the band. Either way each
//! band that exceeds 1 is reduced to its peak. Each point is first tested by
//! whether `1 − SᴴS` has a Cholesky factor, far cheaper than finding its
//! largest singular value, which is found only where the test fails.
//!
//! A model still being changed is looked at first at the points of the last
//! search, or at the grid before there was one: gain that shows there is
//! enough to go on with. One that shows none is searched at every frequency by
//! points, which take a small share of the time the eigenvalues do. The model
//! the fit gives back is called passive by the Hamiltonian ([`prove`]); one
//! with delays has no finite Hamiltonian, and is called so by the points.
//!
//! **Enforcing.** For any unit vectors `u` and `v` and any frequency,
//! `Re(uᴴ·S·v)` is at most the largest singular value of `S` and is linear
//! in the residues, so `Re(uᴴ·S·v) ≤ 1 − margin` is a half-space, a cut,
//! that holds every model passive with that margin. Taken from a model's
//! singular vectors where it gains, a cut leaves that model out. A sample's
//! error, as a share of its tolerance, is linear in the residues too, so
//! `Re(ū·e) ≤ aim`, with `u` the direction of the error `e` where it misses
//! the aim, is a cut that holds every model within it. Each round cuts
//! every peak of gain in each direction over the bound, and the samples
//! either side of it in each direction that gains, and each sample that
//! misses the aim by most among its neighbours, and takes the residues
//! nearest the fit that keep every cut gathered so far: nearest over the
//! data's samples, each measured against its own tolerance so a small entry
//! is not made to carry the change, and above the band, where there is no
//! data, against the bound itself. That least-squares problem is solved
//! through its dual, one non-negative multiplier per cut, by the active-set
//! method of Lawson and Hanson, each round starting from the last round's
//! multipliers. The rounds close in on the passive model nearest the fit
//! within its tolerance.
//!
//! **DC.** A DC value in the data is held exactly, so the operating point,
//! which reads it, and a transient's start, which the model gives, agree:
//! each entry's change is taken among those that leave its DC value alone.
//! A network without a path to ground passes DC whole, so its DC value sits
//! at 1, and near DC no change can take its model far below that: what a
//! change can take off the gain grows as the square of the frequency up to
//! the lowest pole. The margin a cut asks for grows with it, unless the DC
//! value leaves the margin itself. A cut asks for no more margin than the
//! fit's own gain, and for less once the tolerance proves to leave no room
//! for it: once the rounds stop gaining ground, or once the least change that
//! keeps every cut is more than two models within the tolerance can differ
//! by.
//!
//! Where two or more directions pass DC whole, the slope `A = dS/ds` there
//! must be symmetric between them, `uᵢᵀ·A·vⱼ = uⱼᵀ·A·vᵢ`: singular values that
//! meet at 1 part by the eigenvalues of `jω` times the antisymmetric share,
//! one of each pair up, so any share gains from DC on. Half-spaces only
//! close in on an equality, the gain left creeping towards DC round by
//! round, so it is met exactly: the fit is first moved to the nearest model
//! that has it, and every change is taken among those that keep it.
//!
//! **Finishing.** Without a DC value, what gain is left once it is under the
//! margin with every sample within the aim is taken off by scaling the whole
//! response, which lowers every singular value at every frequency alike.
//! Scaling would move a DC value too, so a model that holds one is cut on
//! until it is passive. One whose rounds stop gaining ground first takes the
//! round that was passive within the tolerance; where none was, it is scaled
//! all the same, and how far that moved its DC value is reported.
//!
//! A model of waves that arrive apart, from passive data with a DC value, has
//! the gain that is left taken off by a loss that starts from none at DC, as
//! soon as the tolerance leaves room for enough of it: the whole response times
//! `(p + (1 − l)·s)/(p + s)`, 1 at DC and `1 − l` far above `p`. A line that
//! loses nothing passes a wave on whole again at every half turn of its
//! length, all along the band. The residues would have to lose a little at
//! each of those and none at DC, which cuts at one after another only creep
//! towards, and this one pole does at all of them.
//!
//! Far above the band only the constant term is left, so one that could
//! exceed 1 there, with its delays turning its entries as they may, is first
//! replaced by the nearest that cannot, and the residues fitted again
//! around it.
//!
//! A model of passive data is always made passive, as a model that gains
//! where its network cannot would let a time-domain run grow without bound;
//! where the residues cannot reach it within the tolerance, the fit is
//! tightened while the data can be followed more closely, and what accuracy
//! is left is reported. For data that is not passive the change
//! is kept only when it moves no sample by more than its tolerance: an
//! amplifier's file stays active.

use super::dense::{TopSingular, all_under, singular_triplets, solve_square, top_singular};
use super::*;

/// How far over 1 a singular value may read from rounding alone: a thru or a
/// lossless network sits at exactly 1.
const ROUNDING: f64 = 1e-9;

/// The least margin the cuts ask for, as a share of the one they start with.
const LEAST_MARGIN: f64 = 1e-3;

/// One band where the model's largest singular value exceeds 1, at its peak.
#[derive(Debug, Clone)]
struct Violation {
    /// Scaled frequency of the peak.
    omega: f64,
    top: TopSingular,
    /// The sampled frequencies either side of the peak.
    beside: [f64; 2],
}

/// That a search of every frequency found no gain in a model. Only
/// [`find_every`] makes one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Passed {
    /// Whether that was the last search there is for the model: the one that
    /// solves its Hamiltonian, or for a model with delays, which has none, the
    /// one by points.
    last: bool,
}

/// How a model stands against passivity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Standing {
    /// The fit has no gain.
    Quiet(Passed),
    /// The fit gained, and has no gain left once changed; how far the change
    /// moved its DC value, where it did.
    Changed {
        passed: Passed,
        dc_change: Option<f64>,
    },
    /// The fit gains, and was kept.
    Gains {
        worst_singular_value: f64,
        frequency_hz: f64,
        kept_out: bool,
    },
}

impl Standing {
    fn gains(model: &RationalModel, worst: &Violation, kept_out: bool) -> Self {
        Self::Gains {
            worst_singular_value: worst.top.value,
            frequency_hz: worst.omega * model.omega_scale / std::f64::consts::TAU,
            kept_out,
        }
    }
}

/// Look for gain in `model` and, when `options` asks, enforce its passivity in
/// place: always for passive data, and otherwise only when the change stays
/// within the tolerance. The model's largest singular value as it came, or 1
/// when no gain was found, is returned beside how it stands; `None`, with the
/// model as it came, when that is `below` or more.
pub(super) fn settle(
    problem: &Problem,
    model: &mut RationalModel,
    options: &FitOptions,
    below: f64,
    abort: &dyn AbortSignal,
) -> Result<Option<(Standing, f64)>, FitError> {
    let mut points = Vec::new();
    let worst = match find(problem, model, &mut points, abort)? {
        Found::Nothing(passed) => return Ok(Some((Standing::Quiet(passed), 1.0))),
        Found::Gain(violations) => highest(violations),
    };
    let gain = worst.top.value;
    if gain >= below {
        return Ok(None);
    }
    let kept = |kept_out| Standing::gains(model, &worst, kept_out);
    if !options.enforce_passivity {
        return Ok(Some((kept(false), gain)));
    }
    let mut candidate = model.clone();
    let Some(Passive { passed, scaled }) = enforce(problem, &mut candidate, points, abort)? else {
        return Ok(Some((kept(true), gain)));
    };
    if !problem.passive_data && change(problem, model, &candidate) > 1.0 {
        return Ok(Some((kept(true), gain)));
    }
    let dc = problem.dc.as_deref().filter(|_| scaled);
    let dc_change = dc.map(|dc| dc_change(&candidate, dc));
    *model = candidate;
    Ok(Some((Standing::Changed { passed, dc_change }, gain)))
}

/// Put `model`, which stands as `standing`, to the last search there is, if it
/// has not passed that one yet. Gain that only this one finds is taken off by
/// scaling, or left where `options` ask for the model as it is. How the model
/// stands then, and whether it was scaled.
pub(super) fn prove(
    problem: &Problem,
    model: &mut RationalModel,
    standing: Standing,
    options: &FitOptions,
    abort: &dyn AbortSignal,
) -> Result<(Standing, bool), FitError> {
    match standing {
        Standing::Quiet(passed) | Standing::Changed { passed, .. } if !passed.last => {}
        _ => return Ok((standing, false)),
    }
    let last = |model: &RationalModel| Ok(find_every(problem, model, true, abort)?.found);
    let proved = match (last(model)?, standing) {
        (Found::Nothing(passed), Standing::Changed { dc_change, .. }) => {
            Standing::Changed { passed, dc_change }
        }
        (Found::Nothing(passed), _) => Standing::Quiet(passed),
        (Found::Gain(violations), _) if !options.enforce_passivity => {
            Standing::gains(model, &highest(violations), false)
        }
        (Found::Gain(_), _) => {
            let Passive { passed, .. } = scale(problem, model, abort, last)?;
            let dc_change = problem.dc.as_deref().map(|dc| dc_change(model, dc));
            return Ok((Standing::Changed { passed, dc_change }, true));
        }
    };
    Ok((proved, false))
}

/// The most `model`'s response at DC to any incident wave differs from
/// `dc`'s, as a share of that wave: the largest singular value of their
/// difference.
fn dc_change(model: &RationalModel, dc: &[f64]) -> f64 {
    let difference: Vec<Complex64> = model
        .dc()
        .iter()
        .zip(dc)
        .map(|(now, held)| Complex64::new(now - held, 0.0))
        .collect();
    top_singular(&difference, model.ports).value
}

/// How a model was made passive.
struct Passive {
    passed: Passed,
    /// Whether the cuts left gain that scaling the whole response took off.
    scaled: bool,
}

impl Passive {
    /// By cuts, or a loss, alone.
    fn cut(passed: Passed) -> Self {
        let scaled = false;
        Self { passed, scaled }
    }
}

/// The model's largest singular value at scaled frequency `omega`.
fn top_at(model: &RationalModel, omega: f64) -> TopSingular {
    let matrix = model.evaluate(Complex64::new(0.0, omega * model.omega_scale));
    top_singular(&matrix, model.ports)
}

/// What a search of a model comes to.
enum Found {
    /// Bands where the model gains, each at its peak: one at least.
    Gain(Vec<Violation>),
    Nothing(Passed),
}

/// The band that gains most.
fn highest(violations: Vec<Violation>) -> Violation {
    violations
        .into_iter()
        .max_by(|a, b| a.top.value.total_cmp(&b.top.value))
        .expect("gain is found in a band at least")
}

/// Look for gain in `model`: first at `points`, those of the last search of
/// every frequency, of the model it was changed from, or before there was one
/// at a grid. What gain they show is enough to go on with, though it need not
/// be all there is or the highest. A model that gains at none of them is
/// searched at every frequency, and the points of that search take their
/// place.
fn find(
    problem: &Problem,
    model: &RationalModel,
    points: &mut Vec<f64>,
    abort: &dyn AbortSignal,
) -> Result<Found, FitError> {
    if points.is_empty() && !model.has_delay() {
        *points = grid_points(problem, model);
    }
    let gaining = gaining_at(model, points, abort)?;
    let violations = peaks(model, points, &gaining, abort)?;
    if !violations.is_empty() {
        return Ok(Found::Gain(violations));
    }
    let search = find_every(problem, model, false, abort)?;
    *points = search.points;
    Ok(search.found)
}

/// A search of every frequency.
struct Search {
    /// The points the model was looked at, ascending.
    points: Vec<f64>,
    found: Found,
}

/// Search `model` at every frequency, for gain wherever there is any but where
/// its constant terms could gain on their own ([`bounded_constant`]): at
/// points close enough for none to fit between two, or by the crossings its
/// Hamiltonian gives. A model with delays has no Hamiltonian. For one without,
/// the points are the cheaper by far unless the model stays close to 1 over
/// long stretches, as a network that loses nothing does; they are given up
/// once they cost as much as the Hamiltonian, and not tried for the `last`
/// search.
fn find_every(
    problem: &Problem,
    model: &RationalModel,
    last: bool,
    abort: &dyn AbortSignal,
) -> Result<Search, FitError> {
    let close = |limit| close_points(model, problem.margin, limit, abort);
    let (by_points, last) = if model.has_delay() {
        (close(usize::MAX)?, true)
    } else if last {
        (None, true)
    } else {
        let by_points = close(points_worth_a_hamiltonian(model))?;
        let last = by_points.is_none();
        (by_points, last)
    };
    let Looked { points, gaining } = match by_points {
        Some(looked) => looked,
        None => {
            let points = crossing_points(problem, model, abort)?;
            let gaining = gaining_at(model, &points, abort)?;
            Looked { points, gaining }
        }
    };
    let violations = peaks(model, &points, &gaining, abort)?;
    let found = if violations.is_empty() {
        Found::Nothing(Passed { last })
    } else {
        Found::Gain(violations)
    };
    Ok(Search { points, found })
}

/// The points a model was looked at, ascending, and whether it gains at each.
struct Looked {
    points: Vec<f64>,
    gaining: Vec<bool>,
}

/// How many points `model` can be searched at for the time its Hamiltonian
/// takes. The eigenvalues of `n` rows take about as long as `n³` products, and
/// a point as long as a thousand and one for each residue.
fn points_worth_a_hamiltonian(model: &RationalModel) -> usize {
    // In 64 bits, which the cube needs where a pointer has fewer.
    let (ports, order) = (model.ports as u64, model.order() as u64);
    let rows = 2 * ports * order;
    let points = rows.saturating_pow(3) / (1000 + ports * ports * order);
    usize::try_from(points).unwrap_or(usize::MAX)
}

/// Whether `model` gains at each of `points`.
fn gaining_at(
    model: &RationalModel,
    points: &[f64],
    abort: &dyn AbortSignal,
) -> Result<Vec<bool>, FitError> {
    let mut gaining = Vec::with_capacity(points.len());
    for (i, &omega) in points.iter().enumerate() {
        if i % 64 == 0 {
            poll(abort)?;
        }
        let matrix = model.evaluate(Complex64::new(0.0, omega * model.omega_scale));
        gaining.push(!all_under(&matrix, model.ports, 1.0 + ROUNDING));
    }
    Ok(gaining)
}

/// The peak of each band of `model`'s gain that `points` show, `gaining` at
/// some of them.
fn peaks(
    model: &RationalModel,
    points: &[f64],
    gaining: &[bool],
    abort: &dyn AbortSignal,
) -> Result<Vec<Violation>, FitError> {
    let mut values = vec![f64::NEG_INFINITY; points.len()];
    for i in 0..points.len() {
        if i % 64 == 0 {
            poll(abort)?;
        }
        if gaining[i.saturating_sub(1)..=(i + 1).min(points.len() - 1)]
            .iter()
            .any(|&g| g)
        {
            values[i] = top_at(model, points[i]).value;
        }
    }
    let mut violations: Vec<Violation> = Vec::new();
    for i in 0..points.len() {
        let here = values[i];
        if !gaining[i] || here <= 1.0 + ROUNDING {
            continue;
        }
        let left = if i > 0 {
            values[i - 1]
        } else {
            f64::NEG_INFINITY
        };
        let right = values.get(i + 1).copied().unwrap_or(f64::NEG_INFINITY);
        if here < left || here < right {
            continue;
        }
        let lo = if i > 0 { points[i - 1] } else { points[i] };
        let hi = points.get(i + 1).copied().unwrap_or(points[i]);
        poll(abort)?;
        let omega = refine_peak(model, lo, points[i], hi);
        let top = top_at(model, omega);
        let top = if top.value >= here {
            top
        } else {
            top_at(model, points[i])
        };
        let omega = if top.value >= here { omega } else { points[i] };
        if violations
            .iter()
            .any(|v| (v.omega - omega).abs() <= 1e-9 * omega.max(1e-9))
        {
            continue;
        }
        violations.push(Violation {
            omega,
            top,
            beside: [lo, hi],
        });
    }
    Ok(violations)
}

/// The points at which a model without delays is looked at first.
fn grid_points(problem: &Problem, model: &RationalModel) -> Vec<f64> {
    let mut points: Vec<f64> = problem.s.iter().map(|s| s.im).collect();
    let low = problem.lowest_omega();
    // A log grid from a decade under the band to a decade past the
    // furthest pole or the band, whichever is further.
    let furthest = model
        .poles
        .iter()
        .fold(1.0_f64, |m, p| m.max(p.value().norm()));
    let grid = (4 * problem.sample_count()).max(400);
    let (start, end) = ((low / 10.0).ln(), (10.0 * furthest).ln());
    points.extend((0..=grid).map(|i| (start + (end - start) * i as f64 / grid as f64).exp()));
    points.push(0.0);
    // Far above the band only the constant term is left.
    points.push(FAR);
    in_order(points)
}

/// [`grid_points`], every frequency where a singular value of `model` crosses
/// 1, and the middle of every band between two.
fn crossing_points(
    problem: &Problem,
    model: &RationalModel,
    abort: &dyn AbortSignal,
) -> Result<Vec<f64>, FitError> {
    let mut points = grid_points(problem, model);
    if let Some(mut sorted) = hamiltonian_crossings(model, abort)? {
        sorted.sort_by(f64::total_cmp);
        let mut previous = 0.0;
        for &crossing in &sorted {
            points.push(crossing);
            points.push(0.5 * (previous + crossing));
            previous = crossing;
        }
        points.push(previous * 1.5 + 1e-3);
    }
    Ok(in_order(points))
}

/// `points` ascending, without those that are no frequency or the same but for
/// rounding.
fn in_order(mut points: Vec<f64>) -> Vec<f64> {
    points.retain(|w| w.is_finite() && *w >= 0.0);
    points.sort_by(f64::total_cmp);
    points.dedup_by(|a, b| (*a - *b).abs() <= 1e-14 * a.abs().max(1.0));
    points
}

/// Far above the band, where only the constant term of a model is left, in
/// scaled frequency.
const FAR: f64 = 1e6;

/// An eighth of a turn: how far the longest delay of a model may turn between
/// two points where it gains, for the peaks between them to be told apart.
const EIGHTH_TURN: f64 = std::f64::consts::FRAC_PI_4;

/// Scaled frequencies from DC up, ending with one without end, between which
/// no pole's term of `model` turns by more than half of [`EIGHTH_TURN`]. The
/// term turns as `atan((ω - β)/α)` does, so each pole's are even in that
/// angle.
fn pole_grid(model: &RationalModel) -> Vec<f64> {
    let mut points = vec![0.0, f64::INFINITY];
    for pole in &model.poles {
        let value = pole.value();
        for step in -3..=3 {
            let angle = 0.5 * EIGHTH_TURN * f64::from(step);
            points.push(value.im + value.re.abs() * angle.tan());
        }
    }
    points.retain(|w| *w >= 0.0);
    points.sort_by(f64::total_cmp);
    points.dedup();
    points
}

/// A model as the search for its gain reads it.
struct Searched<'a> {
    model: &'a RationalModel,
    parts: Vec<Part<'a>>,
}

/// One arrival of an entry.
struct Part<'a> {
    entry: usize,
    /// Its delay in scaled time.
    delay: f64,
    coefficients: &'a [f64],
    constant: f64,
    /// The size of its residue at each pole.
    residues: Vec<f64>,
}

/// A model at one frequency.
struct Point {
    omega: f64,
    /// The size of each arrival there.
    sizes: Vec<f64>,
    matrix: Vec<Complex64>,
    gains: bool,
}

impl Point {
    /// What the largest singular value is at least: the root mean square of
    /// them all.
    fn least(&self, ports: usize) -> f64 {
        let squares: f64 = self.matrix.iter().map(|value| value.norm_sqr()).sum();
        (squares / ports as f64).sqrt()
    }
}

impl<'a> Searched<'a> {
    fn new(model: &'a RationalModel) -> Self {
        let mut parts = Vec::new();
        for entry in 0..model.coefficients.len() {
            for (delay, coefficients, constant) in model.arrivals_of(entry) {
                let mut at = 0;
                let residues = model.poles.iter().map(|pole| {
                    let residue = match pole {
                        Pole::Real(_) => coefficients[at].abs(),
                        Pole::Pair(_) => coefficients[at].hypot(coefficients[at + 1]),
                    };
                    at += pole.width();
                    residue
                });
                parts.push(Part {
                    entry,
                    delay: delay * model.omega_scale,
                    coefficients,
                    constant,
                    residues: residues.collect(),
                });
            }
        }
        Self { model, parts }
    }

    /// The model at scaled frequency `omega`.
    fn at(&self, omega: f64) -> Point {
        let ports = self.model.ports;
        let mut basis = Vec::new();
        basis::evaluate(&self.model.poles, Complex64::new(0.0, omega), &mut basis);
        let (re, im): (Vec<f64>, Vec<f64>) = basis.iter().map(|phi| (phi.re, phi.im)).unzip();
        let mut sizes = Vec::with_capacity(self.parts.len());
        let mut matrix = vec![Complex64::ZERO; ports * ports];
        for part in &self.parts {
            let [re, im] = products([&re, &im], part.coefficients);
            let value = Complex64::new(re + part.constant, im);
            sizes.push(value.norm());
            matrix[part.entry] += if part.delay == 0.0 {
                value
            } else {
                value * Complex64::from_polar(1.0, -omega * part.delay)
            };
        }
        let gains = !all_under(&matrix, ports, 1.0 + ROUNDING);
        Point {
            omega,
            sizes,
            matrix,
            gains,
        }
    }

    /// The most the second derivative of the model's matrix with respect to
    /// scaled frequency can be, as a singular value, between `from` and `to`,
    /// or from `from` on up without a `to`; `None` where the model cannot gain
    /// there, whatever the phases of its arrivals.
    ///
    /// Each arrival is a delay times a sum of terms `r/(jω - p)`. Over the
    /// stretch a term is largest where it is nearest its pole, and so are its
    /// derivatives, which bounds the arrival's size and theirs; and its size
    /// is no further over what it is at the two ends than its slope takes it
    /// from them. One delay taken out of the whole matrix changes no singular
    /// value; the mean of the delays, each weighted by its arrival's size,
    /// leaves the least of them.
    fn curvature(&self, from: &Point, to: Option<&Point>) -> Option<f64> {
        let (lo, hi) = (from.omega, to.map_or(f64::INFINITY, |to| to.omega));
        // What a residue of 1 at each pole adds at most to a size, a slope
        // and a bend.
        let count = self.model.poles.len();
        let (mut sizes, mut slopes, mut bends) =
            (vec![0.0; count], vec![0.0; count], vec![0.0; count]);
        for (n, pole) in self.model.poles.iter().enumerate() {
            let value = pole.value();
            let mut add = |beta: f64| {
                let from = beta.clamp(lo, hi) - beta;
                let near = (value.re * value.re + from * from).sqrt().recip();
                sizes[n] += near;
                slopes[n] += near * near;
                bends[n] += 2.0 * near * near * near;
            };
            add(value.im);
            if matches!(pole, Pole::Pair(_)) {
                add(-value.im);
            }
        }
        let ports = self.model.ports;
        let mut bounds = Vec::with_capacity(self.parts.len());
        let mut most = vec![Complex64::ZERO; ports * ports];
        let (mut turned, mut whole) = (0.0, 0.0);
        for (m, part) in self.parts.iter().enumerate() {
            let [mut size, slope, bend] = products([&sizes, &slopes, &bends], &part.residues);
            size += part.constant.abs();
            if let Some(to) = to {
                size = size.min(0.5 * (from.sizes[m] + to.sizes[m] + slope * (hi - lo)));
            }
            most[part.entry] += size;
            turned += size * part.delay;
            whole += size;
            bounds.push((size, slope, bend));
        }
        if all_under(&most, ports, 1.0 + ROUNDING) {
            return None;
        }
        let mean = turned / whole;
        // No singular value is over the root of the largest row's sum times the
        // largest column's.
        let (mut rows, mut columns) = (vec![0.0; ports], vec![0.0; ports]);
        for (part, (size, slope, bend)) in self.parts.iter().zip(bounds) {
            let left = (part.delay - mean).abs();
            let bound = left * left * size + 2.0 * left * slope + bend;
            rows[part.entry / ports] += bound;
            columns[part.entry % ports] += bound;
        }
        let largest = |sums: Vec<f64>| sums.into_iter().fold(0.0, f64::max);
        Some((largest(rows) * largest(columns)).sqrt())
    }
}

/// Each of `rows` times `column`, summed.
fn products<const N: usize>(rows: [&[f64]; N], column: &[f64]) -> [f64; N] {
    const LANES: usize = 4;
    rows.map(|row| {
        let mut sums = [0.0; LANES];
        let (mut row, mut column) = (row.chunks_exact(LANES), column.chunks_exact(LANES));
        for (a, b) in row.by_ref().zip(column.by_ref()) {
            for lane in 0..LANES {
                sums[lane] += a[lane] * b[lane];
            }
        }
        let rest = row.remainder().iter().zip(column.remainder());
        sums.iter().sum::<f64>() + rest.map(|(a, b)| a * b).sum::<f64>()
    })
}

/// The points at which a model is searched, and whether it gains at each:
/// enough of them that a model that gains at none gains nowhere.
///
/// Let the largest singular value peak at `σ` between two points `h` apart.
/// With that peak's singular vectors, `Re(uᴴ·S·v)` is at `σ` there, level, and
/// nowhere above the largest singular value; so at the nearer point, `h/2`
/// away at most, that is `σ - K·h²/8` at least, where `K` bounds the second
/// derivative of `S` between them ([`Searched::curvature`]). Two points under
/// `1 - K·h²/8` have no gain between them, and any others get a point
/// halfway, until the model is seen to gain there.
///
/// Where it does gain at one of the two, the same bound says what the points
/// leave unseen: the peak between them is at `σ` at most `K·h²/8` over the
/// nearer point. A cut at a peak brings the model `margin` under 1 there, so
/// once `K·h²/8` is no more than a tenth of that share of what the model is
/// seen to gain, no peak left unseen between the two points matters beside
/// the ones that are cut. Far above the poles a long delay still turns, but
/// what it turns is small, and few points are enough there. Points an
/// [`EIGHTH_TURN`] of the longest delay apart are close enough whatever the
/// bound, and without a delay those of [`pole_grid`], where no pole's term
/// turns by more. `None` when it takes over `limit` points.
fn close_points(
    model: &RationalModel,
    margin: f64,
    limit: usize,
    abort: &dyn AbortSignal,
) -> Result<Option<Looked>, FitError> {
    let ports = model.ports;
    let searched = Searched::new(model);
    let longest = searched
        .parts
        .iter()
        .fold(0.0_f64, |most, part| most.max(part.delay));
    let spacing = EIGHTH_TURN / longest;
    let mut stretches = pole_grid(model);
    // Above the poles their terms fall away, and what is left are the constant
    // terms. Where those could gain on their own the search ends a decade past
    // the furthest pole.
    let end = if high_frequency_bound(&model.constants, ports, true) <= 1.0 + ROUNDING {
        FAR
    } else {
        let furthest = model.poles.iter().map(|pole| pole.value().norm());
        10.0 * furthest.fold(1.0, f64::max)
    };
    let first = searched.at(0.0);
    let (mut points, mut gaining) = (vec![0.0], vec![first.gains]);
    let mut from = first;
    let mut next = 1;
    while from.omega < end && next < stretches.len() {
        let mut to = stretches[next];
        if to.is_infinite() {
            if searched.curvature(&from, None).is_none() {
                break;
            }
            // What is left of the poles' terms halves each time.
            to = (2.0 * from.omega).max(1.0);
            stretches.insert(next, to);
        }
        next += 1;
        let to = searched.at(to);
        let most = searched.curvature(&from, Some(&to));
        let mut rest = vec![(to, most)];
        while let Some((to, most)) = rest.pop() {
            if points.len() % 64 == 0 {
                poll(abort)?;
            }
            if points.len() + rest.len() >= limit {
                return Ok(None);
            }
            let width = to.omega - from.omega;
            let done = most.is_none_or(|most| {
                let unseen = most * width * width / 8.0;
                if from.gains || to.gains {
                    // A point that gains is over 1 there.
                    let seen = from.least(ports).max(to.least(ports)).max(1.0);
                    return width <= spacing || unseen <= 0.1 * margin * seen;
                }
                let level = 1.0 + ROUNDING - unseen;
                level > 0.0
                    && all_under(&from.matrix, ports, level)
                    && all_under(&to.matrix, ports, level)
            });
            let middle = from.omega + 0.5 * width;
            if done || middle <= from.omega || middle >= to.omega {
                points.push(to.omega);
                gaining.push(to.gains);
                from = to;
            } else {
                // Over half of the way the bounds are closer.
                let middle = searched.at(middle);
                let after = searched.curvature(&middle, Some(&to));
                let before = searched.curvature(&from, Some(&middle));
                rest.push((to, after));
                rest.push((middle, before));
            }
        }
    }
    let far = searched.at(FAR.max(2.0 * from.omega));
    points.push(far.omega);
    gaining.push(far.gains);
    Ok(Some(Looked { points, gaining }))
}

/// The bands to cut of those in `violations`, ascending. Delays make a model
/// ripple, and where it gains it can gain at every ripple; but over a stretch
/// in which the poles' terms hold still, ripples that peak do so with the
/// delays at the same angles, and one cut, the worst's, lowers them all.
fn worst_of_each_stretch(model: &RationalModel, violations: Vec<Violation>) -> Vec<Violation> {
    if !model.has_delay() {
        return violations;
    }
    let grid = pole_grid(model);
    let mut kept: Vec<Violation> = Vec::new();
    let mut last = usize::MAX;
    for violation in violations {
        let stretch = grid.partition_point(|&w| w <= violation.omega);
        match kept.last_mut() {
            Some(worst) if stretch == last => {
                if violation.top.value > worst.top.value {
                    *worst = violation;
                }
            }
            _ => kept.push(violation),
        }
        last = stretch;
    }
    kept
}

/// The peak of the largest singular value between `lo` and `hi`, by golden
/// section from `mid`.
fn refine_peak(model: &RationalModel, mut lo: f64, mid: f64, mut hi: f64) -> f64 {
    if hi <= lo {
        return mid;
    }
    let ratio = (5.0_f64.sqrt() - 1.0) / 2.0;
    let mut x1 = hi - ratio * (hi - lo);
    let mut x2 = lo + ratio * (hi - lo);
    let mut f1 = top_at(model, x1).value;
    let mut f2 = top_at(model, x2).value;
    for _ in 0..60 {
        if (hi - lo) <= 1e-12 * hi.max(1e-12) {
            break;
        }
        if f1 < f2 {
            lo = x1;
            x1 = x2;
            f1 = f2;
            x2 = lo + ratio * (hi - lo);
            f2 = top_at(model, x2).value;
        } else {
            hi = x2;
            x2 = x1;
            f2 = f1;
            x1 = hi - ratio * (hi - lo);
            f1 = top_at(model, x1).value;
        }
    }
    0.5 * (lo + hi)
}

/// The scaled frequencies where a singular value of the model crosses 1,
/// from the imaginary eigenvalues of its Hamiltonian matrix; `None` when the
/// test does not apply (delays, or a constant term that is not passive).
fn hamiltonian_crossings(
    model: &RationalModel,
    abort: &dyn AbortSignal,
) -> Result<Option<Vec<f64>>, FitError> {
    if model.has_delay() || model.poles.is_empty() {
        return Ok(None);
    }
    let ports = model.ports;
    // Without a delay each entry has one arrival.
    let constant: Vec<f64> = model.constants.iter().map(|d| d[0]).collect();
    let d_complex: Vec<Complex64> = constant.iter().map(|&d| Complex64::new(d, 0.0)).collect();
    if top_singular(&d_complex, ports).value >= 1.0 {
        return Ok(None);
    }
    let (a_p, b_p) = basis::realisation(&model.poles);
    let width = b_p.len();
    let n = ports * width;
    let d = |k: usize, j: usize| constant[k * ports + j];
    let c = |k: usize, state: usize| model.coefficients[k * ports + state / width][state % width];
    let b = |state: usize, j: usize| {
        if state / width == j {
            b_p[state % width]
        } else {
            0.0
        }
    };
    let identity = |i: usize, j: usize| if i == j { 1.0 } else { 0.0 };
    // R = DᵀD - I and Q = DDᵀ - I, both negative definite here.
    let r: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..ports)
                .map(|j| (0..ports).map(|k| d(k, i) * d(k, j)).sum::<f64>() - identity(i, j))
                .collect()
        })
        .collect();
    let q: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..ports)
                .map(|j| (0..ports).map(|k| d(i, k) * d(j, k)).sum::<f64>() - identity(i, j))
                .collect()
        })
        .collect();
    let eye: Vec<Vec<f64>> = (0..ports)
        .map(|i| (0..ports).map(|j| identity(i, j)).collect())
        .collect();
    let (Some(r_inv), Some(q_inv)) = (
        solve_square(r, eye.clone(), abort)?,
        solve_square(q, eye, abort)?,
    ) else {
        return Ok(None);
    };
    poll(abort)?;
    // R⁻¹·Bᵀ and R⁻¹·Dᵀ·C, ports × states.
    let r_inv_bt: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|m| r_inv[i][m] * b(state, m)).sum())
                .collect()
        })
        .collect();
    let dt_c: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|k| d(k, i) * c(k, state)).sum())
                .collect()
        })
        .collect();
    let r_inv_dt_c: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|m| r_inv[i][m] * dt_c[m][state]).sum())
                .collect()
        })
        .collect();
    let q_inv_c: Vec<Vec<f64>> = (0..ports)
        .map(|i| {
            (0..n)
                .map(|state| (0..ports).map(|m| q_inv[i][m] * c(m, state)).sum())
                .collect()
        })
        .collect();
    let d_r_inv_bt: Vec<Vec<f64>> = (0..ports)
        .map(|k| {
            (0..n)
                .map(|state| (0..ports).map(|i| d(k, i) * r_inv_bt[i][state]).sum())
                .collect()
        })
        .collect();
    poll(abort)?;
    let mut m = vec![vec![0.0; 2 * n]; 2 * n];
    for row in 0..n {
        let block = row / width;
        let local = row % width;
        for col in 0..n {
            let a = if col / width == block {
                a_p[local][col % width]
            } else {
                0.0
            };
            let a_t = if col / width == block {
                a_p[col % width][local]
            } else {
                0.0
            };
            // B·X has row `row` equal to b_p[local]·X[block].
            m[row][col] = a - b_p[local] * r_inv_dt_c[block][col];
            m[row][n + col] = -b_p[local] * r_inv_bt[block][col];
            let ct = |y: &Vec<Vec<f64>>| (0..ports).map(|k| c(k, row) * y[k][col]).sum::<f64>();
            m[n + row][col] = ct(&q_inv_c);
            m[n + row][n + col] = -a_t + ct(&d_r_inv_bt);
        }
    }
    let eigenvalues = eigenvalues(&m, abort)?;
    Ok(Some(
        eigenvalues
            .into_iter()
            .filter(|lambda| lambda.im > 0.0 && lambda.re.abs() <= 1e-4 * lambda.norm().max(1e-3))
            .map(|lambda| lambda.im)
            .collect(),
    ))
}

/// Enforce passivity on `model` in place, last searched at `points`; `None`
/// when it could not be made passive.
fn enforce(
    problem: &Problem,
    model: &mut RationalModel,
    points: Vec<f64>,
    abort: &dyn AbortSignal,
) -> Result<Option<Passive>, FitError> {
    // Far above the band the model is its constant term, which no residue
    // reaches. One that could gain there is replaced first, and the residues
    // fitted again around it.
    if let Some(constant) = bounded_constant(model, problem.margin) {
        *model = problem
            .identify_around(&model.poles, Some(&constant), abort)?
            .0;
    }
    if model.order() == 0 {
        return Ok(match find_every(problem, model, false, abort)?.found {
            Found::Nothing(passed) => Some(Passive::cut(passed)),
            Found::Gain(_) => None,
        });
    }
    let Some(metric) = Metric::new(problem, model, abort)? else {
        return Ok(None);
    };
    metric.meet(&mut model.coefficients);
    let mut closing = Closing {
        fitted: model.coefficients.clone(),
        metric,
        cuts: Cuts::default(),
        multipliers: Vec::new(),
        points,
    };
    closing.close_in(problem, model, abort)
}

/// The rounds that close in on the passive model nearest a fit.
struct Closing {
    /// The fit's residues, entries by rows, moved to keep the metric's
    /// equalities.
    fitted: Vec<Vec<f64>>,
    metric: Metric,
    cuts: Cuts,
    /// The last round's multipliers, from which the next round's search
    /// starts: its cuts are the last round's and more.
    multipliers: Vec<f64>,
    /// The points of the last search of every frequency, where each round
    /// looks first.
    points: Vec<f64>,
}

impl Closing {
    /// Bring `model`, whose residues are the fit's, to the passive model
    /// nearest the fit within its tolerance; `None` when no change does.
    fn close_in(
        &mut self,
        problem: &Problem,
        model: &mut RationalModel,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Passive>, FitError> {
        let accuracy = Accuracy::new(problem, model);
        // Each round's worst excess over 1, and its worst miss over the aim.
        let mut gains: Vec<f64> = Vec::new();
        let mut misses: Vec<f64> = Vec::new();
        // The best round: one that met the aim if any did, then the least
        // gain.
        let mut best: Option<(RationalModel, bool, f64)> = None;
        // The passive round nearest the aim.
        let mut passive: Option<(RationalModel, f64, Passed)> = None;
        // The margin the cuts ask for.
        let mut margin = problem.margin;
        // The most a change worth making costs.
        let mut most = f64::INFINITY;
        loop {
            poll(abort)?;
            let (violations, passed) = match find(problem, model, &mut self.points, abort)? {
                Found::Gain(violations) => (violations, None),
                Found::Nothing(passed) => (Vec::new(), Some(passed)),
            };
            let peaks = accuracy.peaks(model);
            if let Some(passed) = passed
                && peaks.is_empty()
            {
                return Ok(Some(Passive::cut(passed)));
            }
            if accuracy.held
                && let Some((lossy, passed)) = accuracy.with_loss(model, &violations, abort)?
            {
                *model = lossy;
                return Ok(Some(Passive::cut(passed)));
            }
            let gain = violations
                .iter()
                .map(|v| v.top.value - 1.0)
                .fold(0.0_f64, f64::max);
            let miss = peaks
                .iter()
                .map(|peak| peak.miss - accuracy.aim)
                .fold(0.0_f64, f64::max);
            if self.cuts.is_empty() {
                if problem.dc.is_some() && gain > 0.0 {
                    margin = margin.min(gain);
                }
                most = accuracy.most_worth_making(model);
            }
            gains.push(gain);
            misses.push(miss);
            let met = miss <= 0.0;
            if let Some(passed) = passed
                && passive.as_ref().is_none_or(|&(_, least, _)| miss < least)
            {
                passive = Some((model.clone(), miss, passed));
            }
            if best.as_ref().is_none_or(|&(_, was_met, least)| {
                (met && !was_met) || (met == was_met && gain < least)
            }) {
                best = Some((model.clone(), met, gain));
            }
            // What gain is left is taken off by scaling the whole response,
            // which lowers every singular value at every frequency by the
            // same share: once it is under the margin with the aim met, which
            // moves no sample by more than the room the aim leaves, unless
            // the data has a DC value the scaling would move; or once the
            // cuts gain no more ground, each round's peaks rising again
            // between them.
            let settled = |history: &[f64]| {
                history.last().is_some_and(|&last| last <= 0.0) || stalled(history)
            };
            let stuck = settled(&gains) && settled(&misses);
            if stuck && problem.dc.is_some() {
                if let Some((within, _, passed)) =
                    passive.take_if(|(_, miss, _)| accuracy.aim + *miss <= problem.room)
                {
                    *model = within;
                    return Ok(Some(Passive::cut(passed)));
                }
                // The tolerance leaves no room for this margin.
                if margin > LEAST_MARGIN * problem.margin {
                    margin *= 0.1;
                    self.cuts.ask_for(margin);
                    self.multipliers.clear();
                    gains.clear();
                    misses.clear();
                }
            }
            if (problem.dc.is_none() && gain <= problem.margin && met)
                || (stuck && !gains.is_empty())
            {
                *model = best.expect("a round was kept").0;
                let points = &mut self.points;
                let look = |model: &RationalModel| find(problem, model, points, abort);
                return scale(problem, model, abort, look).map(Some);
            }
            // Each peak is cut in every direction over the bound, and the
            // samples either side of it in every direction that gains, as a
            // peak pushed down at one frequency tends to reappear beside it.
            // Each sample that misses the aim most among its neighbours is
            // cut in the direction of its miss.
            let violations = worst_of_each_stretch(model, violations);
            let mut beside: Vec<f64> = violations.iter().flat_map(|v| v.beside).collect();
            beside.sort_by(f64::total_cmp);
            beside.dedup();
            for violation in &violations {
                poll(abort)?;
                self.cuts.add(
                    problem,
                    model,
                    (violation.omega, 1.0 - margin),
                    margin,
                    &self.metric,
                );
            }
            for omega in beside {
                poll(abort)?;
                self.cuts.add(
                    problem,
                    model,
                    (omega, 1.0 + ROUNDING),
                    margin,
                    &self.metric,
                );
            }
            for peak in &peaks {
                poll(abort)?;
                let (row, constant) = accuracy.cut(model, peak);
                self.cuts
                    .add_row(peak.entry, row, accuracy.aim - constant, &self.metric);
            }
            // The least change from the fit, in the metric, that keeps every
            // cut.
            let lambda = loop {
                let limits: Vec<f64> = self
                    .cuts
                    .gradients
                    .iter()
                    .zip(&self.cuts.bounds)
                    .map(|(gradient, bound)| bound - dot(gradient, &self.fitted))
                    .collect();
                match nonnegative_quadratic(
                    &self.cuts.system,
                    &limits,
                    &self.multipliers,
                    most,
                    abort,
                )? {
                    Some(Least::At(lambda)) => break lambda,
                    // No model within the tolerance leaves this margin.
                    Some(Least::CostsMore) => {}
                    None => return Ok(None),
                }
                if let Some((within, _, passed)) =
                    passive.take_if(|(_, miss, _)| accuracy.aim + *miss <= problem.room)
                {
                    *model = within;
                    return Ok(Some(Passive::cut(passed)));
                }
                if problem.dc.is_none() || margin <= LEAST_MARGIN * problem.margin {
                    *model = best.expect("a round was kept").0;
                    let points = &mut self.points;
                    let look = |model: &RationalModel| find(problem, model, points, abort);
                    return scale(problem, model, abort, look).map(Some);
                }
                margin *= 0.1;
                self.cuts.ask_for(margin);
                self.multipliers.clear();
                gains.clear();
                misses.clear();
            };
            model.coefficients.clone_from(&self.fitted);
            for (&weight, scaled) in lambda.iter().zip(&self.cuts.scaled) {
                if weight == 0.0 {
                    continue;
                }
                for (row, scaled) in model.coefficients.iter_mut().zip(scaled) {
                    for (value, scaled) in row.iter_mut().zip(scaled) {
                        *value -= weight * scaled;
                    }
                }
            }
            if model.coefficients.iter().flatten().any(|c| !c.is_finite()) {
                return Ok(None);
            }
            self.multipliers = lambda;
        }
    }
}

/// Take what gain `search` finds in `model` off by scaling its whole response,
/// until it finds none.
fn scale(
    problem: &Problem,
    model: &mut RationalModel,
    abort: &dyn AbortSignal,
    mut search: impl FnMut(&RationalModel) -> Result<Found, FitError>,
) -> Result<Passive, FitError> {
    // A DC value moves with the rest, so no further than the gain asks.
    let under = if problem.dc.is_some() {
        LEAST_MARGIN * problem.margin
    } else {
        problem.margin
    };
    let mut scaled = false;
    // A search of a model that gains can miss a peak over those it finds,
    // which the next one, of the model scaled by them, then sees; the two
    // together scale it as the one peak would have. Each round scales by less
    // than 1, and the last search, of every frequency, finds no gain at all.
    loop {
        poll(abort)?;
        let peak = match search(model)? {
            Found::Nothing(passed) => return Ok(Passive { passed, scaled }),
            Found::Gain(violations) => highest(violations).top.value,
        };
        scaled = true;
        let share = (1.0 - under) / peak;
        model
            .coefficients
            .iter_mut()
            .flatten()
            .for_each(|c| *c *= share);
        model
            .constants
            .iter_mut()
            .flatten()
            .for_each(|d| *d *= share);
    }
}

/// `model` with every response times `(p + (1 − loss)·s)/(p + s)`, `p` the
/// scaled frequency `corner`: 1 at DC and `1 − loss` far above the corner,
/// within `loss` of 1 everywhere. It adds the pole `−p`.
fn with_loss(model: &RationalModel, loss: f64, corner: f64) -> RationalModel {
    let at = |s: Complex64| (corner + (1.0 - loss) * s) / (corner + s);
    // What of `1/(s − a)` times the loss falls to the new pole.
    let over = |a: Complex64| -loss * corner / (corner + a);
    let mut lossy = model.clone();
    let order = model.order();
    for (row, constants) in lossy.coefficients.iter_mut().zip(&mut lossy.constants) {
        let mut residues = Vec::with_capacity(constants.len() * (order + 1));
        for (old, constant) in row.chunks(order).zip(constants) {
            let mut last = *constant * loss * corner;
            let mut old = old.iter();
            let mut next = || *old.next().expect("a coefficient for every state");
            for pole in &model.poles {
                match *pole {
                    Pole::Real(a) => {
                        let (a, residue) = (Complex64::new(a, 0.0), next());
                        residues.push(residue * at(a).re);
                        last += residue * over(a).re;
                    }
                    Pole::Pair(a) => {
                        let residue = Complex64::new(next(), next());
                        let new = residue * at(a);
                        residues.extend([new.re, new.im]);
                        last += 2.0 * (residue * over(a)).re;
                    }
                }
            }
            residues.push(last);
            *constant *= 1.0 - loss;
        }
        *row = residues;
    }
    lossy.poles.push(Pole::Real(-corner));
    lossy
}

/// How far a model being made passive is from the data, as a share of each
/// sample's tolerance, and the cuts that hold it to the aim. A DC value
/// needs none: the changes leave it where the fit put it.
struct Accuracy<'a> {
    problem: &'a Problem,
    /// The basis at each sample.
    rows: Vec<Vec<Complex64>>,
    /// The share of its tolerance no sample may miss by: of the
    /// [`Problem::room`] there is, all but what the scaling needs that takes
    /// off a gain under the margin. That moves a unit response by twice the
    /// margin at most, a fifth of its tolerance. A fit that misses its
    /// tolerance, as one of a set order can, is held to its own worst miss.
    aim: f64,
    /// Whether the model is one of waves that arrive apart, from passive data
    /// with a DC value it must keep. Scaling is not how its gain is taken off,
    /// so a fit further off than the aim is held to its own worst miss from
    /// the start: where noise is what keeps it there, no change of the
    /// residues brings it nearer.
    held: bool,
}

/// A sample that misses the aim.
struct Miss {
    entry: usize,
    sample: usize,
    /// Its miss as a share of its tolerance.
    miss: f64,
}

impl<'a> Accuracy<'a> {
    fn new(problem: &'a Problem, model: &RationalModel) -> Self {
        let mut accuracy = Self {
            problem,
            rows: problem.basis_rows(&model.poles),
            aim: problem.room * (1.0 - 2.0 * MARGIN),
            held: problem.passive_data && problem.dc.is_some() && problem.has_arrivals(),
        };
        let worst = accuracy
            .peaks(model)
            .iter()
            .map(|peak| peak.miss)
            .fold(0.0_f64, f64::max);
        if worst > problem.room || accuracy.held {
            accuracy.aim = accuracy.aim.max(worst);
        }
        accuracy
    }

    /// The most a change of the fit `model` worth making can cost in the
    /// metric: two models within the aim differ by twice the aim at each
    /// sample, and above the band, where the metric counts as many points at a
    /// tolerance of 1, an entry of the fit and one of a passive model, which
    /// is 1 at most, by no more than both their sizes. A fit that gains
    /// hundreds does so at a few resonances and is small at the other points,
    /// so its sizes tell a hopeless one from the start, where its gain would
    /// leave room for rounds of cuts.
    fn most_worth_making(&self, model: &RationalModel) -> f64 {
        let points = (self.rows.len() * self.problem.responses.len()) as f64;
        let above: f64 = self
            .problem
            .beyond(&model.poles)
            .iter()
            .flat_map(|(omega, _)| model.evaluate(Complex64::new(0.0, omega * model.omega_scale)))
            .map(|value| (1.0 + value.norm()).powi(2))
            .sum();
        points * (2.0 * self.aim.max(self.problem.room)).powi(2) + above
    }

    /// Entry `entry`'s weighted error at sample `i`.
    fn error(&self, model: &RationalModel, entry: usize, i: usize) -> Complex64 {
        let value = self.problem.fitted(model, entry, i, &self.rows[i]);
        (value - self.problem.responses[entry][i]) * self.problem.weights[entry][i]
    }

    /// Each entry's samples that miss the aim by most among their
    /// neighbours.
    fn peaks(&self, model: &RationalModel) -> Vec<Miss> {
        let mut peaks = Vec::new();
        let samples = self.rows.len();
        for entry in 0..model.coefficients.len() {
            let misses: Vec<f64> = (0..samples)
                .map(|i| self.error(model, entry, i).norm())
                .collect();
            for (i, &miss) in misses.iter().enumerate() {
                let before = if i > 0 { misses[i - 1] } else { 0.0 };
                let after = misses.get(i + 1).copied().unwrap_or(0.0);
                if miss > self.aim + ROUNDING && miss >= before && miss > after {
                    peaks.push(Miss {
                        entry,
                        sample: i,
                        miss,
                    });
                }
            }
        }
        peaks
    }

    /// `model`, whose gain peaks at `violations`, made passive by a loss that
    /// grows from none at DC to about twice the gain it takes off, or to the
    /// most every sample has room for where that is less, with the margin's
    /// share of the tolerance left over. `None` where that is not enough.
    fn with_loss(
        &self,
        model: &RationalModel,
        violations: &[Violation],
        abort: &dyn AbortSignal,
    ) -> Result<Option<(RationalModel, Passed)>, FitError> {
        let most = self.problem.room * (1.0 - MARGIN);
        let mut loss = 1.0_f64;
        for entry in 0..model.coefficients.len() {
            for (i, row) in self.rows.iter().enumerate() {
                let value = self.problem.fitted(model, entry, i, row).norm();
                let left = most - self.error(model, entry, i).norm();
                loss = loss.min(left / (value * self.problem.weights[entry][i]));
            }
        }
        // A loss with its corner at the highest peak takes that off at about
        // twice its gain, and from there or a lower corner, though never one
        // under the lowest peak, every other. More would add error for
        // nothing.
        let top = violations.iter().map(|v| v.top.value).fold(1.0, f64::max);
        loss = loss.min(1.0 - (2.0 / (top * top) - 1.0).max(0.0).sqrt());
        // The highest corner whose loss takes the gain off at every peak.
        let mut corner = f64::INFINITY;
        let mut violations = violations.to_vec();
        let mut gains = Vec::new();
        while !violations.is_empty() {
            for violation in &violations {
                let gain = top_at(model, violation.omega).value.powi(2);
                let least = gain * (1.0 - loss).powi(2);
                // Nothing at DC is taken off by a loss that is none there.
                if loss <= 0.0 || least >= 1.0 || violation.omega == 0.0 {
                    return Ok(None);
                }
                corner = corner.min(violation.omega * ((1.0 - least) / (gain - 1.0)).sqrt());
            }
            let lossy = with_loss(model, loss, corner);
            violations = match find_every(self.problem, &lossy, false, abort)?.found {
                Found::Nothing(passed) => return Ok(Some((lossy, passed))),
                Found::Gain(violations) => violations,
            };
            let left = violations.iter().map(|v| v.top.value - 1.0);
            gains.push(left.fold(0.0_f64, f64::max));
            if stalled(&gains) {
                return Ok(None);
            }
        }
        Ok(None)
    }

    /// The cut that holds `peak`'s error in the direction it misses to the
    /// aim: its gradient over the entry's residues, and the share of the
    /// error that does not depend on them.
    fn cut(&self, model: &RationalModel, peak: &Miss) -> (Vec<f64>, f64) {
        let (entry, i) = (peak.entry, peak.sample);
        let error = self.error(model, entry, i);
        let toward = error.conj() / error.norm();
        let weight = self.problem.weights[entry][i];
        let row = self
            .problem
            .entry_row(entry, i, &self.rows[i])
            .iter()
            .map(|phi| (toward * phi * weight).re)
            .collect();
        let constant = self.problem.constant_at(entry, i, &model.constants[entry]);
        let fixed = (toward * (constant - self.problem.responses[entry][i]) * weight).re;
        (row, fixed)
    }
}

/// Half-spaces of residues every passive model lies in. For unit vectors
/// `u` and `v` and any frequency, `Re(uᴴ·S·v)` is at most the largest
/// singular value of `S`, and it is linear in the residues; so `Re(uᴴ·S·v) ≤
/// 1 - margin` holds for every model passive with that margin. Taken from a
/// model's singular vectors where it gains, the cut leaves that model out
/// and keeps every passive one, and the cuts gathered round by round close
/// in on the passive models nearest the fit.
#[derive(Default)]
struct Cuts {
    /// Each cut's coefficients against the residues, entries by rows.
    gradients: Vec<Vec<Vec<f64>>>,
    /// Each cut's gradient through the metric, `P_e·a_e`.
    scaled: Vec<Vec<Vec<f64>>>,
    /// Each cut's bound on `aᵀ·c`.
    bounds: Vec<f64>,
    /// What bounds each cut on the gain; `None` for a cut on a sample's
    /// error.
    gains: Vec<Option<GainBound>>,
    /// `H_ml = Σ_e a_meᵀ·P_e·a_le`.
    system: Vec<Vec<f64>>,
}

/// The bound of a cut on the model's gain in one pair of directions.
#[derive(Debug, Clone, Copy)]
struct GainBound {
    /// The share of the gain the residues do not reach.
    constant: f64,
    /// The share of a margin a change can reach at the cut's frequency: all
    /// of it, except near a DC value at 1 that every change keeps.
    reach: f64,
}

impl GainBound {
    /// The bound on `aᵀ·c` that asks for `margin`. Every passive model keeps
    /// under 1, so a bound between `1 − margin` and 1 still leaves out a
    /// model that gains there.
    fn asking(&self, margin: f64) -> f64 {
        1.0 - margin * self.reach - self.constant
    }
}

impl Cuts {
    fn is_empty(&self) -> bool {
        self.bounds.is_empty()
    }

    /// Ask every cut on the gain for `margin`.
    fn ask_for(&mut self, margin: f64) {
        for (bound, gain) in self.bounds.iter_mut().zip(&self.gains) {
            if let Some(gain) = gain {
                *bound = gain.asking(margin);
            }
        }
    }

    /// Add a cut asking for `margin` for each singular value of `model` over
    /// `floor` at scaled frequency `omega`, or for the largest when none is.
    fn add(
        &mut self,
        problem: &Problem,
        model: &RationalModel,
        (omega, floor): (f64, f64),
        margin: f64,
        metric: &Metric,
    ) {
        let ports = model.ports;
        let s = Complex64::new(0.0, omega);
        let matrix = model.evaluate(Complex64::new(0.0, omega * model.omega_scale));
        let mut triplets = singular_triplets(&matrix, ports, floor);
        if triplets.is_empty() {
            triplets.push(top_singular(&matrix, ports));
        }
        // A model that holds a DC value is that value and what its residues
        // add above DC, which near DC is far smaller than either.
        let mut basis = Vec::new();
        let mut at_dc = Vec::new();
        if problem.dc.is_some() {
            basis::evaluate_from_dc(&model.poles, s, &mut basis);
            basis::evaluate(&model.poles, Complex64::ZERO, &mut at_dc);
        } else {
            basis::evaluate(&model.poles, s, &mut basis);
        }
        // The share of the margin a change that keeps the DC value can reach
        // here: it grows as the square of the frequency up to the lowest pole,
        // and is never under what the DC value leaves.
        let reach = problem.dc.as_ref().map_or(1.0, |dc| {
            let dc: Vec<Complex64> = dc.iter().map(|&d| Complex64::new(d, 0.0)).collect();
            let left = (1.0 - top_singular(&dc, ports).value) / problem.margin;
            let lowest = model
                .poles
                .iter()
                .fold(f64::INFINITY, |least, pole| least.min(pole.value().norm()));
            let near = omega * omega / (omega * omega + lowest * lowest);
            near.max(left.clamp(0.0, 1.0))
        });
        for triplet in triplets {
            let mut gradient = Vec::with_capacity(ports * ports);
            let mut constant = 0.0;
            for k in 0..ports {
                for j in 0..ports {
                    let entry = k * ports + j;
                    let delays = &problem.delays[entry];
                    let constants = &model.constants[entry];
                    let factor = triplet.left[k].conj() * triplet.right[j] * (-s * delays[0]).exp();
                    let fixed = problem.dc.as_ref().map_or(constants[0], |dc| dc[entry]);
                    constant += (factor * fixed).re;
                    let mut row: Vec<f64> = basis.iter().map(|phi| (factor * phi).re).collect();
                    for (delay, d) in delays[1..].iter().zip(&constants[1..]) {
                        let angle = -omega * (delay - delays[0]);
                        let turned = factor * Complex64::from_polar(1.0, angle);
                        if problem.dc.is_some() {
                            // The first constant makes up the DC value, so an
                            // arrival counts by what it differs from its own
                            // value there: `e^{jx} - 1`, exact near DC.
                            let from_dc = factor
                                * Complex64::new(-2.0 * (0.5 * angle).sin().powi(2), angle.sin());
                            constant += (from_dc * d).re;
                            row.extend(
                                basis
                                    .iter()
                                    .zip(&at_dc)
                                    .map(|(phi, at_dc)| (turned * phi + from_dc * at_dc).re),
                            );
                        } else {
                            constant += (turned * d).re;
                            row.extend(basis.iter().map(|phi| (turned * phi).re));
                        }
                    }
                    gradient.push(row);
                }
            }
            let gain = GainBound { constant, reach };
            self.push(gradient, gain.asking(margin), Some(gain), metric);
        }
    }

    /// Add the cut `row·c ≤ bound` on entry `entry`'s residues `c`.
    fn add_row(&mut self, entry: usize, row: Vec<f64>, bound: f64, metric: &Metric) {
        let mut gradient = vec![Vec::new(); metric.inverses.len()];
        gradient[entry] = row;
        self.push(gradient, bound, None, metric);
    }

    /// Add the cut `Σ_e gradient_e·c_e ≤ bound`.
    fn push(
        &mut self,
        gradient: Vec<Vec<f64>>,
        bound: f64,
        gain: Option<GainBound>,
        metric: &Metric,
    ) {
        let scaled = metric.through(&gradient);
        let row: Vec<f64> = self
            .gradients
            .iter()
            .map(|other| dot(other, &scaled))
            .collect();
        for (existing, value) in self.system.iter_mut().zip(&row) {
            existing.push(*value);
        }
        let mut last = row;
        last.push(dot(&gradient, &scaled));
        self.system.push(last);
        self.gradients.push(gradient);
        self.scaled.push(scaled);
        self.bounds.push(bound);
        self.gains.push(gain);
    }
}

/// What a residue change costs, and which changes are allowed.
struct Metric {
    /// Each entry's inverse metric.
    inverses: Vec<Vec<Vec<f64>>>,
    /// What keeps the DC value of an entry of several arrivals.
    kept: Vec<Option<Kept>>,
    /// The equalities every change keeps.
    equalities: Vec<Equality>,
}

/// What takes from an entry's change the rounding that would move its DC value.
/// The bases of arrivals that come close together are nearly one, and a change
/// taken through an inverse metric that tells them apart loses many digits.
struct Kept {
    /// The basis at DC, `φ₀`.
    at_dc: Vec<f64>,
    /// `P·φ₀/(φ₀ᵀ·P·φ₀)`: the least change that moves the DC value by 1.
    toward: Vec<f64>,
}

/// An equality `eᵀ·c = value` on the residues, scaled so that `eᵀ·P·e = 1`
/// and taken free of the others under the metric.
struct Equality {
    gradient: Vec<Vec<f64>>,
    /// `P·e`.
    scaled: Vec<Vec<f64>>,
    value: f64,
}

impl Metric {
    fn new(
        problem: &Problem,
        model: &RationalModel,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, FitError> {
        let Some((inverses, kept)) = inverse_metrics(problem, model, abort)? else {
            return Ok(None);
        };
        let mut metric = Self {
            inverses,
            kept,
            equalities: Vec::new(),
        };
        if let Some(dc) = &problem.dc {
            for (gradient, value) in lossless_at_dc(problem, model, dc) {
                metric.hold(gradient, value);
            }
        }
        Ok(Some(metric))
    }

    /// Keep `gradientᵀ·c = value`, unless the equalities already held imply
    /// it.
    fn hold(&mut self, mut gradient: Vec<Vec<f64>>, mut value: f64) {
        let mut scaled = self.through_inverses(&gradient);
        let whole = dot(&gradient, &scaled);
        for held in &self.equalities {
            let share = dot(&gradient, &held.scaled);
            for (row, held) in gradient.iter_mut().zip(&held.gradient) {
                for (x, h) in row.iter_mut().zip(held) {
                    *x -= share * h;
                }
            }
            value -= share * held.value;
        }
        if !self.equalities.is_empty() {
            scaled = self.through_inverses(&gradient);
        }
        let left = dot(&gradient, &scaled);
        if left.is_nan() || left <= f64::EPSILON.sqrt() * whole {
            return;
        }
        let scale = 1.0 / left.sqrt();
        for x in gradient.iter_mut().chain(&mut scaled).flatten() {
            *x *= scale;
        }
        self.equalities.push(Equality {
            gradient,
            scaled,
            value: value * scale,
        });
    }

    /// Move `coefficients` to the nearest that keep every equality.
    fn meet(&self, coefficients: &mut [Vec<f64>]) {
        for held in &self.equalities {
            let off = dot(&held.gradient, coefficients) - held.value;
            take(coefficients, off, &held.scaled);
        }
    }

    /// `gradient` through the metric: the change that raises it most for its
    /// cost among those allowed.
    fn through(&self, gradient: &[Vec<f64>]) -> Vec<Vec<f64>> {
        let mut scaled = self.through_inverses(gradient);
        if self.equalities.is_empty() {
            return scaled;
        }
        for (row, inverse) in scaled.iter_mut().zip(&self.inverses) {
            if row.is_empty() {
                row.resize(inverse.len(), 0.0);
            }
        }
        for held in &self.equalities {
            take(&mut scaled, dot(gradient, &held.scaled), &held.scaled);
        }
        scaled
    }

    /// Each entry's row of `gradient` through its inverse metric, `P_e·a_e`;
    /// an empty row, which stands for zeros, stays empty.
    fn through_inverses(&self, gradient: &[Vec<f64>]) -> Vec<Vec<f64>> {
        gradient
            .iter()
            .zip(self.inverses.iter().zip(&self.kept))
            .map(|(a, (inverse, kept))| {
                if a.is_empty() {
                    return Vec::new();
                }
                let mut change: Vec<f64> = inverse
                    .iter()
                    .map(|row| row.iter().zip(a).map(|(m, x)| m * x).sum())
                    .collect();
                if let Some(kept) = kept {
                    let moved: f64 = change.iter().zip(&kept.at_dc).map(|(c, phi)| c * phi).sum();
                    for (c, toward) in change.iter_mut().zip(&kept.toward) {
                        *c -= moved * toward;
                    }
                }
                change
            })
            .collect()
    }
}

/// Take `share` of `other` from `rows`.
fn take(rows: &mut [Vec<f64>], share: f64, other: &[Vec<f64>]) {
    for (row, other) in rows.iter_mut().zip(other) {
        for (x, o) in row.iter_mut().zip(other) {
            *x -= share * o;
        }
    }
}

/// The equalities on the residues that passivity asks for where `dc`, the DC
/// value the model holds, passes more than one direction whole: with `uᵢ` and
/// `vᵢ` their singular vectors and `A` the response's slope at DC,
/// `uᵢᵀ·A·vⱼ = uⱼᵀ·A·vᵢ`. A direction that loses less than any cut's margin
/// counts as whole.
fn lossless_at_dc(
    problem: &Problem,
    model: &RationalModel,
    dc: &[f64],
) -> Vec<(Vec<Vec<f64>>, f64)> {
    let ports = model.ports;
    let matrix: Vec<Complex64> = dc.iter().map(|&d| Complex64::new(d, 0.0)).collect();
    // The matrix is real, so each pair of singular vectors is real but for a
    // phase they share.
    let whole: Vec<(Vec<f64>, Vec<f64>)> =
        singular_triplets(&matrix, ports, 1.0 - LEAST_MARGIN * problem.margin)
            .into_iter()
            .map(|triplet| {
                let most = triplet
                    .right
                    .iter()
                    .copied()
                    .max_by(|a, b| a.norm().total_cmp(&b.norm()))
                    .unwrap_or(Complex64::new(1.0, 0.0));
                let phase = most.conj() / most.norm();
                let real = |v: Vec<Complex64>| v.iter().map(|x| (x * phase).re).collect();
                (real(triplet.left), real(triplet.right))
            })
            .collect();
    let mut slope = Vec::new();
    basis::slope_at_dc(&model.poles, &mut slope);
    let mut at_dc = Vec::new();
    basis::evaluate(&model.poles, Complex64::ZERO, &mut at_dc);
    let mut equalities = Vec::new();
    for (i, (ui, vi)) in whole.iter().enumerate() {
        for (uj, vj) in &whole[..i] {
            let mut gradient = Vec::with_capacity(ports * ports);
            // A delay turns its arrival's DC value too. The first arrival's is
            // what the later ones leave of the entry's.
            let mut value = 0.0;
            for k in 0..ports {
                for j in 0..ports {
                    let entry = k * ports + j;
                    let weight = ui[k] * vj[j] - uj[k] * vi[j];
                    let delays = &model.delays_s[entry];
                    let mut row: Vec<f64> = slope.iter().map(|x| weight * x).collect();
                    value += weight * delays[0] * model.omega_scale * dc[entry];
                    for (delay, d) in delays[1..].iter().zip(&model.constants[entry][1..]) {
                        let after = (delay - delays[0]) * model.omega_scale;
                        row.extend(
                            slope
                                .iter()
                                .zip(&at_dc)
                                .map(|(x, phi)| weight * (x - after * phi.re)),
                        );
                        value += weight * after * d;
                    }
                    gradient.push(row);
                }
            }
            equalities.push((gradient, value));
        }
    }
    equalities
}

/// `Σ_e a_e·b_e` over entries of residue rows, an empty row standing for
/// zeros.
fn dot(a: &[Vec<f64>], b: &[Vec<f64>]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| x.iter().zip(y).map(|(p, q)| p * q).sum::<f64>())
        .sum()
}

/// What the search for the least change that keeps a set of constraints
/// finds.
#[derive(Debug, PartialEq)]
enum Least {
    /// The multipliers of the constraints it rests on.
    At(Vec<f64>),
    /// It costs more than any change worth making, if there is one at all.
    CostsMore,
}

/// The `λ ≥ 0` minimising `½λᵀHλ + λᵀt` for a positive semidefinite `H`,
/// by the active-set method of Lawson and Hanson: the multiplier whose
/// gradient falls fastest is freed, the free ones solved for, and any that
/// would turn negative held at zero, until no gradient falls. A multiplier
/// whose constraint lies, to rounding, in the span of those already free
/// takes the place of one of them, and is left at zero when it can take none,
/// its violation then being rounding. The search starts from
/// `start`, the solution of the problem before its last constraints were
/// added, whose multipliers stand as they were.
///
/// Every point the search passes is a lower bound on the least change's cost,
/// `−2·(½λᵀHλ + λᵀt)`, so it ends as soon as one shows the cost to be over
/// `most`; for constraints that contradict each other the bound grows without
/// end. `None` when a value is not a number. Polls `abort` at each multiplier
/// freed.
fn nonnegative_quadratic(
    h: &[Vec<f64>],
    t: &[f64],
    start: &[f64],
    most: f64,
    abort: &dyn AbortSignal,
) -> Result<Option<Least>, FitError> {
    let m = t.len();
    // Each constraint is taken at unit length: a sample's miss counts a
    // hundred times what a gain does, and the two are solved for together.
    let unit: Vec<f64> = (0..m)
        .map(|i| {
            if h[i][i] > 0.0 {
                1.0 / h[i][i].sqrt()
            } else {
                0.0
            }
        })
        .collect();
    let h = |i: usize, j: usize| unit[i] * h[i][j] * unit[j];
    let t: Vec<f64> = t.iter().zip(&unit).map(|(t, unit)| t * unit).collect();
    let mut lambda = vec![0.0; m];
    // Multipliers whose constraint those already free keep but for rounding,
    // or that reaches no residue.
    let mut dependent: Vec<bool> = unit.iter().map(|&unit| unit == 0.0).collect();
    let mut free = FreeSystem::default();
    for (i, &value) in start.iter().enumerate().take(m) {
        poll(abort)?;
        if value > 0.0 && !dependent[i] && free.enter(&h, i).is_ok() {
            lambda[i] = value / unit[i];
        }
    }
    let mut least = f64::INFINITY;
    loop {
        poll(abort)?;
        let gradient: Vec<f64> = (0..m)
            .map(|i| free.index.iter().map(|&j| h(i, j) * lambda[j]).sum::<f64>() + t[i])
            .collect();
        let value: f64 = free
            .index
            .iter()
            .map(|&i| 0.5 * lambda[i] * (gradient[i] + t[i]))
            .sum();
        if value.is_nan() {
            return Ok(None);
        }
        if -2.0 * value > most {
            return Ok(Some(Least::CostsMore));
        }
        // Each freed multiplier lowers the objective; one that does not has
        // met rounding.
        let entering = (value < least)
            .then(|| {
                (0..m)
                    .filter(|&i| !dependent[i] && gradient[i] < 0.0 && !free.index.contains(&i))
                    .min_by(|&a, &b| gradient[a].total_cmp(&gradient[b]))
            })
            .flatten();
        let Some(entering) = entering else {
            return Ok(Some(Least::At(
                lambda.iter().zip(&unit).map(|(l, unit)| l * unit).collect(),
            )));
        };
        least = value;
        while let Err(shares) = free.enter(&h, entering) {
            // Raising its multiplier while the free ones fall by their
            // shares moves no residue and lowers the objective, until the
            // first of them reaches zero and leaves it its place. Solving
            // for both together would only amplify rounding.
            let Some((leaving, step)) = shares
                .iter()
                .enumerate()
                .filter(|&(_, &share)| share > f64::EPSILON.sqrt())
                .map(|(k, share)| (k, lambda[free.index[k]] / share))
                .min_by(|a, b| a.1.total_cmp(&b.1))
            else {
                // None can: the constraint contradicts the free ones. What is
                // left of its direction once theirs is taken out is under the
                // share that refused it, so keeping it costs at least its
                // violation squared over that share.
                if gradient[entering].powi(2) > most * f64::EPSILON.sqrt() {
                    return Ok(Some(Least::CostsMore));
                }
                dependent[entering] = true;
                break;
            };
            for (&i, share) in free.index.iter().zip(&shares) {
                lambda[i] = (lambda[i] - step * share).max(0.0);
            }
            lambda[free.index[leaving]] = 0.0;
            lambda[entering] += step;
            free.leave(leaving);
        }
        if dependent[entering] {
            // Nothing has moved unless others left it their places.
            least = f64::INFINITY;
        }
        // Move toward the solution of the free ones until the first
        // multiplier reaches zero, hold it there, and solve for the rest.
        loop {
            let z = free.solve(&t);
            if z.iter().any(|z| z.is_nan()) {
                return Ok(None);
            }
            let first = (0..z.len())
                .filter(|&k| z[k] <= 0.0)
                .map(|k| {
                    let now = lambda[free.index[k]];
                    // One already at zero whose solution is zero too is
                    // there now.
                    let fall = now - z[k];
                    (k, if fall > 0.0 { now / fall } else { 0.0 })
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((first, share)) = first else {
                for (&i, z) in free.index.iter().zip(z) {
                    lambda[i] = z;
                }
                break;
            };
            for (&i, z) in free.index.iter().zip(z) {
                lambda[i] += share * (z - lambda[i]);
            }
            lambda[free.index[first]] = 0.0;
            for k in (0..free.index.len()).rev() {
                let i = free.index[k];
                if lambda[i] <= 0.0 {
                    lambda[i] = 0.0;
                    free.leave(k);
                }
            }
        }
    }
}

/// The free constraints of a quadratic problem and the Cholesky factor of
/// their system, which grows and shrinks with them.
#[derive(Default)]
struct FreeSystem {
    index: Vec<usize>,
    /// The factor's rows, each up to its diagonal.
    factor: Vec<Vec<f64>>,
}

impl FreeSystem {
    /// Free constraint `i` of the unit-diagonal system `h`. One that lies,
    /// to rounding, in the span of those already free is refused with the
    /// share of each that makes it up.
    fn enter(&mut self, h: &impl Fn(usize, usize) -> f64, i: usize) -> Result<(), Vec<f64>> {
        let mut row = Vec::with_capacity(self.index.len() + 1);
        for (&j, factor) in self.index.iter().zip(&self.factor) {
            let before: f64 = factor
                .iter()
                .zip(&row)
                .map(|(l, y): (&f64, &f64)| l * y)
                .sum();
            row.push((h(i, j) - before) / factor[row.len()]);
        }
        let left = h(i, i) - row.iter().map(|y| y * y).sum::<f64>();
        if left.is_nan() || left <= f64::EPSILON.sqrt() {
            self.back(&mut row);
            return Err(row);
        }
        row.push(left.sqrt());
        self.factor.push(row);
        self.index.push(i);
        Ok(())
    }

    /// Hold the `k`th free constraint again. The factor's rows below it each
    /// reach one column too far; rotations of neighbouring columns bring
    /// them back.
    fn leave(&mut self, k: usize) {
        self.index.remove(k);
        self.factor.remove(k);
        for column in k..self.factor.len() {
            let (x, y) = (self.factor[column][column], self.factor[column][column + 1]);
            let length = x.hypot(y);
            let (cos, sin) = (x / length, y / length);
            for row in &mut self.factor[column..] {
                let (x, y) = (row[column], row[column + 1]);
                row[column] = cos * x + sin * y;
                row[column + 1] = cos * y - sin * x;
            }
            self.factor[column].truncate(column + 1);
        }
    }

    /// The free multipliers that solve `H·z = −t` among themselves.
    fn solve(&self, t: &[f64]) -> Vec<f64> {
        let mut z: Vec<f64> = Vec::with_capacity(self.index.len());
        for (&i, factor) in self.index.iter().zip(&self.factor) {
            let before: f64 = factor
                .iter()
                .zip(&z)
                .map(|(l, y): (&f64, &f64)| l * y)
                .sum();
            z.push((-t[i] - before) / factor[z.len()]);
        }
        self.back(&mut z);
        z
    }

    /// `y` through the inverse of the factor's transpose.
    fn back(&self, y: &mut [f64]) {
        for k in (0..y.len()).rev() {
            y[k] /= self.factor[k][k];
            let value = y[k];
            for (y, l) in y[..k].iter_mut().zip(&self.factor[k]) {
                *y -= l * value;
            }
        }
    }
}

/// Whether the last four rounds have not taken a tenth off the least worst
/// excess of the rounds before them: the residues cannot reach what is
/// left. The excess need not fall every round, as each round's cuts can
/// move the gain to a frequency not yet cut.
fn stalled(history: &[f64]) -> bool {
    let split = history.len().saturating_sub(4);
    split > 0 && {
        let least = |rounds: &[f64]| rounds.iter().copied().fold(f64::INFINITY, f64::min);
        least(&history[split..]) > 0.9 * least(&history[..split])
    }
}

/// A constant term for `model` that cannot gain far above the band, or
/// `None` when its own cannot: the nearest to its own whose singular values
/// are under 1, or with delays, which turn each entry independently, its
/// own brought under 1 together.
pub(super) fn bounded_constant(model: &RationalModel, margin: f64) -> Option<Vec<Vec<f64>>> {
    let delayed = model.has_delay();
    let bound = high_frequency_bound(&model.constants, model.ports, delayed);
    if bound <= 1.0 + ROUNDING {
        return None;
    }
    if delayed {
        return Some(
            model
                .constants
                .iter()
                .map(|constants| {
                    constants
                        .iter()
                        .map(|d| d * (1.0 - margin) / bound)
                        .collect()
                })
                .collect(),
        );
    }
    let matrix: Vec<Complex64> = model
        .constants
        .iter()
        .map(|d| Complex64::new(d[0], 0.0))
        .collect();
    // A real matrix's singular vectors share one phase, so the clipped
    // matrix is real.
    Some(
        clip_singular_values(&matrix, model.ports, 1.0 - margin)
            .into_iter()
            .map(|value| vec![value.re])
            .collect(),
    )
}

/// The largest singular value the constant terms `constants` can reach far
/// above the band: their own, or with delays, which turn each arrival
/// independently, that of what each entry's magnitudes add up to.
fn high_frequency_bound(constants: &[Vec<f64>], ports: usize, delayed: bool) -> f64 {
    let matrix: Vec<Complex64> = constants
        .iter()
        .map(|d| {
            let most = if delayed {
                d.iter().map(|d| d.abs()).sum()
            } else {
                d[0]
            };
            Complex64::new(most, 0.0)
        })
        .collect();
    top_singular(&matrix, ports).value
}

/// Every entry's inverse metric, by rows, and what keeps its DC value.
type Inverses = (Vec<Vec<Vec<f64>>>, Vec<Option<Kept>>);

/// Each entry's inverse metric for a residue change `δ`: the change's energy
/// over the data's samples, each weighted by its tolerance,
/// `G_e = Σ w²·Re(φφᴴ)`. With a DC value the changes are only those that
/// keep it, `φ₀ᵀ·δ = 0`, and the inverse is `G_e`'s on them alone,
/// `P − Pφ₀(φ₀ᵀPφ₀)⁻¹φ₀ᵀP` for `P = G_e⁻¹`: the least change that keeps a
/// set of cuts then keeps the DC value too.
fn inverse_metrics(
    problem: &Problem,
    model: &RationalModel,
    abort: &dyn AbortSignal,
) -> Result<Option<Inverses>, FitError> {
    let order = model.order();
    let basis_rows = problem.basis_rows(&model.poles);
    let mut at_dc = Vec::new();
    basis::evaluate(&model.poles, Complex64::new(0.0, 0.0), &mut at_dc);
    // The basis is real at DC.
    let at_dc: Vec<f64> = at_dc.iter().map(|phi| phi.re).collect();
    // Above the band there is no data to keep, only passivity: a log grid up
    // to a decade past the furthest pole, as many points as the band has
    // samples, where a change counts against the bound itself, a change of
    // 1 as much as one tolerance at a sample. Without it, changes the band
    // barely sees would be free, and the least change could swing without
    // limit outside the band.
    let hold = 1.0;
    let beyond = problem.beyond(&model.poles);
    let mut inverses = Vec::with_capacity(problem.weights.len());
    let mut kept = Vec::with_capacity(problem.weights.len());
    for (entry, weights) in problem.weights.iter().enumerate() {
        let delays = &problem.delays[entry];
        let width = delays.len() * order;
        // The basis at DC over every arrival's coefficients.
        let at_dc: Vec<f64> = at_dc.iter().copied().cycle().take(width).collect();
        let eye: Vec<Vec<f64>> = (0..width)
            .map(|i| (0..width).map(|j| if i == j { 1.0 } else { 0.0 }).collect())
            .collect();
        let mut gram = vec![vec![0.0; width]; width];
        let rows = basis_rows
            .iter()
            .enumerate()
            .map(|(i, row)| (problem.entry_row(entry, i, row), weights[i]))
            .chain(beyond.iter().map(|(omega, row)| {
                if delays.len() == 1 {
                    return (row.as_slice().into(), hold);
                }
                let turned = delays.iter().flat_map(|delay| {
                    let turn = Complex64::from_polar(1.0, -omega * (delay - delays[0]));
                    row.iter().map(move |phi| phi * turn)
                });
                (turned.collect::<Vec<_>>().into(), hold)
            }));
        for (row, w) in rows {
            poll(abort)?;
            let w2 = w * w;
            for (i, gi) in gram.iter_mut().enumerate() {
                for (j, g) in gi.iter_mut().enumerate() {
                    *g += w2 * (row[i] * row[j].conj()).re;
                }
            }
        }
        let trace: f64 = (0..width).map(|i| gram[i][i]).sum();
        for (i, row) in gram.iter_mut().enumerate() {
            row[i] += 1e-9 * trace / width as f64 + f64::MIN_POSITIVE;
        }
        let Some(mut inverse) = solve_square(gram, eye, abort)? else {
            return Ok(None);
        };
        let mut keeps = None;
        if problem.dc.is_some() {
            let toward: Vec<f64> = inverse
                .iter()
                .map(|row| row.iter().zip(&at_dc).map(|(p, phi)| p * phi).sum())
                .collect();
            let along: f64 = toward.iter().zip(&at_dc).map(|(t, phi)| t * phi).sum();
            if along > 0.0 {
                for (row, &ti) in inverse.iter_mut().zip(&toward) {
                    for (value, &tj) in row.iter_mut().zip(&toward) {
                        *value -= ti * tj / along;
                    }
                }
                keeps = (delays.len() > 1).then(|| Kept {
                    toward: toward.iter().map(|t| t / along).collect(),
                    at_dc,
                });
            }
        }
        inverses.push(inverse);
        kept.push(keeps);
    }
    Ok(Some((inverses, kept)))
}

/// The largest change between two models at the data's samples, as a share
/// of each sample's tolerance.
fn change(problem: &Problem, before: &RationalModel, after: &RationalModel) -> f64 {
    let mut worst = 0.0_f64;
    for (i, s) in problem.s.iter().enumerate() {
        let s = s * before.omega_scale;
        let old = before.evaluate(s);
        let new = after.evaluate(s);
        for (entry, (a, b)) in old.iter().zip(&new).enumerate() {
            worst = worst.max((a - b).norm() * problem.weights[entry][i]);
        }
    }
    worst
}

#[cfg(test)]
pub(super) mod tests_support {
    use super::*;

    /// The Hamiltonian's crossing frequencies of `model`.
    pub fn crossings(model: &RationalModel) -> Vec<f64> {
        hamiltonian_crossings(model, &crate::abort_signal::NoAbort)
            .unwrap()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::NoAbort;

    /// A resonance that gains a millionth over a billionth of the band is
    /// found by points and by the Hamiltonian, though the grid shows nothing;
    /// and a model that stands as passive without it has it taken off by the
    /// last search.
    #[test]
    fn a_gain_far_narrower_than_the_grid_is_found_and_taken_off() {
        let (at, loss, peak) = (0.7003, 1e-6, 1.0 + 1e-6);
        let mut model = RationalModel {
            ports: 1,
            omega_scale: 1.0,
            poles: vec![Pole::Pair(Complex64::new(-loss, at))],
            coefficients: vec![vec![peak * loss, 0.0]],
            constants: vec![vec![0.0]],
            delays_s: vec![vec![0.0]],
        };
        let hertz: Vec<f64> = (1..=100).map(|i| f64::from(i) / 628.0).collect();
        let matrices: Vec<_> = hertz.iter().map(|&f| model.at_frequency(f)).collect();
        let samples = Samples {
            ports: 1,
            frequencies_hz: &hertz,
            matrices: &matrices,
            dc: None,
        };
        let options = FitOptions::default();
        let problem = Problem::new(&samples, &options, Extraction::None, None).unwrap();
        let gains = |points: &[f64]| gaining_at(&model, points, &NoAbort).unwrap();
        assert!(!gains(&grid_points(&problem, &model)).contains(&true));
        let by_points = close_points(&model, problem.margin, usize::MAX, &NoAbort).unwrap();
        let Looked { points, gaining } = by_points.expect("no limit on the points");
        let crossings = crossing_points(&problem, &model, &NoAbort).unwrap();
        for (points, gaining) in [(points, gaining), (crossings.clone(), gains(&crossings))] {
            let found = peaks(&model, &points, &gaining, &NoAbort).unwrap();
            let [only] = &found[..] else {
                panic!("{found:?}");
            };
            assert!((only.top.value - peak).abs() < ROUNDING, "{only:?}");
            assert!((only.omega - at).abs() < loss, "{only:?}");
        }

        let before = Standing::Quiet(Passed { last: false });
        let (standing, scaled) = prove(&problem, &mut model, before, &options, &NoAbort).unwrap();
        let passed = Passed { last: true };
        let dc_change = None;
        assert_eq!(standing, Standing::Changed { passed, dc_change });
        assert!(scaled);
        assert!(top_at(&model, at).value < 1.0);
    }

    /// The multipliers of a problem that has a solution.
    fn nonnegative_quadratic(h: &[Vec<f64>], t: &[f64], start: &[f64]) -> Option<Vec<f64>> {
        match super::nonnegative_quadratic(h, t, start, f64::INFINITY, &NoAbort).unwrap()? {
            Least::At(lambda) => Some(lambda),
            Least::CostsMore => None,
        }
    }

    /// How far `lambda` is from the solution, by the conditions it meets:
    /// no multiplier or gradient under zero, and none of both over it.
    fn miss(h: &[Vec<f64>], t: &[f64], lambda: &[f64]) -> f64 {
        (0..t.len())
            .map(|i| {
                let gradient = h[i].iter().zip(lambda).map(|(h, l)| h * l).sum::<f64>() + t[i];
                (-lambda[i])
                    .max(-gradient)
                    .max((gradient * lambda[i]).abs())
            })
            .fold(0.0, f64::max)
    }

    /// A multiplier whose solution is exactly zero is let go, whichever
    /// place it has among the free.
    #[test]
    fn a_multiplier_that_solves_to_zero_is_the_one_let_go() {
        let h = [vec![2.0, 1.0], vec![1.0, 1.0]];
        let t = [-2.0, -1.0];
        for start in [[0.0, 1.0], [1.0, 0.0], [0.0, 0.0]] {
            let lambda = nonnegative_quadratic(&h, &t, &start).unwrap();
            assert!((lambda[0] - 1.0).abs() < 1e-12, "{lambda:?}");
            assert!(miss(&h, &t, &lambda) < 1e-12, "{lambda:?}");
        }
    }

    /// Constraints that leave no room between them: `x ≤ −1` and, a hair off
    /// its opposite, `−x − εy ≤ −1` meet only at `y = 2/ε`, further than any
    /// change worth making.
    #[test]
    fn constraints_that_leave_no_room_are_given_up_on() {
        let tilt = 1e-6;
        let h = [vec![1.0, -1.0], vec![-1.0, 1.0 + tilt * tilt]];
        let solve =
            |most| super::nonnegative_quadratic(&h, &[-1.0, -1.0], &[], most, &NoAbort).unwrap();
        assert_eq!(solve(1e6), Some(Least::CostsMore));
        // One of them alone costs 1.
        let alone = super::nonnegative_quadratic(&h[..1], &[-1.0], &[], 1.5, &NoAbort).unwrap();
        assert_eq!(alone, Some(Least::At(vec![1.0])));
    }

    /// Of two constraints in one direction the tighter holds, though the
    /// looser was met first.
    #[test]
    fn a_tighter_constraint_takes_the_place_of_a_looser_one() {
        let h = [vec![1.0, 1.0], vec![1.0, 1.0]];
        let lambda = nonnegative_quadratic(&h, &[-1.0, -2.0], &[1.0, 0.0]);
        assert_eq!(lambda, Some(vec![0.0, 2.0]));
    }

    /// Many more constraints than unknowns, of very different lengths, so
    /// that most of them depend on others and the free ones come and go.
    #[test]
    fn more_constraints_than_unknowns_are_solved_from_any_start() {
        let (unknowns, count) = (9, 60);
        let mut seed = 7_u64;
        let mut draw = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as f64 / (1_u64 << 31) as f64 * 2.0 - 1.0
        };
        // Each keeps the origin's surroundings on its allowed side but for a
        // shift, so together they leave room.
        let shift: Vec<f64> = (0..unknowns).map(|_| 3.0 * draw()).collect();
        let rows: Vec<Vec<f64>> = (0..count)
            .map(|i| {
                let length = [1.0, 100.0, 0.01][i % 3];
                (0..unknowns).map(|_| length * draw()).collect()
            })
            .collect();
        let along = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
        let h: Vec<Vec<f64>> = rows
            .iter()
            .map(|a| rows.iter().map(|b| along(a, b)).collect())
            .collect();
        // aᵀ·(−shift) ≤ bound with room of a tenth of the row's length.
        let t: Vec<f64> = rows
            .iter()
            .map(|a| -along(a, &shift) + 0.1 * along(a, a).sqrt())
            .collect();
        let unit: Vec<Vec<f64>> = (0..count)
            .map(|i| {
                (0..count)
                    .map(|j| h[i][j] / (h[i][i] * h[j][j]).sqrt())
                    .collect()
            })
            .collect();
        let unit_t: Vec<f64> = (0..count).map(|i| t[i] / h[i][i].sqrt()).collect();
        let cold = nonnegative_quadratic(&h, &t, &[]).unwrap();
        let first = nonnegative_quadratic(
            &h[..20]
                .iter()
                .map(|row| row[..20].to_vec())
                .collect::<Vec<_>>(),
            &t[..20],
            &[],
        )
        .unwrap();
        let warm = nonnegative_quadratic(&h, &t, &first).unwrap();
        for lambda in [&cold, &warm] {
            let scaled: Vec<f64> = lambda
                .iter()
                .zip(0..)
                .map(|(l, i): (&f64, usize)| l * h[i][i].sqrt())
                .collect();
            assert!(
                miss(&unit, &unit_t, &scaled) < 1e-9,
                "{}",
                miss(&unit, &unit_t, &scaled)
            );
        }
    }
}
