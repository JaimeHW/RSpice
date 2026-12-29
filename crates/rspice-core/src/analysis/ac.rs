//! AC Small-Signal Analysis

use crate::Complex64;
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::frequency_grid::FrequencyGridError;
use crate::netlist::FreqVariation;
use std::sync::Arc;

/// A voltage difference may have lost precision to a large common mode.
#[inline]
pub(crate) fn cancellation(a: Complex64, b: Complex64) -> bool {
    let size = |x: Complex64| x.re.abs().max(x.im.abs());
    size(a - b) < 1e-7 * size(a).max(size(b))
}

/// Endpoint tolerance scale for the sweep loop; ngspice's acan.c derives
/// it from CKTreltol (default 1e-3) so the final multiplicative step
/// still lands on fstop despite accumulated rounding.
const SWEEP_RELTOL: Value = 1e-3;

/// Generate AC sweep frequencies with ngspice-46 `acan.c` semantics.
///
/// * `Dec`: spans of at least a decade warp the step ratio so that
///   `floor(decades * n)` steps land exactly on `fstop`; shorter spans
///   anchor a pure `10^(1/n)` ratio at `fstart` and end at or below
///   `fstop`.
/// * `Oct`: always anchors a `2^(1/n)` ratio at `fstart` (never warped,
///   `fstop` is generally not hit exactly).
/// * `Lin`: `points` total spread evenly over the range, and one point
///   stays at `fstart`. Xyce, LTspice, QSPICE and ngspice's noise analysis
///   (noisean.c:158-163) step a two-point sweep to both ends, where
///   ngspice's AC analysis alone visits only `fstart` (acan.c:104-113).
///   The `.SP` and `.DISTO` parsers turn ngspice's own counts for those
///   analyses into this one (span.c:417-428, distoan.c:79-85).
///
/// # Legacy compatibility
///
/// This infallible wrapper is deprecated in favor of
/// `try_ac_sweep_frequencies`. It preserves the historical empty-vector
/// sentinel for downstream compatibility, but first-party execution paths
/// must use the checked API so invalid input and resource failures cannot be
/// mistaken for an analysis with no data.
pub fn ac_sweep_frequencies(
    variation: FreqVariation,
    points: usize,
    fstart: Value,
    fstop: Value,
) -> Vec<Value> {
    try_ac_sweep_frequencies(variation, points, fstart, fstop).unwrap_or_default()
}

/// Generate AC sweep frequencies while preserving validation, capacity, and
/// allocation failures.
pub(crate) fn try_ac_sweep_frequencies(
    variation: FreqVariation,
    points: usize,
    fstart: Value,
    fstop: Value,
) -> Result<Vec<Value>, FrequencyGridError> {
    try_ac_sweep_frequencies_with_abort(variation, points, fstart, fstop, &NoAbort)
}

/// Cancellable, fallible AC sweep generation with ngspice-46 semantics.
pub fn try_ac_sweep_frequencies_with_abort(
    variation: FreqVariation,
    points: usize,
    fstart: Value,
    fstop: Value,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, FrequencyGridError> {
    let sweep = AcSweep::new(variation, points, fstart, fstop, abort)?;
    sweep.collect(sweep.capacity()?, abort)
}

/// Generate a checked AC sweep without allocating or retaining more points
/// than `max_points`.
///
/// If stepping proves the sweep exceeds the limit,
/// [`FrequencyGridError::LimitExceeded`] reports `max_points + 1` as the
/// first known retained count above the ceiling. This bounded dry run avoids
/// both oversized allocation and attacker-controlled unbounded preflight.
pub fn try_ac_sweep_frequencies_bounded_with_abort(
    variation: FreqVariation,
    points: usize,
    fstart: Value,
    fstop: Value,
    max_points: usize,
    abort: &dyn AbortSignal,
) -> Result<Vec<Value>, FrequencyGridError> {
    let sweep = AcSweep::new(variation, points, fstart, fstop, abort)?;
    let count = sweep.visit(max_points, abort, |_| {})?;
    sweep.collect(count, abort)
}

/// Count the exact ngspice-compatible sweep without allocating frequency storage.
/// The same bounded stepping as the solver accounts for endpoint tolerance,
/// short LIN sweeps and floating-point progress, with cooperative cancellation.
pub fn try_ac_sweep_point_count_bounded_with_abort(
    variation: FreqVariation,
    points: usize,
    fstart: Value,
    fstop: Value,
    max_points: usize,
    abort: &dyn AbortSignal,
) -> Result<usize, FrequencyGridError> {
    AcSweep::new(variation, points, fstart, fstop, abort)?.visit(max_points, abort, |_| {})
}

/// The point count, resource check and solver all traverse the same grid.
/// Linear sweeps have a specified count. Only logarithmic ones stop by
/// comparing successive products against a frequency limit.
enum AcSweep {
    Linear {
        start: Value,
        stop: Value,
        count: usize,
    },
    Log {
        start: Value,
        limit: Value,
        ratio: Value,
        endpoint: Option<(usize, Value)>,
    },
}

fn log_span(start: Value, stop: Value) -> Value {
    let ratio = stop / start;
    if ratio.is_finite() {
        ratio.ln()
    } else {
        stop.ln() - start.ln()
    }
}

impl AcSweep {
    fn new(
        variation: FreqVariation,
        points: usize,
        start: Value,
        stop: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Self, FrequencyGridError> {
        ensure_not_aborted(abort)?;
        if points == 0 {
            return Err(FrequencyGridError::EmptySweep);
        }
        if !start.is_finite() || start < 0.0 || (variation != FreqVariation::Lin && start == 0.0) {
            return Err(FrequencyGridError::InvalidStartFrequency);
        }
        if !stop.is_finite() || start > stop {
            return Err(FrequencyGridError::InvalidStopFrequency);
        }
        if start == stop || variation == FreqVariation::Lin {
            let count = if start == stop { 1 } else { points };
            if count > 1 && super::frequency_grid::linear_frequency(start, stop, 1, count) <= start
            {
                return Err(FrequencyGridError::UnrepresentableSpacing);
            }
            return Ok(Self::Linear { start, stop, count });
        }
        let (ratio, endpoint) = match variation {
            FreqVariation::Dec if stop / start < 10.0 => {
                ((std::f64::consts::LN_10 / points as Value).exp(), None)
            }
            FreqVariation::Dec => {
                // Warp the ratio so floor(decades*n) steps span the range.
                let span = stop / start;
                let decades = if span.is_finite() {
                    span.log10()
                } else {
                    stop.log10() - start.log10()
                };
                let steps = (decades * points as Value).floor();
                (
                    (log_span(start, stop) / steps).exp(),
                    Some((steps as usize, stop)),
                )
            }
            FreqVariation::Oct => ((std::f64::consts::LN_2 / points as Value).exp(), None),
            FreqVariation::Lin => unreachable!(),
        };
        if !ratio.is_finite() || start * ratio <= start {
            return Err(FrequencyGridError::UnrepresentableSpacing);
        }
        let limit = stop + ratio * (stop * SWEEP_RELTOL);
        Ok(Self::Log {
            start,
            ratio,
            endpoint,
            limit: if limit.is_finite() { limit } else { stop },
        })
    }

    fn capacity(&self) -> Result<usize, FrequencyGridError> {
        match *self {
            Self::Linear { count, .. } => Ok(count),
            Self::Log {
                start,
                limit,
                ratio,
                ..
            } => {
                // Step zero and one spare slot for repeated-product rounding.
                let capacity = (log_span(start, limit) / ratio.ln()).ceil() + 2.0;
                if !capacity.is_finite() || capacity >= usize::MAX as Value {
                    return Err(FrequencyGridError::PointCountOverflow);
                }
                Ok(capacity as usize)
            }
        }
    }

    fn visit(
        &self,
        max_points: usize,
        abort: &dyn AbortSignal,
        mut emit: impl FnMut(Value),
    ) -> Result<usize, FrequencyGridError> {
        let mut freq = match *self {
            Self::Linear { start, .. } | Self::Log { start, .. } => start,
        };
        let mut index = 0usize;
        loop {
            if index.is_multiple_of(256) {
                ensure_not_aborted(abort)?;
            }
            if index == max_points {
                return Err(FrequencyGridError::LimitExceeded {
                    requested: max_points
                        .checked_add(1)
                        .ok_or(FrequencyGridError::PointCountOverflow)?,
                    limit: max_points,
                });
            }
            emit(freq);
            index += 1;
            let next = match *self {
                Self::Linear { start, stop, count } => {
                    if index == count {
                        break;
                    }
                    super::frequency_grid::linear_frequency(start, stop, index, count)
                }
                Self::Log {
                    start,
                    ratio,
                    limit,
                    endpoint,
                } => {
                    let next = if let Some((step, stop)) = endpoint
                        && index == step
                    {
                        // The warped last product can round past even MAX.
                        stop
                    } else if freq.is_subnormal() {
                        // Do not carry the rounding of a subnormal product
                        // into later steps. While subnormal, freq/start is
                        // at most 2^52, so the factor is safe to form.
                        start * ratio.powf(index as Value)
                    } else {
                        freq * ratio
                    };
                    if next > limit {
                        break;
                    }
                    next
                }
            };
            if !next.is_finite() || next <= freq {
                return Err(FrequencyGridError::UnrepresentableSpacing);
            }
            freq = next;
        }
        ensure_not_aborted(abort)?;
        Ok(index)
    }

    fn collect(
        &self,
        capacity: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, FrequencyGridError> {
        let mut frequencies = Vec::new();
        frequencies.try_reserve_exact(capacity).map_err(|source| {
            FrequencyGridError::Allocation {
                requested: capacity,
                source,
            }
        })?;
        self.visit(capacity, abort, |f| frequencies.push(f))
            .map_err(|error| match error {
                FrequencyGridError::LimitExceeded { .. } => FrequencyGridError::PointCountOverflow,
                other => other,
            })?;
        Ok(frequencies)
    }
}

#[inline]
fn ensure_not_aborted(abort: &dyn AbortSignal) -> Result<(), FrequencyGridError> {
    if abort.is_aborted() {
        Err(FrequencyGridError::Aborted)
    } else {
        Ok(())
    }
}

/// AC analysis result at a single frequency.
///
/// The sweep shares its immutable metadata across frequencies. When constructing
/// a point directly, convert name and label vectors with `.into()`.
#[derive(Debug, Clone)]
pub struct AcResult {
    /// Frequency
    pub frequency: Value,
    /// Stable node names aligned with `voltages`
    pub node_names: Arc<[String]>,
    /// Stable branch names aligned with `currents`
    pub branch_names: Arc<[String]>,
    /// Complex node voltages
    pub voltages: Vec<Complex64>,
    /// Complex branch currents
    pub currents: Vec<Complex64>,
    /// For each of `branch_names`, whether it is a label of a Verilog-A
    /// terminal meter's current that the deck reads but does not list:
    /// `X1:ip`, the current the meter `X1:p` lists. A lookup finds it; a
    /// listing of the sweep's columns leaves it out. Empty when no branch is
    /// one.
    pub unlisted_labels: Arc<[bool]>,
}

impl AcResult {
    /// Whether the branch at `index` is a column of its own, rather than a
    /// label only a lookup reads.
    pub fn lists_branch(&self, index: usize) -> bool {
        !self.unlisted_labels.get(index).copied().unwrap_or(false)
    }

    /// The point as its listing shows it: without the labels it answers to
    /// but does not list.
    pub fn listed(&self) -> std::borrow::Cow<'_, Self> {
        if !self.unlisted_labels.contains(&true) {
            return std::borrow::Cow::Borrowed(self);
        }
        let kept = |index: &usize| self.lists_branch(*index);
        let branches = (0..self.branch_names.len())
            .filter(kept)
            .collect::<Vec<_>>();
        std::borrow::Cow::Owned(Self {
            frequency: self.frequency,
            node_names: self.node_names.clone(),
            branch_names: branches
                .iter()
                .map(|&index| self.branch_names[index].clone())
                .collect(),
            voltages: self.voltages.clone(),
            currents: branches
                .iter()
                .filter_map(|&index| self.currents.get(index).copied())
                .collect(),
            unlisted_labels: Default::default(),
        })
    }

    /// Scalar storage for this point, including both complex components and frequency.
    pub fn retained_value_count(&self) -> usize {
        self.voltages
            .len()
            .saturating_add(self.currents.len())
            .saturating_mul(2)
            .saturating_add(1)
    }

    /// Get voltage magnitude at a node (1-indexed, consistent with SPICE)
    pub fn voltage_magnitude(&self, node: usize) -> Value {
        if node == 0 {
            return 0.0; // Ground is always 0V
        }
        self.voltages.get(node - 1).map(|v| v.norm()).unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::{CountingAbort, ImmediateAbort};

    fn sweep(variation: FreqVariation, points: usize, start: Value, stop: Value) -> Vec<Value> {
        try_ac_sweep_frequencies(variation, points, start, stop).expect("valid AC sweep")
    }

    #[test]
    fn decade_sweep_warps_to_span_whole_decade_ranges() {
        // ngspice-46: floor(decades*n) steps land exactly on fstop.
        let f = sweep(FreqVariation::Dec, 10, 1.0, 1.0e6);
        assert_eq!(f.len(), 61);
        assert_eq!(f[0], 1.0);
        let last = *f.last().unwrap();
        assert!((last - 1.0e6).abs() <= 1.0e6 * 1e-9, "last={last}");

        // Non-integer decade count: floor, not ceil (ngspice emits 55
        // points for 1Hz..300kHz at 10/decade, not 56).
        let f = sweep(FreqVariation::Dec, 10, 1.0, 3.0e5);
        assert_eq!(f.len(), 55);
        let last = *f.last().unwrap();
        assert!((last - 3.0e5).abs() <= 3.0e5 * 1e-9, "last={last}");
    }

    #[test]
    fn decade_sweep_anchors_at_fstart_for_sub_decade_ranges() {
        // Span under a decade keeps the pure 10^(1/n) ratio: 100..300 at
        // 10/decade gives 100*10^(k/10) up to 251.19, fstop not hit.
        let f = sweep(FreqVariation::Dec, 10, 100.0, 300.0);
        assert_eq!(f.len(), 5);
        assert_eq!(f[0], 100.0);
        let last = *f.last().unwrap();
        assert!((last - 251.188_643_150_958).abs() < 1e-9, "last={last}");
    }

    #[test]
    fn octave_sweep_never_warps() {
        // 10..50 at 2/octave: 10, 14.1, 20, 28.3, 40 — next step exceeds
        // fstop, which is not included.
        let f = sweep(FreqVariation::Oct, 2, 10.0, 50.0);
        assert_eq!(f.len(), 5);
        let last = *f.last().unwrap();
        assert!((last - 40.0).abs() < 40.0 * 1e-12, "last={last}");
    }

    #[test]
    fn linear_sweep_matches_ngspice_point_counts() {
        let f = sweep(FreqVariation::Lin, 5, 1.0e3, 2.0e3);
        assert_eq!(f.len(), 5);
        assert_eq!(f[0], 1.0e3);
        assert!((f[4] - 2.0e3).abs() < 1e-6);

        // Two points are both ends, as Xyce, LTspice, QSPICE and ngspice's
        // noise analysis step them; one point stays at the start.
        let f = sweep(FreqVariation::Lin, 2, 1.0e3, 2.0e3);
        assert_eq!(f, vec![1.0e3, 2.0e3]);
        let f = sweep(FreqVariation::Lin, 1, 1.0e3, 2.0e3);
        assert_eq!(f, vec![1.0e3]);
        let f = sweep(FreqVariation::Lin, 1, 1.0e3, 1.0e3);
        assert_eq!(f, vec![1.0e3]);
    }

    #[test]
    fn degenerate_ranges_are_rejected_or_single_point() {
        assert_eq!(
            try_ac_sweep_frequencies(FreqVariation::Dec, 10, 0.0, 1.0e3),
            Err(FrequencyGridError::InvalidStartFrequency)
        );
        assert_eq!(
            try_ac_sweep_frequencies(FreqVariation::Dec, 10, 1.0e3, 1.0),
            Err(FrequencyGridError::InvalidStopFrequency)
        );
        assert_eq!(
            try_ac_sweep_frequencies(FreqVariation::Dec, 0, 1.0, 1.0e3),
            Err(FrequencyGridError::EmptySweep)
        );
        // Equal start/stop emits exactly one point for log sweeps.
        assert_eq!(sweep(FreqVariation::Dec, 10, 5.0e3, 5.0e3), vec![5.0e3]);
        assert_eq!(sweep(FreqVariation::Oct, 10, 5.0e3, 5.0e3), vec![5.0e3]);
    }

    #[test]
    fn narrow_linear_sweeps_keep_the_count_and_endpoints_on_every_route() {
        for (start, stop, count) in [
            (1e9, 1e9 + 1.0, 1001),
            (1e9, 1e9 + 0.001, 1001),
            (1e12, 1e12 + 1.0, 101),
            (0.0, Value::from_bits(15), 11),
        ] {
            let grid = sweep(FreqVariation::Lin, count, start, stop);
            assert_eq!(grid.len(), count);
            assert_eq!((grid[0], grid[count - 1]), (start, stop));
            assert!(grid.windows(2).all(|pair| pair[0] < pair[1]));
            assert_eq!(
                try_ac_sweep_frequencies_bounded_with_abort(
                    FreqVariation::Lin,
                    count,
                    start,
                    stop,
                    count,
                    &NoAbort
                )
                .unwrap(),
                grid
            );
        }
    }

    #[test]
    fn logarithmic_sweep_handles_coincident_and_widely_separated_endpoints() {
        assert_eq!(sweep(FreqVariation::Oct, 10000, 1e9, 1e9), [1e9]);
        let unit = Value::from_bits(1);
        assert_eq!(sweep(FreqVariation::Dec, 1, unit, 6.0 * unit), [unit]);
        // The third and fourth steps from 35 both round to 38 units.
        assert_eq!(
            try_ac_sweep_frequencies(FreqVariation::Dec, 100, 35.0 * unit, 175.0 * unit),
            Err(FrequencyGridError::UnrepresentableSpacing)
        );
        let grid = sweep(FreqVariation::Dec, 100, 44.0 * unit, 220.0 * unit);
        assert_eq!(grid.len(), 70);
        let grid = sweep(FreqVariation::Dec, 10, 1e300, Value::MAX);
        assert_eq!(grid.last(), Some(&Value::MAX));
        for (variation, density, count) in [
            (FreqVariation::Dec, 10, 4021),
            (FreqVariation::Oct, 1, 1336),
        ] {
            let grid = sweep(variation, density, 1e-202, 1e200);
            assert_eq!(grid.len(), count);
            if variation == FreqVariation::Dec {
                assert_eq!(grid.last(), Some(&1e200));
            }
            assert_eq!(
                grid,
                try_ac_sweep_frequencies_bounded_with_abort(
                    variation, density, 1e-202, 1e200, count, &NoAbort
                )
                .unwrap()
            );
        }
    }

    #[test]
    fn extreme_linear_sweep_never_admits_an_infinite_frequency() {
        let frequencies = sweep(FreqVariation::Lin, 3, 0.0, Value::MAX);
        assert_eq!(frequencies, vec![0.0, Value::MAX / 2.0, Value::MAX]);
        assert!(frequencies.iter().all(|frequency| frequency.is_finite()));
    }

    /// A point count whose step rounding cannot take is refused. Stepping it
    /// stops after the first point, which used to come back as a one-point
    /// sweep for a card that asked for billions (`.ac dec 1e18 1 10`).
    #[test]
    fn a_step_rounding_cannot_take_is_refused_not_cut_to_one_point() {
        let huge = 1_000_000_000_000_000_000_usize;
        for (variation, points, start, stop) in [
            (FreqVariation::Lin, 3, 0.0, Value::from_bits(1)),
            (
                FreqVariation::Lin,
                usize::MAX,
                1.0e300,
                1.000_000_000_000_001e300,
            ),
            (FreqVariation::Dec, huge, 1.0, 10.0),
            (FreqVariation::Dec, huge, 1.0, 2.0),
            (FreqVariation::Oct, huge, 1.0, 10.0),
            (FreqVariation::Lin, huge, 1.0, 10.0),
        ] {
            assert_eq!(
                try_ac_sweep_frequencies(variation, points, start, stop),
                Err(FrequencyGridError::UnrepresentableSpacing),
                "{variation:?} {points} {start} {stop}"
            );
            assert_eq!(
                try_ac_sweep_point_count_bounded_with_abort(
                    variation, points, start, stop, 2_000_000, &NoAbort
                ),
                Err(FrequencyGridError::UnrepresentableSpacing),
                "{variation:?} {points} {start} {stop}"
            );
        }
        // A one-point span is still one point, however dense the card.
        assert_eq!(sweep(FreqVariation::Dec, huge, 5.0, 5.0), vec![5.0]);
        assert_eq!(sweep(FreqVariation::Oct, huge, 5.0, 5.0), vec![5.0]);
    }

    #[test]
    fn checked_sweep_reports_allocation_and_cancellation() {
        assert!(matches!(
            try_ac_sweep_frequencies(FreqVariation::Lin, usize::MAX / 2, 0.0, 1.0),
            Err(FrequencyGridError::Allocation {
                requested, ..
            }) if requested == usize::MAX / 2
        ));
        assert_eq!(
            try_ac_sweep_frequencies_with_abort(
                FreqVariation::Dec,
                10,
                1.0,
                1.0e3,
                &ImmediateAbort,
            ),
            Err(FrequencyGridError::Aborted)
        );
        let abort = CountingAbort::new(1);
        assert_eq!(
            try_ac_sweep_frequencies_with_abort(FreqVariation::Lin, 600, 1.0, 2.0, &abort,),
            Err(FrequencyGridError::Aborted)
        );
    }

    #[test]
    fn bounded_sweep_preflights_exact_small_grids_and_stops_at_the_ceiling() {
        for (variation, points, start, stop, expected) in [
            (FreqVariation::Dec, 10, 1.0, 1000.0, 31),
            (FreqVariation::Dec, 2, 10.0, 800.0, 4),
            (FreqVariation::Oct, 2, 8.0, 20.0, 3),
            (FreqVariation::Lin, 2, 0.0, 100.0, 2),
            (FreqVariation::Lin, 3, 0.0, 100.0, 3),
            (FreqVariation::Dec, 10, 100.0, 100.0, 1),
        ] {
            assert_eq!(
                try_ac_sweep_point_count_bounded_with_abort(
                    variation, points, start, stop, expected, &NoAbort
                )
                .unwrap(),
                expected
            );
            assert!(matches!(
                try_ac_sweep_point_count_bounded_with_abort(
                    variation,
                    points,
                    start,
                    stop,
                    expected - 1,
                    &NoAbort
                ),
                Err(FrequencyGridError::LimitExceeded { .. })
            ));
        }
        assert_eq!(
            try_ac_sweep_point_count_bounded_with_abort(
                FreqVariation::Dec,
                10,
                1.0,
                1000.0,
                31,
                &crate::abort_signal::ImmediateAbort
            ),
            Err(FrequencyGridError::Aborted)
        );

        assert_eq!(
            try_ac_sweep_frequencies_bounded_with_abort(
                FreqVariation::Dec,
                10,
                1.0,
                1.0e3,
                31,
                &NoAbort,
            )
            .expect("31-point decade grid fits the bound")
            .len(),
            31
        );
        assert_eq!(
            try_ac_sweep_frequencies_bounded_with_abort(
                FreqVariation::Lin,
                usize::MAX / 2,
                0.0,
                1.0,
                10,
                &NoAbort,
            ),
            Err(FrequencyGridError::LimitExceeded {
                requested: 11,
                limit: 10,
            })
        );
        assert_eq!(
            try_ac_sweep_frequencies_bounded_with_abort(
                FreqVariation::Lin,
                3,
                0.0,
                1.0,
                0,
                &NoAbort,
            ),
            Err(FrequencyGridError::LimitExceeded {
                requested: 1,
                limit: 0,
            })
        );
    }
}
