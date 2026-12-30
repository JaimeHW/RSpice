//! The conversion matrix's product taken through the time points of the
//! period.
//!
//! A pumped conductance couples sideband `m` to sideband `k` by the Fourier
//! coefficient `G[k - m]`, so its block of the conversion matrix is Toeplitz
//! and its product a convolution. The response's inverse transform times the
//! element's waveform, transformed back, is that convolution to rounding once
//! the transform is long enough that no difference `k - m` wraps around. The
//! cost follows the points times their logarithm, where visiting every pair
//! of sidebands follows their square.
//!
//! The waveform is the one the window's own coefficients describe, so the
//! product is the visited matrix's own, not a neighbour's.

use super::*;
use rustfft::{Fft, FftPlanner};
use std::cell::RefCell;
use std::sync::Arc;

/// Sidebands from which a window is solved through its time points. A
/// narrower one visits its pairs in less time than the transforms take.
pub(super) const WIDE_WINDOW: usize = 64;

/// A coefficient `constant + j*omega*slope` on every sideband's diagonal.
#[derive(Debug, Clone, Copy)]
pub(super) struct AffineEntry {
    pub row: usize,
    pub column: usize,
    pub constant: Value,
    pub slope: Value,
}

/// A coefficient with its own value at every sideband: a line, an N-port, a
/// filter or a nodal inductance.
#[derive(Debug, Clone)]
pub(super) struct SampledEntry {
    pub row: usize,
    pub column: usize,
    pub values: Vec<Complex64>,
}

/// A transformed unknown: `charge` takes it as `j*omega` times its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Signal {
    unknown: usize,
    charge: bool,
}

/// One pumped block's product: `waveform` times `source` into `sink`.
struct Term {
    source: usize,
    waveform: usize,
}

struct Route {
    sources: Vec<Signal>,
    sinks: Vec<(Signal, Vec<Term>)>,
}

impl Route {
    fn new(blocks: impl Iterator<Item = (Signal, Signal, usize)>) -> Self {
        let blocks = blocks.collect::<Vec<_>>();
        let sources = blocks
            .iter()
            .map(|block| block.0)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut sinks = BTreeMap::<Signal, Vec<Term>>::new();
        for (source, sink, waveform) in blocks {
            sinks.entry(sink).or_default().push(Term {
                source: sources
                    .binary_search(&source)
                    .expect("every block's source is listed"),
                waveform,
            });
        }
        Self {
            sources,
            sinks: sinks.into_iter().collect(),
        }
    }
}

#[derive(Default)]
struct Workspace {
    signals: Vec<Complex64>,
    sink: Vec<Complex64>,
    scratch: Vec<Complex64>,
}

pub(super) struct ConversionProduct {
    pub(super) unknowns: usize,
    sidebands: usize,
    /// Signed angular frequency of every sideband.
    pub(super) omegas: Vec<Value>,
    pub(super) affine: Vec<AffineEntry>,
    pub(super) sampled: Vec<SampledEntry>,
    /// Transform length: every difference of two sidebands has its own bin.
    length: usize,
    /// Pumped waveforms over `length` time points, divided by `length`.
    waveforms: Vec<Vec<Value>>,
    /// Each waveform's largest magnitude.
    peaks: Vec<Value>,
    /// The matrix's own product and its transpose's.
    routes: [Route; 2],
    to_time: Arc<dyn Fft<Value>>,
    to_sidebands: Arc<dyn Fft<Value>>,
    workspace: RefCell<Workspace>,
}

/// `count` equally spaced samples over the period of the real waveform with
/// Fourier coefficients `spectrum` at harmonics zero and up. Harmonics past
/// half the samples fold, as they do in any sampled waveform.
pub(super) fn periodic_samples(
    spectrum: &[Complex64],
    count: usize,
    transform: &dyn Fft<Value>,
    scratch: &mut Vec<Complex64>,
) -> Vec<Value> {
    let mut bins = vec![Complex64::ZERO; count];
    for (harmonic, &coefficient) in spectrum.iter().enumerate() {
        let bin = harmonic % count;
        bins[bin] += coefficient;
        if harmonic > 0 {
            bins[(count - bin) % count] += coefficient.conj();
        }
    }
    run_transform(transform, &mut bins, scratch);
    bins.into_iter().map(|value| value.re).collect()
}

pub(super) fn run_transform(
    transform: &dyn Fft<Value>,
    values: &mut [Complex64],
    scratch: &mut Vec<Complex64>,
) {
    let needed = transform.get_inplace_scratch_len();
    if scratch.len() < needed {
        scratch.resize(needed, Complex64::ZERO);
    }
    transform.process_with_scratch(values, &mut scratch[..needed]);
}

impl ConversionProduct {
    /// The product of `operator`, which has been validated; `None` when its
    /// window is narrow, or when a coefficient describes no real waveform.
    pub(super) fn new(operator: &PeriodicConversionOperator<'_>) -> Option<Self> {
        let s = operator.num_sidebands;
        if s < WIDE_WINDOW {
            return None;
        }
        let unknowns = operator.num_unknowns()?;
        let pumped = operator
            .g_spectra
            .iter()
            .map(|entry| (entry, false))
            .chain(operator.c_spectra.iter().map(|entry| (entry, true)))
            .collect::<Vec<_>>();
        if pumped
            .iter()
            .any(|((_, _, spectrum), _)| spectrum.first().is_some_and(|mean| mean.im != 0.0))
        {
            return None;
        }
        let length = s.checked_mul(2)?.checked_next_power_of_two()?;
        let mut planner = FftPlanner::new();
        let to_time = planner.plan_fft_inverse(length);
        let to_sidebands = planner.plan_fft_forward(length);
        let mut scratch = Vec::new();
        let scale = 1.0 / length as Value;
        let waveforms = pumped
            .iter()
            .map(|((_, _, spectrum), _)| {
                let kept = &spectrum[..spectrum.len().min(s)];
                let mut samples = periodic_samples(kept, length, to_time.as_ref(), &mut scratch);
                samples.iter_mut().for_each(|sample| *sample *= scale);
                samples
            })
            .collect::<Vec<_>>();
        let peaks = waveforms
            .iter()
            .map(|samples| {
                let peak = samples.iter().map(|v| v.abs()).fold(0.0, Value::max);
                peak * length as Value
            })
            .collect();
        let blocks = pumped
            .iter()
            .enumerate()
            .map(|(waveform, (entry, charge))| {
                let equation = Signal {
                    unknown: entry.0,
                    charge: *charge,
                };
                let unknown = Signal {
                    unknown: entry.1,
                    charge: false,
                };
                (equation, unknown, waveform)
            })
            .collect::<Vec<_>>();
        let routes = [
            Route::new(
                blocks
                    .iter()
                    .map(|&(row, column, wave)| (column, row, wave)),
            ),
            Route::new(blocks.iter().copied()),
        ];
        let (affine, sampled) = operator.diagonal_entries();
        Some(Self {
            unknowns,
            sidebands: s,
            omegas: (0..s).map(|band| operator.omega(band)).collect(),
            affine,
            sampled,
            length,
            waveforms,
            peaks,
            routes,
            to_time,
            to_sidebands,
            workspace: RefCell::default(),
        })
    }

    /// The matrix times `input`, or its plain transpose times `input`.
    pub(super) fn apply(&self, input: &[Complex64], transpose: bool) -> Vec<Complex64> {
        let s = self.sidebands;
        let mut output = vec![Complex64::ZERO; self.unknowns * s];
        let ends = |row: usize, column: usize| {
            let (sink, source) = if transpose {
                (column, row)
            } else {
                (row, column)
            };
            (sink * s..(sink + 1) * s, source * s..(source + 1) * s)
        };
        for entry in &self.affine {
            let (sink, source) = ends(entry.row, entry.column);
            for ((out, &value), &omega) in output[sink]
                .iter_mut()
                .zip(&input[source])
                .zip(&self.omegas)
            {
                let slope = omega * entry.slope;
                out.re += entry.constant * value.re - slope * value.im;
                out.im += entry.constant * value.im + slope * value.re;
            }
        }
        for entry in &self.sampled {
            let (sink, source) = ends(entry.row, entry.column);
            for ((out, &value), &coefficient) in output[sink]
                .iter_mut()
                .zip(&input[source])
                .zip(&entry.values)
            {
                *out += coefficient * value;
            }
        }
        self.add_pumped(input, transpose, &mut output);
        output
    }

    /// The pumped elements' part of [`Self::apply`].
    pub(super) fn apply_pumped(&self, input: &[Complex64], transpose: bool) -> Vec<Complex64> {
        let mut output = vec![Complex64::ZERO; self.unknowns * self.sidebands];
        self.add_pumped(input, transpose, &mut output);
        output
    }

    /// What rounding can leave in every equation of [`Self::apply_pumped`],
    /// in `|re| + |im|`.
    ///
    /// A transform of length `L` errs by at most `t*h` of its result's
    /// 2-norm, with `t = log2 L` and `h = (1 + 4*sqrt(2))*u`, `u` half of
    /// epsilon (Higham, Accuracy and Stability of Numerical Algorithms, 2nd
    /// ed., theorem 24.2). For an element with waveform `g` and an unknown
    /// with sidebands `x`, by the Cauchy-Schwarz inequality in each sum:
    ///
    /// - `g` came from a transform of its coefficients, so these are off by
    ///   `t*h*rms(g)` in the 2-norm, which moves any one equation by at most
    ///   `t*h*rms(g)*|x|`;
    /// - the transform of `x`, times `g`, moves it by at most
    ///   `t*h*max|g|*|x|`;
    /// - the transform back moves it by as much again.
    ///
    /// Together at most `3*t*h*max|g|*|x|`, and `sqrt(2)` times that in
    /// `|re| + |im|`, which the products' own rounding
    /// does not change to first order in `t`. The coefficients the matrix is
    /// built from came out of such a transform themselves, so an answer
    /// within this bound is exact for waveforms as close to the matrix's as
    /// those are to the devices' own.
    pub(super) fn pumped_rounding(&self, input: &[Complex64], transpose: bool) -> Vec<Value> {
        let s = self.sidebands;
        let route = &self.routes[usize::from(transpose)];
        let transform = (self.length as Value).log2()
            * (1.0 + 4.0 * std::f64::consts::SQRT_2)
            * 0.5
            * Value::EPSILON;
        let norms = route
            .sources
            .iter()
            .map(|source| {
                let values = &input[source.unknown * s..(source.unknown + 1) * s];
                let factor = |omega: Value| if source.charge { omega } else { 1.0 };
                values
                    .iter()
                    .zip(&self.omegas)
                    .map(|(&value, &omega)| (value * factor(omega)).norm_sqr())
                    .sum::<Value>()
                    .sqrt()
            })
            .collect::<Vec<_>>();
        let mut rounding = vec![0.0; self.unknowns * s];
        for (sink, terms) in &route.sinks {
            let through = terms
                .iter()
                .map(|term| self.peaks[term.waveform] * norms[term.source])
                .sum::<Value>();
            let bound = std::f64::consts::SQRT_2 * 3.0 * transform * through;
            for (rounding, &omega) in rounding[sink.unknown * s..(sink.unknown + 1) * s]
                .iter_mut()
                .zip(&self.omegas)
            {
                *rounding += if sink.charge {
                    bound * omega.abs()
                } else {
                    bound
                };
            }
        }
        rounding
    }

    fn add_pumped(&self, input: &[Complex64], transpose: bool, output: &mut [Complex64]) {
        let (s, length) = (self.sidebands, self.length);
        let route = &self.routes[usize::from(transpose)];
        // Coupling runs from sideband `m` to `k` by `G[k - m]` and in the
        // transpose from `k` to `m`, which swaps the transforms' directions.
        let (outward, back) = if transpose {
            (&self.to_sidebands, &self.to_time)
        } else {
            (&self.to_time, &self.to_sidebands)
        };
        let mut workspace = self.workspace.borrow_mut();
        let Workspace {
            signals,
            sink: total,
            scratch,
        } = &mut *workspace;
        signals.clear();
        signals.resize(route.sources.len() * length, Complex64::ZERO);
        for (source, samples) in route.sources.iter().zip(signals.chunks_exact_mut(length)) {
            let values = &input[source.unknown * s..(source.unknown + 1) * s];
            if source.charge {
                for ((sample, &value), &omega) in samples.iter_mut().zip(values).zip(&self.omegas) {
                    *sample = Complex64::new(-omega * value.im, omega * value.re);
                }
            } else {
                samples[..s].copy_from_slice(values);
            }
            run_transform(outward.as_ref(), samples, scratch);
        }
        for (sink, terms) in &route.sinks {
            total.clear();
            total.resize(length, Complex64::ZERO);
            for term in terms {
                let samples = &signals[term.source * length..(term.source + 1) * length];
                for ((sum, sample), &wave) in total
                    .iter_mut()
                    .zip(samples)
                    .zip(&self.waveforms[term.waveform])
                {
                    sum.re += wave * sample.re;
                    sum.im += wave * sample.im;
                }
            }
            run_transform(back.as_ref(), total, scratch);
            let values = &mut output[sink.unknown * s..(sink.unknown + 1) * s];
            if sink.charge {
                for ((out, &value), &omega) in values.iter_mut().zip(&*total).zip(&self.omegas) {
                    *out += Complex64::new(-omega * value.im, omega * value.re);
                }
            } else {
                for (out, &value) in values.iter_mut().zip(&*total) {
                    *out += value;
                }
            }
        }
    }
}
