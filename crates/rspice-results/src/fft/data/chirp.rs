//! The discrete Fourier transform of a record of any length, taken through
//! transforms whose length is a power of two (Bluestein's method).
//!
//! `nk = (n² + k² − (k − n)²)/2` makes bin `k` of a record of `L` samples the
//! convolution of the samples, turned by `e^(−πi·n²/L)`, with a chirp. The
//! convolution's length is set by the samples and bins taken at a time, not by
//! `L`, so a record is read a block at a time and only the bins asked for are
//! made: the lowest bins of a record far longer than any transform, or every
//! bin of one whose length has a prime factor too large to plan.

use std::f64::consts::TAU;
use std::sync::Arc;

use rspice_core::numerics::rustfft_qualification::{
    MAX_QUALIFIED_RUSTFFT_LENGTH, qualify_rustfft_forward_length,
};
use rustfft::Fft;
use rustfft::num_complex::Complex;

use super::cache::cached_fft_plan;
use super::fft_data::try_reserve_exact;
use super::{FftAllocationStage, FftBuildError};

/// The most bins one convolution makes: half its longest length, which leaves
/// the other half to the samples of a block.
const MAX_BINS: usize = MAX_QUALIFIED_RUSTFFT_LENGTH / 2 + 1;

/// `e^(−2πi·turns/whole)`, the turns taken whole by whole numbers, so the
/// angle of a sample far into a long record is as exact as the first one's.
fn turned(turns: u64, whole: u64) -> Complex<f64> {
    let angle = -TAU * ((turns % whole) as f64 / whole as f64);
    let (sin, cos) = angle.sin_cos();
    Complex::new(cos, sin)
}

fn zeros(count: usize) -> Result<Vec<Complex<f64>>, FftBuildError> {
    let mut values = Vec::new();
    try_reserve_exact(&mut values, count, FftAllocationStage::TransformBuffer)?;
    values.resize(count, Complex::new(0.0, 0.0));
    Ok(values)
}

/// Bins of the transform of one record, made from its samples a block at a
/// time.
pub(crate) struct BlockTransform {
    /// The record's length `L`.
    record: u64,
    /// The samples a block holds at most.
    block: usize,
    /// `e^(−πi·n²/L)` for every sample of a block and every bin.
    chirp: Vec<Complex<f64>>,
    /// The transform of the opposite chirp, over the convolution's length.
    kernel: Vec<Complex<f64>>,
    plan: Arc<dyn Fft<f64>>,
    work: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
}

impl BlockTransform {
    /// A transform that makes up to `bins` bins of a record of `record`
    /// samples at a time, `bins` at most [`MAX_BINS`].
    pub(crate) fn new(record: usize, bins: usize) -> Result<Self, FftBuildError> {
        let bins = bins.clamp(1, MAX_BINS);
        // Four times the bins keeps three quarters of each convolution for
        // samples; a short record needs no more than itself and the bins.
        let length = bins
            .saturating_mul(4)
            .min(record.saturating_add(bins))
            .checked_next_power_of_two()
            .map_or(MAX_QUALIFIED_RUSTFFT_LENGTH, |length| {
                length.min(MAX_QUALIFIED_RUSTFFT_LENGTH)
            });
        let block = length - bins + 1;
        let record = record as u64;
        let mut chirp = Vec::new();
        let reach = block.max(bins);
        try_reserve_exact(&mut chirp, reach, FftAllocationStage::TransformBuffer)?;
        chirp.extend((0..reach as u64).map(|n| turned(n * n, 2 * record)));
        let plan = cached_fft_plan(length)?;
        let mut kernel = zeros(length)?;
        for (index, turn) in chirp.iter().enumerate() {
            if index < bins {
                kernel[index] = turn.conj();
            }
            if (1..block).contains(&index) {
                kernel[length - index] = turn.conj();
            }
        }
        let mut scratch = Vec::new();
        let scratch_length = plan.get_inplace_scratch_len();
        try_reserve_exact(
            &mut scratch,
            scratch_length,
            FftAllocationStage::TransformScratch,
        )?;
        scratch.resize(scratch_length, Complex::new(0.0, 0.0));
        plan.process_with_scratch(&mut kernel, &mut scratch);
        Ok(Self {
            record,
            block,
            chirp,
            kernel,
            work: zeros(length)?,
            plan,
            scratch,
        })
    }

    /// The samples [`Self::add`] takes at a time at most.
    pub(crate) fn block(&self) -> usize {
        self.block
    }

    /// Add to `bins`, which begin at bin `first_bin`, what `samples`, which
    /// begin at sample `first_sample` of the record, give them.
    pub(crate) fn add(
        &mut self,
        samples: &[Complex<f64>],
        first_sample: usize,
        first_bin: usize,
        bins: &mut [Complex<f64>],
    ) {
        debug_assert!(samples.len() <= self.block);
        let (first_sample, first_bin) = (first_sample as u64, first_bin as u64);
        self.work.fill(Complex::new(0.0, 0.0));
        for (index, ((slot, sample), chirp)) in self
            .work
            .iter_mut()
            .zip(samples)
            .zip(&self.chirp)
            .enumerate()
        {
            *slot = sample * chirp;
            if first_bin != 0 {
                *slot *= turned(index as u64 * first_bin, self.record);
            }
        }
        self.plan
            .process_with_scratch(&mut self.work, &mut self.scratch);
        // The inverse transform is the forward one of the conjugate.
        for (value, kernel) in self.work.iter_mut().zip(&self.kernel) {
            *value = (*value * kernel).conj();
        }
        self.plan
            .process_with_scratch(&mut self.work, &mut self.scratch);
        let length = self.work.len() as f64;
        for (index, ((bin, value), chirp)) in
            bins.iter_mut().zip(&self.work).zip(&self.chirp).enumerate()
        {
            let made = value.conj() * chirp / length;
            *bin += if first_sample == 0 {
                made
            } else {
                made * turned(first_sample * (first_bin + index as u64), self.record)
            };
        }
    }
}

/// The transform of `samples`, at least its first `bins` bins: by one planned
/// transform where the length has a plan within the qualified bounds, and
/// through [`BlockTransform`] where it has none.
pub(crate) fn transformed(
    mut samples: Vec<Complex<f64>>,
    bins: usize,
) -> Result<Vec<Complex<f64>>, FftBuildError> {
    let length = samples.len();
    if qualify_rustfft_forward_length(length).is_ok() {
        let plan = cached_fft_plan(length)?;
        if plan.len() != length {
            return Err(FftBuildError::PlanInvariant {
                requested: length,
                plan_length: plan.len(),
                buffer_length: length,
            });
        }
        let scratch_length = plan.get_inplace_scratch_len();
        let mut scratch = Vec::new();
        try_reserve_exact(
            &mut scratch,
            scratch_length,
            FftAllocationStage::TransformScratch,
        )?;
        scratch.resize(scratch_length, Complex::new(0.0, 0.0));
        plan.process_with_scratch(&mut samples, &mut scratch);
        return Ok(samples);
    }
    let mut made = zeros(bins)?;
    let mut transform = BlockTransform::new(length, bins)?;
    for (index, bins) in made.chunks_mut(MAX_BINS).enumerate() {
        for (block, samples) in samples.chunks(transform.block()).enumerate() {
            transform.add(samples, block * transform.block(), index * MAX_BINS, bins);
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that repeat no pattern a transform could hide an error in.
    fn scattered(length: usize) -> Vec<Complex<f64>> {
        (0..length)
            .map(|index| {
                let turn = (index as f64 * 0.754_877_666_246_693).fract();
                Complex::new(turn - 0.5, (turn * 7.0).fract() - 0.5)
            })
            .collect()
    }

    fn by_definition(samples: &[Complex<f64>], bin: usize) -> Complex<f64> {
        samples
            .iter()
            .enumerate()
            .map(|(index, sample)| sample * turned(index as u64 * bin as u64, samples.len() as u64))
            .sum()
    }

    /// Every bin is the sum that defines it, whatever the record's length and
    /// however few of its bins or samples are taken at a time.
    #[test]
    fn a_block_transform_gives_the_bins_the_sum_gives() {
        for (length, bins) in [(16, 9), (97, 49), (360, 7), (1009, 505), (1009, 1009)] {
            let samples = scattered(length);
            // The bound a sum of `length` rounded products can be off by.
            let bound = 64.0 * f64::EPSILON * length as f64;
            let mut transform = BlockTransform::new(length, bins).expect("a transform");
            for taken in [transform.block(), 5.min(transform.block())] {
                for first_bin in [0, length / 3] {
                    let mut made = vec![Complex::new(0.0, 0.0); bins];
                    for (block, samples) in samples.chunks(taken).enumerate() {
                        transform.add(samples, block * taken, first_bin, &mut made);
                    }
                    for (index, bin) in made.iter().enumerate() {
                        let expected = by_definition(&samples, first_bin + index);
                        assert!(
                            (bin - expected).norm() <= bound,
                            "bin {index} from {first_bin} of {length} by {taken}: {bin} against {expected}"
                        );
                    }
                }
            }
        }
    }

    /// 262,147 is a prime whose own plan is refused. A tone in bin 1001
    /// stands there alone, at half its amplitude times the length.
    #[test]
    fn a_length_with_no_plan_is_transformed_all_the_same() {
        let length = 262_147;
        assert!(qualify_rustfft_forward_length(length).is_err());
        let samples = (0..length as u64)
            .map(|index| Complex::new(turned(index * 1001, length as u64).re, 0.0))
            .collect();
        let bins = transformed(samples, length / 2 + 1).expect("a transform");
        let half = length as f64 / 2.0;
        for (index, bin) in bins.iter().enumerate() {
            let expected = if index == 1001 { half } else { 0.0 };
            assert!(
                (bin - Complex::new(expected, 0.0)).norm() <= half * 1.0e-13,
                "bin {index}: {bin}"
            );
        }
    }
}
