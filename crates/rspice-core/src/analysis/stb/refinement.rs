//! Refine only unresolved crossings, using the same traversal for the
//! original complex solves and for checking the evidence on reopen.

use super::{BodePoint, Complex64, NyquistPoint, StbAnalysisError, poll_abort, try_reserve_exact};
use crate::AbortSignal;

// A coarse grid can hide multiple crossings. Bound total work even when
// each subdivision reveals two further crossings.
const MAX_SOLVES_PER_STEP: usize = 64;
const MAX_RATIO: f64 = 1.01;

type Sample = (f64, Complex64);

fn crosses(a: Complex64, b: Complex64) -> bool {
    let (m0, m1) = (a.norm(), b.norm());
    if (m0 < 1.0 && m1 > 1.0) || (m0 > 1.0 && m1 < 1.0) {
        return true;
    }
    if a.im == 0.0 || b.im == 0.0 || a.im.is_sign_positive() == b.im.is_sign_positive() {
        return false;
    }
    // Opposite imaginary signs only cross the negative real axis if
    // the two principal arguments are separated by more than half a turn.
    (a.arg() - b.arg()).abs() > std::f64::consts::PI
}

/// On a regular, adequately sampled logarithmic sweep the local polynomial
/// is more accurate than adding a few isolated midpoints. A short or
/// nonuniform sweep cannot rely on those neighbours.
fn needs_refinement(index: usize, len: usize, sample: &impl Fn(usize) -> Sample) -> bool {
    let (f0, a) = sample(index);
    let (f1, b) = sample(index + 1);
    if f1 <= f0 * MAX_RATIO || !crosses(a, b) {
        return false;
    }
    let ratio = f1 / f0;
    if len < 6 || ratio > 1.585 {
        return true;
    }
    let start = index.saturating_sub(2).min(len - 6);
    (start..start + 5).any(|i| {
        let (lo, gain) = sample(i);
        let (hi, next) = sample(i + 1);
        gain == Complex64::default()
            || next == Complex64::default()
            || (hi / lo - ratio).abs() > 1e-8
    })
}

struct Step<'a, M, V, F> {
    remaining: usize,
    index: usize,
    measure: &'a mut M,
    visit: &'a mut V,
    error: &'a F,
    abort: &'a dyn AbortSignal,
}

impl<E, M, V, F> Step<'_, M, V, F>
where
    M: FnMut(f64) -> Result<Complex64, E>,
    V: FnMut(Sample),
    F: Fn(StbAnalysisError) -> E,
{
    fn split(&mut self, left: Sample, right: Sample) -> Result<(), E> {
        if right.0 <= left.0 * MAX_RATIO || !crosses(left.1, right.1) {
            return Ok(());
        }
        super::ensure_not_aborted(self.abort).map_err(self.error)?;
        let invalid = |reason| {
            (self.error)(StbAnalysisError::InvalidSample {
                index: self.index,
                reason,
            })
        };
        let frequency = left.0.sqrt() * right.0.sqrt();
        if self.remaining == 0 || !(left.0 < frequency && frequency < right.0) {
            return Err(invalid(
                "STB crossover refinement exhausted, use a finer sweep",
            ));
        }
        self.remaining -= 1;
        let gain = (self.measure)(frequency)?;
        if !gain.re.is_finite() || !gain.im.is_finite() {
            return Err(invalid("invalid refined STB return ratio"));
        }
        let mid = (frequency, gain);
        self.split(left, mid)?;
        (self.visit)(mid);
        self.split(mid, right)
    }
}

/// Measure in deterministic bisection order, visit in frequency order.
pub(crate) fn walk<E>(
    len: usize,
    sample: impl Fn(usize) -> Sample,
    mut measure: impl FnMut(f64) -> Result<Complex64, E>,
    mut visit: impl FnMut(Sample),
    error: impl Fn(StbAnalysisError) -> E,
    abort: &dyn AbortSignal,
) -> Result<(), E> {
    for index in 0..len.saturating_sub(1) {
        poll_abort(abort, index).map_err(&error)?;
        let left = sample(index);
        visit(left);
        if needs_refinement(index, len, &sample) {
            Step {
                remaining: MAX_SOLVES_PER_STEP,
                index,
                measure: &mut measure,
                visit: &mut visit,
                error: &error,
                abort,
            }
            .split(left, sample(index + 1))?;
        }
    }
    if len > 0 {
        visit(sample(len - 1));
    }
    Ok(())
}

pub(super) fn replay(
    points: &[BodePoint],
    refinement: &[NyquistPoint],
    transmission: bool,
    abort: &dyn AbortSignal,
) -> Result<Vec<BodePoint>, StbAnalysisError> {
    let mut merged = Vec::new();
    try_reserve_exact(
        &mut merged,
        points.len().saturating_add(refinement.len()),
        "STB margin samples",
    )?;
    let mut next = 0;
    let mut phase = None;
    let invalid = |index| StbAnalysisError::InvalidSample {
        index,
        reason: "inconsistent STB refinement evidence",
    };
    let mut visit = |(frequency, gain)| {
        let mut point = BodePoint::from_loop_gain(frequency, gain);
        point.unwrap_after(phase);
        phase = point.phase_deg;
        merged.push(point);
    };
    let sample = |i: usize| {
        let p = &points[i];
        (
            p.frequency,
            if transmission {
                -p.loop_gain
            } else {
                p.loop_gain
            },
        )
    };
    if refinement.is_empty() {
        for i in 0..points.len() {
            poll_abort(abort, i)?;
            visit(sample(i));
        }
    } else {
        walk(
            points.len(),
            sample,
            |frequency| {
                let p = refinement.get(next).ok_or_else(|| invalid(next))?;
                if p.frequency != frequency {
                    return Err(invalid(next));
                }
                next += 1;
                Ok(Complex64::new(p.real, p.imag))
            },
            visit,
            |e| e,
            abort,
        )?;
        if next != refinement.len() {
            return Err(invalid(next));
        }
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoAbort;

    #[test]
    fn crossing_work_is_bounded_per_step_on_linear_sweeps() {
        use super::super::{STENCIL_VISITS, StbAnalyzer};
        for n in [501, 1001, 2001] {
            for crossings in [false, true] {
                // Same return ratio as the RF regression deck cross.cir.
                let gain = |frequency: f64| {
                    let modulation = if crossings {
                        (std::f64::consts::PI * frequency).cos()
                    } else {
                        1.0
                    };
                    Complex64::new(2.0 / (2.0 + 0.5 * modulation), 0.0)
                };
                let mut solves = 0;
                let mut points = Vec::new();
                walk(
                    n,
                    |i| {
                        let frequency = (i + 1) as f64;
                        (frequency, gain(frequency))
                    },
                    |f| {
                        solves += 1;
                        Ok(gain(f))
                    },
                    |(f, g)| points.push(BodePoint::from_loop_gain(f, g)),
                    |e| e,
                    &NoAbort,
                )
                .unwrap();
                STENCIL_VISITS.set(0);
                let margins = StbAnalyzer::extract_margins(&points, &[], false, &NoAbort).unwrap();
                let visits = STENCIL_VISITS.get();
                let expected = if crossings { n - 1 } else { 0 };
                assert_eq!(margins.num_crossovers, expected);
                assert_eq!(visits, 6 * expected);
                assert!(solves < 250 && (crossings || solves == 0));
                eprintln!(
                    "{n} points, {expected} crossings, {visits} stencil visits, {solves} extra solves"
                );
            }
        }
    }

    #[test]
    fn no_crossover_or_near_zero_gain_needs_no_additional_solves() {
        for gain in [0.0, 1e-300, 0.5] {
            walk(
                2,
                |i| (if i == 0 { 1.0 } else { 1e9 }, Complex64::new(gain, 0.0)),
                |_| panic!("a flat loop needs no refinement"),
                |_| {},
                |e| e,
                &NoAbort,
            )
            .unwrap();
        }
    }

    #[test]
    fn unstable_three_pole_loop_preserves_signed_margins() {
        let gain = |f| 16.0 / Complex64::new(1.0, f / 1e3).powi(3);
        let frequency = [500.0, 4000.0];
        let mut points = Vec::new();
        let mut phase = None;
        walk(
            2,
            |i| (frequency[i], gain(frequency[i])),
            |f| Ok(gain(f)),
            |(f, gain)| {
                let mut point = BodePoint::from_loop_gain(f, gain);
                point.unwrap_after(phase);
                phase = point.phase_deg;
                points.push(point);
            },
            |e| e,
            &NoAbort,
        )
        .unwrap();
        let margins =
            super::super::StbAnalyzer::extract_margins(&points, &[], false, &NoAbort).unwrap();
        let unity = (16f64.powf(2.0 / 3.0) - 1.0).sqrt();
        let pm = margins.phase_margin.unwrap();
        assert!((pm.value - (180.0 - 3.0 * unity.atan().to_degrees())).abs() < 0.1);
        let gm = margins.gain_margin.unwrap();
        assert!((gm.value + 20.0 * 2f64.log10()).abs() < 0.01);
        assert!((gm.frequency / 3f64.sqrt() / 1e3 - 1.0).abs() < 1e-3);
    }

    #[test]
    fn exhausting_the_refinement_budget_fails_instead_of_publishing_a_guess() {
        let mut solves = 0;
        // Unity and phase cross simultaneously, alternating between quadrants
        // so each subdivision can expose another unresolved crossing.
        let gain = |f: f64| {
            Complex64::from_polar(
                if (f.ln() * 1e5).cos() > 0.0 { 0.5 } else { 2.0 },
                if (f.ln() * 1e5).sin() > 0.0 {
                    3.0
                } else {
                    -3.0
                },
            )
        };
        let result = walk(
            2,
            |i| {
                (
                    if i == 0 { 1.0 } else { 1e100 },
                    Complex64::new(if i == 0 { 0.5 } else { 2.0 }, 0.0),
                )
            },
            |f| {
                solves += 1;
                Ok(gain(f))
            },
            |_| {},
            |e| e,
            &NoAbort,
        );
        assert!(
            matches!(result, Err(StbAnalysisError::InvalidSample { .. })),
            "{result:?} after {solves} solves"
        );
        assert_eq!(solves, MAX_SOLVES_PER_STEP);
    }
}
