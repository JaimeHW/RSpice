//! Which varied quantities move a specification, and by how much.
//!
//! A specification's spread over a run's trials is laid against what each
//! trial drew. With enough trials, one joint linear fit of the specification
//! on every varied quantity at once (a standardised regression) says how much
//! of the specification's variance the draws explain, its R², and each
//! quantity's part of it: Pratt's measure, the quantity's standardised
//! coefficient times its correlation, which over independent draws is the
//! coefficient's square and over all quantities sums to the R². A quantity
//! whose measure is negative (it only sharpens the others' fit) holds none.
//! With fewer trials, each quantity is read alone: its share is its squared
//! correlation. Either way a share is a fraction of the specification's whole
//! variance, and each quantity also has its correlation and its slope, in
//! the specification's unit per unit of the draw.
//!
//! The joint fit needs more trials than it has coefficients: its residual
//! has `n − p − 1` degrees of freedom for `n` trials and `p` quantities, and
//! its coefficients' variance grows as `(n − 1)/(n − p − 1)` against reading
//! each quantity alone. It is used once that growth is at most two (the
//! residual has at least as many degrees of freedom as the fit has
//! quantities) and the residual has at least 30, past which Student's t is
//! within 4 % of the normal; with fewer, the noise of the coefficients would
//! outweigh what the joint fit adds.
//!
//! Most of a joint fit's work is the correlation matrix of its quantities, a
//! sum over every trial of every pair: at 10,000 trials of 2,000 quantities,
//! about 2·10¹⁰ multiplications over a standardised table of 160 MB. It is
//! summed a block of trials at a time, the block's values staying in a core's
//! cache while every pair is taken over it, on as many threads as the machine
//! has where it has threads. [`contributions_observed`] states how far it has
//! got and can be stopped, for a caller that runs it in the background.

use std::collections::HashMap;

use super::{DrawnQuantity, MonteCarloDraws, QuantityOwner};

/// The fewest residual degrees of freedom a joint fit is made with.
const MIN_RESIDUAL_DEGREES: usize = 30;

/// The least part of a quantity's variance the others may leave unexplained
/// before the joint fit cannot tell it from them.
const COLLINEAR_PIVOT: f64 = 1e-10;

/// The trials summed into the correlation matrix at a time: 64 values of
/// each of 2,000 quantities are 1 MB, which stays in a core's own cache while
/// every pair of quantities is multiplied over it.
const GRAM_BLOCK: usize = 64;

/// The share of a joint fit's work its correlation matrix takes; the rest is
/// the matrix's factorisation.
const GRAM_SHARE: f64 = 0.85;

/// The work was stopped by its observer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stopped;

/// An observer that never stops the work.
fn unobserved(_: f64) -> bool {
    true
}

/// How the shares were found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FitMethod {
    /// One linear fit on every quantity at once.
    Joint {
        /// The fraction of the specification's variance the fit explains.
        r_squared: f64,
        /// The same, corrected for the fit's own degrees of freedom: what
        /// it would explain of the variance of trials it was not fitted to.
        adjusted_r_squared: f64,
    },
    /// Each quantity on its own: the run has too few trials for a joint
    /// fit, or (`collinear`) some of its quantities move together so
    /// exactly that no fit can tell them apart.
    OneAtATime { collinear: bool },
}

/// What one quantity does to one specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuantityContribution {
    /// Its share of the specification's variance, from 0 to 1.
    pub share: f64,
    /// Pearson's correlation of the specification with the draw.
    pub correlation: f64,
    /// The specification's change per unit of the draw.
    pub slope: f64,
}

/// What every varied quantity does to one specification.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecificationContributions {
    pub method: FitMethod,
    /// The trials the shares were found over.
    pub trials: usize,
    /// The quantities that varied over those trials.
    pub varied: usize,
    /// One entry per quantity of the table, in its order; `None` where the
    /// quantity cannot move the specification: it did not vary over the
    /// trials, or the specification did not.
    pub quantities: Vec<Option<QuantityContribution>>,
}

impl SpecificationContributions {
    /// The share of variance the quantities in `members` hold together.
    #[must_use]
    pub fn share_of(&self, members: &[usize]) -> f64 {
        members
            .iter()
            .filter_map(|&index| self.quantities.get(index).copied().flatten())
            .map(|contribution| contribution.share)
            .sum()
    }

    /// The share of variance every quantity holds together.
    #[must_use]
    pub fn explained(&self) -> f64 {
        self.quantities
            .iter()
            .flatten()
            .map(|contribution| contribution.share)
            .sum()
    }
}

/// The fewest trials over which `quantities` varied quantities are fitted
/// jointly.
#[must_use]
pub const fn joint_fit_trials(quantities: usize) -> usize {
    let margin = if quantities > MIN_RESIDUAL_DEGREES {
        quantities
    } else {
        MIN_RESIDUAL_DEGREES
    };
    quantities + 1 + margin
}

/// A table of draws, one column per quantity, one row per trial, gathered
/// for the analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawTable {
    pub quantities: Vec<DrawnQuantity>,
    /// Column after column; NaN where a trial did not draw a quantity.
    pub columns: Vec<Vec<f32>>,
}

impl DrawTable {
    /// Gather one row per trial from the records that hold them, each named
    /// by its record and its row there. Records that share one quantity
    /// table are read column for column; others are matched quantity by
    /// quantity, and a quantity a trial's record lacks is a draw it did not
    /// make.
    #[must_use]
    pub fn gather(rows: &[(&MonteCarloDraws, usize)]) -> Self {
        let mut table = Self {
            quantities: Vec::new(),
            columns: Vec::new(),
        };
        let mut known = HashMap::new();
        let mut last: Option<(&MonteCarloDraws, Vec<usize>)> = None;
        for (position, &(record, row)) in rows.iter().enumerate() {
            let map = match last {
                Some((previous, map)) if previous.shares_quantities(record) => map,
                _ => record
                    .quantities()
                    .iter()
                    .map(|quantity| {
                        *known.entry(quantity.key()).or_insert_with(|| {
                            table.quantities.push(quantity.clone());
                            table.columns.push(vec![f32::NAN; rows.len()]);
                            table.columns.len() - 1
                        })
                    })
                    .collect(),
            };
            for (column, &target) in map.iter().enumerate() {
                table.columns[target][position] = record.column(column)[row];
            }
            last = Some((record, map));
        }
        table
    }
}

/// The contributions of `columns` (one per quantity, one value per trial;
/// NaN where the trial did not draw it) to a specification measured as
/// `values` (one per trial; `None` where the trial measured nothing). Trials
/// with no value are left out, and so, from the joint fit, are trials that
/// did not draw every varied quantity.
#[must_use]
pub fn specification_contributions(
    columns: &[Vec<f32>],
    values: &[Option<f64>],
) -> SpecificationContributions {
    match contributions_with(columns, values, &mut None, &mut unobserved) {
        Ok(found) => found,
        Err(Stopped) => unreachable!("an observer that never stops stopped the fit"),
    }
}

/// The contributions of `columns` to each specification, one result per
/// specification. Specifications measured over the same trials share one
/// joint fit's factorisation.
#[must_use]
pub fn contributions(
    columns: &[Vec<f32>],
    specifications: &[Vec<Option<f64>>],
) -> Vec<SpecificationContributions> {
    match contributions_observed(columns, specifications, &mut unobserved) {
        Some(found) => found,
        None => unreachable!("an observer that never stops stopped the fit"),
    }
}

/// [`contributions`], telling `observe` how far it has got, as a fraction
/// from 0 to 1, as it goes; `observe` returns `false` to stop it, and then it
/// returns `None`.
pub fn contributions_observed(
    columns: &[Vec<f32>],
    specifications: &[Vec<Option<f64>>],
    observe: &mut dyn FnMut(f64) -> bool,
) -> Option<Vec<SpecificationContributions>> {
    let mut design = None;
    let count = specifications.len().max(1) as f64;
    let mut found = Vec::with_capacity(specifications.len());
    for (index, values) in specifications.iter().enumerate() {
        let mut part = |done: f64| observe((index as f64 + done) / count);
        found.push(contributions_with(columns, values, &mut design, &mut part).ok()?);
        if !observe((index + 1) as f64 / count) {
            return None;
        }
    }
    Some(found)
}

/// What a set of trials drew, and what each quantity of it does to each of
/// the specifications measured over those trials.
#[derive(Debug, Clone, PartialEq)]
pub struct TrialContributions {
    /// Every quantity some trial drew, in the order the table holds them.
    pub quantities: Vec<DrawnQuantity>,
    /// One per specification, in the order they were asked for.
    pub specifications: Vec<SpecificationContributions>,
}

/// What the trials named by `rows` (a record and the trial's row in it,
/// each) drew, against each specification of `specifications` (one value
/// per trial, in the order of `rows`). `observe` hears how far the work has
/// got, as a fraction from 0 to 1, and returns `false` to stop it; `None`
/// when it was stopped.
pub fn trial_contributions(
    rows: &[(&MonteCarloDraws, usize)],
    specifications: &[Vec<Option<f64>>],
    observe: &mut dyn FnMut(f64) -> bool,
) -> Option<TrialContributions> {
    let table = DrawTable::gather(rows);
    let specifications = contributions_observed(&table.columns, specifications, observe)?;
    Some(TrialContributions {
        quantities: table.quantities,
        specifications,
    })
}

/// One row of the table per owner: an instance's or a model card's
/// quantities together, with the share they hold; the circuit's own
/// quantities each on their own.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnerShare {
    pub owner: QuantityOwner,
    /// The owner's quantities, by their place in the table.
    pub quantities: Vec<usize>,
    pub share: f64,
}

/// Group `contributions` of `quantities` by owner, the owners in the order
/// their first quantity stands.
#[must_use]
pub fn owner_shares(
    quantities: &[DrawnQuantity],
    contributions: &SpecificationContributions,
) -> Vec<OwnerShare> {
    let mut owners: Vec<OwnerShare> = Vec::new();
    let mut groups = HashMap::new();
    for (index, quantity) in quantities.iter().enumerate() {
        let key = match &quantity.owner {
            QuantityOwner::Global => None,
            QuantityOwner::Instance(name) => Some((true, name.to_ascii_uppercase())),
            QuantityOwner::Model(name) => Some((false, name.to_ascii_uppercase())),
        };
        if let Some(&group) = key.as_ref().and_then(|key| groups.get(key)) {
            let group: &mut OwnerShare = &mut owners[group];
            group.quantities.push(index);
            continue;
        }
        if let Some(key) = key {
            groups.insert(key, owners.len());
        }
        owners.push(OwnerShare {
            owner: quantity.owner.clone(),
            quantities: vec![index],
            share: 0.0,
        });
    }
    for group in &mut owners {
        group.share = contributions.share_of(&group.quantities);
    }
    owners
}

fn contributions_with(
    columns: &[Vec<f32>],
    values: &[Option<f64>],
    design: &mut Option<Design>,
    observe: &mut dyn FnMut(f64) -> bool,
) -> Result<SpecificationContributions, Stopped> {
    let measured: Vec<usize> = (0..values.len())
        .filter(|&trial| values[trial].is_some_and(f64::is_finite))
        .collect();
    let varied: Vec<usize> = (0..columns.len())
        .filter(|&column| varies(&columns[column], &measured))
        .collect();
    let complete: Vec<usize> = measured
        .iter()
        .copied()
        .filter(|&trial| {
            varied
                .iter()
                .all(|&column| !columns[column][trial].is_nan())
        })
        .collect();
    let jointly_varied: Vec<usize> = varied
        .iter()
        .copied()
        .filter(|&column| varies(&columns[column], &complete))
        .collect();
    let mut result = SpecificationContributions {
        method: FitMethod::OneAtATime { collinear: false },
        trials: measured.len(),
        varied: varied.len(),
        quantities: vec![None; columns.len()],
    };
    if !jointly_varied.is_empty() && complete.len() >= joint_fit_trials(jointly_varied.len()) {
        if !design
            .as_ref()
            .is_some_and(|design| design.varied == jointly_varied && design.trials == complete)
        {
            *design = Some(Design::new(columns, jointly_varied, complete, observe)?);
        }
        if let Some(design) = design.as_ref() {
            match design.fit(values) {
                Some(fit) => {
                    result.trials = design.trials.len();
                    result.varied = design.varied.len();
                    result.method = FitMethod::Joint {
                        r_squared: fit.r_squared,
                        adjusted_r_squared: fit.adjusted_r_squared,
                    };
                    for (&column, contribution) in design.varied.iter().zip(fit.contributions) {
                        result.quantities[column] = contribution;
                    }
                    return Ok(result);
                }
                None => result.method = FitMethod::OneAtATime { collinear: true },
            }
        }
    }
    for &column in &varied {
        result.quantities[column] = alone(&columns[column], values, &measured);
    }
    Ok(result)
}

fn varies(column: &[f32], trials: &[usize]) -> bool {
    let mut seen = None;
    trials
        .iter()
        .map(|&trial| column[trial])
        .filter(|value| !value.is_nan())
        .any(|value| *seen.get_or_insert(value) != value)
}

/// Mean, centred sum of squares and count of `samples`.
fn moments(samples: impl Iterator<Item = f64> + Clone) -> (f64, f64, usize) {
    let (sum, count) = samples.clone().fold((0.0, 0usize), |(sum, count), value| {
        (sum + value, count + 1)
    });
    let mean = sum / count as f64;
    let squares = samples.map(|value| (value - mean).powi(2)).sum();
    (mean, squares, count)
}

/// The dot product of `left` and `right`, summed in four running sums a
/// core can keep going at once.
fn dot(left: &[f64], right: &[f64]) -> f64 {
    let mut sums = [0.0; 4];
    let (mut left_fours, mut right_fours) = (left.chunks_exact(4), right.chunks_exact(4));
    for (left, right) in left_fours.by_ref().zip(right_fours.by_ref()) {
        for ((sum, left), right) in sums.iter_mut().zip(left).zip(right) {
            *sum += left * right;
        }
    }
    let rest: f64 = left_fours
        .remainder()
        .iter()
        .zip(right_fours.remainder())
        .map(|(left, right)| left * right)
        .sum();
    (sums[0] + sums[1]) + (sums[2] + sums[3]) + rest
}

/// How many threads a correlation matrix is summed on: the machine's, where
/// it has threads, for a matrix big enough to be worth them.
fn workers(trials: usize, quantities: usize) -> usize {
    const WORTH_A_THREAD: usize = 1 << 24;
    if cfg!(target_arch = "wasm32") || trials * quantities * quantities < WORTH_A_THREAD {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// The rows of a `size`-row lower triangle cut into `parts` runs of about
/// equal area, as `(first, past)` row ranges.
fn bands(size: usize, parts: usize) -> Vec<(usize, usize)> {
    let parts = parts.clamp(1, size.max(1));
    let edge = |part: usize| {
        let edge = (size as f64 * (part as f64 / parts as f64).sqrt()).round() as usize;
        edge.min(size)
    };
    (0..parts)
        .map(|part| (edge(part), edge(part + 1)))
        .filter(|(first, past)| past > first)
        .collect()
}

/// Add block `block` of the trials into rows `first..` of the lower
/// triangle `band` holds, of the Gram matrix of the `quantities` columns of
/// `trials` values each that `table` holds.
fn add_block(
    band: &mut [f64],
    first: usize,
    (table, trials, quantities): (&[f64], usize, usize),
    block: usize,
) {
    let start = block * GRAM_BLOCK;
    let end = (start + GRAM_BLOCK).min(trials);
    let column = |index: usize| &table[index * trials + start..index * trials + end];
    for (offset, row) in band.chunks_exact_mut(quantities).enumerate() {
        let i = first + offset;
        let left = column(i);
        for (j, cell) in row[..=i].iter_mut().enumerate() {
            *cell += dot(left, column(j));
        }
    }
}

/// The lower triangle of the Gram matrix of the `quantities` columns of
/// `trials` values each that `table` holds, row by row in a square matrix.
/// `observe` hears the fraction of it summed.
fn gram(
    table: &[f64],
    (trials, quantities): (usize, usize),
    observe: &mut dyn FnMut(f64) -> bool,
) -> Result<Vec<f64>, Stopped> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mut matrix = vec![0.0; quantities * quantities];
    let blocks = trials.div_ceil(GRAM_BLOCK);
    let bands = bands(quantities, workers(trials, quantities));
    if bands.len() <= 1 {
        for block in 0..blocks {
            add_block(&mut matrix, 0, (table, trials, quantities), block);
            if !observe((block + 1) as f64 / blocks as f64) {
                return Err(Stopped);
            }
        }
        return Ok(matrix);
    }
    let stop = AtomicBool::new(false);
    let done = AtomicUsize::new(0);
    let total = blocks * bands.len();
    std::thread::scope(|scope| {
        let mut rest = matrix.as_mut_slice();
        let mut workers = Vec::with_capacity(bands.len());
        for &(first, past) in &bands {
            let (band, tail) = std::mem::take(&mut rest).split_at_mut((past - first) * quantities);
            rest = tail;
            let (stop, done) = (&stop, &done);
            workers.push(scope.spawn(move || {
                for block in 0..blocks {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    add_block(band, first, (table, trials, quantities), block);
                    done.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        // The calling thread tells the observer how far the workers have
        // got until they end, and stops them when it says so.
        while !workers
            .iter()
            .all(std::thread::ScopedJoinHandle::is_finished)
        {
            if !observe(done.load(Ordering::Relaxed) as f64 / total as f64) {
                stop.store(true, Ordering::Relaxed);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    if stop.load(Ordering::Relaxed) {
        return Err(Stopped);
    }
    Ok(matrix)
}

/// The quantity read alone over the trials that measured and drew it.
fn alone(
    column: &[f32],
    values: &[Option<f64>],
    measured: &[usize],
) -> Option<QuantityContribution> {
    let pairs: Vec<(f64, f64)> = measured
        .iter()
        .filter(|&&trial| !column[trial].is_nan())
        .map(|&trial| (f64::from(column[trial]), values[trial].unwrap_or_default()))
        .collect();
    let (x_mean, x_squares, count) = moments(pairs.iter().map(|pair| pair.0));
    let (y_mean, y_squares, _) = moments(pairs.iter().map(|pair| pair.1));
    if count < 2 || x_squares <= 0.0 || y_squares <= 0.0 {
        return None;
    }
    let products: f64 = pairs.iter().map(|(x, y)| (x - x_mean) * (y - y_mean)).sum();
    let correlation = (products / (x_squares * y_squares).sqrt()).clamp(-1.0, 1.0);
    Some(QuantityContribution {
        share: correlation * correlation,
        correlation,
        slope: products / x_squares,
    })
}

/// The quantities of a joint fit over its trials, standardised, with their
/// correlation matrix factored: everything of the fit but the
/// specification.
struct Design {
    varied: Vec<usize>,
    trials: Vec<usize>,
    /// Each quantity centred and scaled to unit length, quantity after
    /// quantity, one value per trial.
    standardised: Vec<f64>,
    /// Each quantity's centred length.
    scales: Vec<f64>,
    /// `None` where two quantities move together exactly.
    factor: Option<Vec<f64>>,
}

impl Design {
    fn new(
        columns: &[Vec<f32>],
        varied: Vec<usize>,
        trials: Vec<usize>,
        observe: &mut dyn FnMut(f64) -> bool,
    ) -> Result<Self, Stopped> {
        let (n, p) = (trials.len(), varied.len());
        let mut scales = Vec::with_capacity(p);
        let mut standardised = vec![0.0; n * p];
        for (line, &column) in standardised.chunks_exact_mut(n.max(1)).zip(&varied) {
            let samples = trials
                .iter()
                .map(|&trial| f64::from(columns[column][trial]));
            let (mean, squares, _) = moments(samples.clone());
            let scale = squares.sqrt();
            scales.push(scale);
            for (cell, value) in line.iter_mut().zip(samples) {
                *cell = (value - mean) / scale;
            }
        }
        let matrix = gram(&standardised, (n, p), &mut |done| {
            observe(done * GRAM_SHARE)
        })?;
        let factor = cholesky(matrix, p, &mut |done| {
            observe(GRAM_SHARE + done * (1.0 - GRAM_SHARE))
        })?;
        Ok(Self {
            varied,
            trials,
            standardised,
            scales,
            factor,
        })
    }

    /// The fit of the specification `values` over the design's trials.
    fn fit(&self, values: &[Option<f64>]) -> Option<JointFit> {
        let factor = self.factor.as_ref()?;
        let n = self.trials.len();
        let p = self.varied.len();
        let y = self
            .trials
            .iter()
            .map(|&trial| values[trial].unwrap_or_default());
        let (y_mean, y_squares, _) = moments(y.clone());
        if y_squares <= 0.0 {
            return Some(JointFit {
                r_squared: 0.0,
                adjusted_r_squared: 0.0,
                contributions: vec![None; p],
            });
        }
        let y_scale = y_squares.sqrt();
        let y = y
            .map(|value| (value - y_mean) / y_scale)
            .collect::<Vec<_>>();
        let correlations = self
            .standardised
            .chunks_exact(n.max(1))
            .take(p)
            .map(|line| dot(line, &y))
            .collect::<Vec<_>>();
        let coefficients = solve(factor, p, &correlations);
        let r_squared = dot(&coefficients, &correlations).clamp(0.0, 1.0);
        let adjusted_r_squared =
            1.0 - (1.0 - r_squared) * (n as f64 - 1.0) / (n as f64 - p as f64 - 1.0);
        let contributions = coefficients
            .iter()
            .zip(&correlations)
            .zip(&self.scales)
            .map(|((&beta, &correlation), &scale)| {
                Some(QuantityContribution {
                    share: (beta * correlation).max(0.0),
                    correlation: correlation.clamp(-1.0, 1.0),
                    slope: beta * y_scale / scale,
                })
            })
            .collect();
        Some(JointFit {
            r_squared,
            adjusted_r_squared,
            contributions,
        })
    }
}

struct JointFit {
    r_squared: f64,
    adjusted_r_squared: f64,
    contributions: Vec<Option<QuantityContribution>>,
}

/// The Cholesky factor `L` of the symmetric matrix whose lower triangle
/// `matrix` holds, row by row, in its place; `None` where the matrix is
/// not positive definite to working precision. `observe` hears the
/// fraction of its work done.
fn cholesky(
    mut matrix: Vec<f64>,
    size: usize,
    observe: &mut dyn FnMut(f64) -> bool,
) -> Result<Option<Vec<f64>>, Stopped> {
    // Row `i` takes work as `i²`: the fraction done after it is the cube's.
    let total = (size as f64).powi(3).max(1.0);
    for i in 0..size {
        let (done, rest) = matrix.split_at_mut(i * size);
        let row = &mut rest[..size];
        for (j, previous) in done.chunks_exact(size).enumerate() {
            let sum = dot(&row[..j], &previous[..j]);
            row[j] = (row[j] - sum) / previous[j];
        }
        let pivot = row[i] - dot(&row[..i], &row[..i]);
        if pivot.is_nan() || pivot <= COLLINEAR_PIVOT {
            return Ok(None);
        }
        row[i] = pivot.sqrt();
        if i % 16 == 15 && !observe(((i + 1) as f64).powi(3) / total) {
            return Err(Stopped);
        }
    }
    Ok(Some(matrix))
}

/// Solve `L Lᵀ x = right` for the factor `lower` of size `size`.
fn solve(lower: &[f64], size: usize, right: &[f64]) -> Vec<f64> {
    let mut solution: Vec<f64> = Vec::with_capacity(size);
    for (i, row) in lower.chunks_exact(size).enumerate() {
        let value = (right[i] - dot(&row[..i], &solution)) / row[i];
        solution.push(value);
    }
    for (i, row) in lower.chunks_exact(size).enumerate().rev() {
        let value = solution[i] / row[i];
        solution[i] = value;
        for (target, &factor) in solution[..i].iter_mut().zip(&row[..i]) {
            *target -= factor * value;
        }
    }
    solution
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monte_carlo_draws::tests::quantity;

    /// Three orthogonal ±1 patterns over `trials` trials (a multiple of
    /// eight): flipping every trial, every second and every fourth.
    fn patterns(trials: usize) -> [Vec<f32>; 3] {
        [1, 2, 4].map(|period| {
            (0..trials)
                .map(|trial| if (trial / period) % 2 == 0 { 1.0 } else { -1.0 })
                .collect()
        })
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-9
    }

    /// gain = 10 + 2·x + 0.5·y, exactly.
    fn gain(x: &[f32], y: &[f32]) -> Vec<Option<f64>> {
        x.iter()
            .zip(y)
            .map(|(x, y)| Some(10.0 + 2.0 * f64::from(*x) + 0.5 * f64::from(*y)))
            .collect()
    }

    #[test]
    fn a_joint_fit_finds_each_quantitys_slope_and_share_of_the_variance() {
        // x and y are uncorrelated, each of unit variance: the gain's
        // variance is 4.25, of which x holds 4 and y 0.25.
        let [x, y, _] = patterns(40);
        let values = gain(&x, &y);
        let found = specification_contributions(&[x, y], &values);
        let FitMethod::Joint { r_squared, .. } = found.method else {
            panic!("40 trials of 2 quantities fit jointly: {:?}", found.method);
        };
        assert!(close(r_squared, 1.0));
        let x = found.quantities[0].expect("x moves the gain");
        let y = found.quantities[1].expect("y moves the gain");
        assert!(close(x.slope, 2.0) && close(y.slope, 0.5));
        assert!(close(x.share, 4.0 / 4.25) && close(y.share, 0.25 / 4.25));
        assert!(close(x.correlation, 2.0 / 4.25_f64.sqrt()));
        assert!(close(found.explained(), 1.0));
        assert_eq!((found.trials, found.varied), (40, 2));
    }

    #[test]
    fn too_few_trials_read_each_quantity_alone() {
        assert_eq!(joint_fit_trials(2), 33);
        assert_eq!(joint_fit_trials(366), 733);
        let [x, y, _] = patterns(40);
        let columns = [x.clone(), y.clone()];
        // 37 measured trials fit two quantities jointly; 32 do not.
        let mut values = gain(&x, &y);
        values[..3].fill(None);
        assert!(matches!(
            specification_contributions(&columns, &values).method,
            FitMethod::Joint { .. }
        ));
        let mut values = gain(&x, &y);
        values[32..].fill(None);
        let found = specification_contributions(&columns, &values);
        assert_eq!(found.method, FitMethod::OneAtATime { collinear: false });
        assert_eq!(found.trials, 32);
        // Alone, x's slope is still 2, since y is uncorrelated with it, and
        // its share is its squared correlation.
        let alone = found.quantities[0].unwrap();
        assert!(close(alone.slope, 2.0) && close(alone.share, 4.0 / 4.25));
    }

    #[test]
    fn trials_with_no_value_and_quantities_that_never_varied_are_left_out() {
        let [x, _, _] = patterns(16);
        let constant = vec![0.5; 16];
        let mut values: Vec<Option<f64>> = x.iter().map(|x| Some(3.0 * f64::from(*x))).collect();
        // A trial that measured nothing, and one that measured a wild value
        // but drew no x: neither can say what x does.
        values[0] = None;
        let mut drawn = x.clone();
        drawn[1] = f32::NAN;
        values[1] = Some(1.0e6);
        let found = specification_contributions(&[drawn, constant], &values);
        assert_eq!(found.trials, 15);
        assert_eq!(found.varied, 1);
        let x = found.quantities[0].unwrap();
        assert!(close(x.slope, 3.0) && close(x.correlation, 1.0));
        assert_eq!(found.quantities[1], None, "a constant cannot move it");
    }

    #[test]
    fn quantities_that_move_together_exactly_are_read_alone() {
        let [x, _, _] = patterns(40);
        let values: Vec<Option<f64>> = x.iter().map(|x| Some(f64::from(*x))).collect();
        let found = specification_contributions(&[x.clone(), x], &values);
        assert_eq!(found.method, FitMethod::OneAtATime { collinear: true });
        assert!(close(found.quantities[1].unwrap().share, 1.0));
    }

    #[test]
    fn specifications_over_the_same_trials_share_one_fit() {
        let [x, y, z] = patterns(40);
        let columns = [x.clone(), y.clone(), z.clone()];
        let other: Vec<Option<f64>> = z.iter().map(|z| Some(-f64::from(*z))).collect();
        let found = contributions(&columns, &[gain(&x, &y), other]);
        assert!(close(found[0].quantities[0].unwrap().slope, 2.0));
        assert!(close(found[1].quantities[2].unwrap().slope, -1.0));
        assert!(close(found[1].quantities[2].unwrap().share, 1.0));
        assert!(found[1].quantities[0].unwrap().share.abs() < 1e-12);
    }

    #[test]
    fn an_instance_holds_the_sum_of_its_quantities_shares() {
        let [x, y, z] = patterns(40);
        let values = gain(&x, &y);
        let quantities = [
            quantity("vth0", QuantityOwner::Instance("X1.M1".into())),
            quantity("vth0", QuantityOwner::Global),
            quantity("u0", QuantityOwner::Instance("x1.m1".into())),
            quantity("rsh", QuantityOwner::Model("X1.M1".into())),
        ];
        let found = specification_contributions(&[x, z, y, vec![0.0; 40]], &values);
        let owners = owner_shares(&quantities, &found);
        assert_eq!(
            owners.len(),
            3,
            "an instance and a model of one name differ"
        );
        assert_eq!(owners[0].quantities, [0, 2]);
        assert!(close(owners[0].share, 1.0));
        assert_eq!(owners[1].owner, QuantityOwner::Global);
        assert!(owners[1].share.abs() < 1e-12);
        assert_eq!(
            owners[2].share, 0.0,
            "a card that never varied holds nothing"
        );
    }

    #[test]
    fn trials_from_records_that_share_a_table_gather_into_columns() {
        let table = vec![
            quantity("vth0", QuantityOwner::Instance("M1".into())),
            quantity("vth0", QuantityOwner::Instance("M2".into())),
        ];
        let first =
            MonteCarloDraws::new(table.clone(), vec![0], [vec![1.0], vec![2.0]], 0).unwrap();
        let mut second = MonteCarloDraws::new(table, vec![1], [vec![3.0], vec![4.0]], 0).unwrap();
        second.share_quantities_with(&first);
        let other = MonteCarloDraws::new(
            vec![quantity("VTH0", QuantityOwner::Instance("m2".into()))],
            vec![2],
            [vec![5.0]],
            0,
        )
        .unwrap();
        let table = DrawTable::gather(&[(&first, 0), (&second, 0), (&other, 0)]);
        assert_eq!(table.quantities.len(), 2);
        assert_eq!(table.columns[1], [2.0, 4.0, 5.0]);
        assert_eq!(table.columns[0][..2], [1.0, 3.0]);
        assert!(table.columns[0][2].is_nan());
    }
}
