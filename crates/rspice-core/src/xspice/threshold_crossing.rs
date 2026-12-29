//! When, inside an analog interval, a voltage crossed a threshold.
//!
//! An analog solver reports a voltage at the timepoints its step controller
//! chose, and nothing makes a logic threshold one of them. The crossing
//! may lie inside the attempted interval, and dating the
//! consequence at the step's end instead is an error of up to a whole
//! timestep — which on a `.tran` whose step is chosen by truncation error is
//! not a small or a fixed quantity.
//!
//! Linear interpolation between the two accepted samples is what the Xyce DIG
//! devices do, and it is what every consumer here does, so it is stated once:
//! [`threshold_crossing_time`] is the arithmetic, taking plain values, and the
//! callers that have a [`CmContext`](crate::xspice::CmContext) or a mixed-signal
//! trial supply them from whatever they call their own time fields.
//!
//! # Why it takes values rather than a context
//!
//! The two original statements of this were both methods reading `ctx.time`,
//! `ctx.time_prev` and `ctx.timestep` off a code-model context — which is the
//! one thing the mixed Verilog-AMS host does not have. Passing the three
//! numbers is what lets the interleave date an A/D crossing by the same rule
//! the code models date theirs, rather than by a third transcription that
//! could drift from them.

use crate::Value;

/// The time at which a voltage moving from `previous_voltage` to `voltage`
/// crossed `threshold`, interpolated between the accepted and candidate samples.
///
/// `time` is the candidate endpoint, `time_prev` the accepted start, and
/// `timestep` its length. The answer is clamped to the closed step interval,
/// so it can never date a consequence outside the step that produced it.
///
/// # When it declines to interpolate
///
/// Returning `time` — the end of the step, which is what an uninterpolated
/// sample would have said — is the answer whenever the interpolation has no
/// meaning to compute:
///
/// * a non-finite or non-positive timestep, which is the operating point and
///   the first transient point, where there is no interval to interpolate in;
/// * a non-finite voltage or threshold, where the arithmetic would propagate a
///   NaN into an event time;
/// * a voltage that did not move, where the line through the two samples is
///   horizontal and crosses the threshold either nowhere or everywhere.
///
/// Declining is not a failure and is not reported as one: an event dated at
/// the end of the step is exactly the behaviour of a sampler that does not
/// interpolate, so the caller gets the conservative answer rather than an
/// error it would have to invent a recovery for.
pub(crate) fn threshold_crossing_time(
    time: Value,
    time_prev: Value,
    timestep: Value,
    previous_voltage: Value,
    voltage: Value,
    threshold: Value,
) -> Value {
    if !timestep.is_finite()
        || timestep <= 0.0
        || !previous_voltage.is_finite()
        || !voltage.is_finite()
        || !threshold.is_finite()
        || voltage == previous_voltage
    {
        return time;
    }
    // Resolve extrapolation before forming differences, so even extreme finite
    // voltages cannot overflow into an incorrect endpoint fallback.
    let rising = voltage > previous_voltage;
    if (rising && threshold <= previous_voltage) || (!rising && threshold >= previous_voltage) {
        return time_prev;
    }
    if (rising && threshold >= voltage) || (!rising && threshold <= voltage) {
        return time;
    }
    let mut before = (threshold - previous_voltage).abs();
    let mut after = (voltage - threshold).abs();
    if !before.is_finite() || !after.is_finite() {
        let scale = previous_voltage
            .abs()
            .max(voltage.abs())
            .max(threshold.abs());
        before = (threshold / scale - previous_voltage / scale).abs();
        after = (voltage / scale - threshold / scale).abs();
    }
    let scale = before.max(after);
    let before = before / scale;
    let after = after / scale;
    let crossing = time - timestep * (after / (before + after));
    crossing.clamp(time_prev.min(time), time_prev.max(time))
}

/// The first representable instant on or after a connect-rule crossing.
/// A nearest-rounded root can put a digital event *before* its input edge.
/// Compute the chord on the actual endpoint clocks, retaining cancellation
/// in both the root and the sign of its rounding error.
#[cfg(feature = "veriloga")]
pub(crate) fn chord_event_time(
    time: Value,
    start: Value,
    before: Value,
    after: Value,
    edge: Value,
) -> Value {
    use rspice_veriloga_runtime::arithmetic::sum_products_ratio;

    let interpolate = || threshold_crossing_time(time, start, time - start, before, after, edge);
    if !((before < edge && edge < after) || (after < edge && edge < before)) {
        return interpolate();
    }
    // t = (start * (after - edge) + time * (edge - before)) / (after - before)
    let weighted = [
        (start, after),
        (-start, edge),
        (time, edge),
        (-time, before),
    ];
    let span = [(after, 1.0), (before, -1.0)];
    let Ok(t) = sum_products_ratio(weighted.into_iter(), span.into_iter()) else {
        return interpolate();
    };
    // t - exact. Exact cancellation gives +0, underflow retains its sign.
    let residual = [(t, after), (-t, before)]
        .into_iter()
        .chain(weighted.map(|(clock, voltage)| (-clock, voltage)));
    if sum_products_ratio(residual, span.into_iter()).is_ok_and(f64::is_sign_negative) {
        t.next_up()
    } else {
        t
    }
}

/// How near the end of `[start, time]` a crossing has to fall to *be* that
/// endpoint rather than a root inside the interval.
///
/// Endpoint roundoff at these magnitudes — 64 ulps of the larger endpoint,
/// which is what an interpolation across the interval can be trusted to —
/// widened to `floor`, the smallest step the solver can actually advance by,
/// because a physical root cannot be resolved more finely than that however
/// exactly it is named. In seconds throughout, independent of HDL precision.
///
/// Written once and called from every site that asks the question, so "this
/// crossing is the endpoint" cannot be answered two ways that disagree by a few
/// ulps. Two derivations of one number is how `settle_into` and
/// `MixedSignalHost::boundary_refinement_time` came to be able to
/// disagree about whether a landing had been reached.
#[cfg(feature = "veriloga")]
pub(crate) fn endpoint_root_window(time: f64, start: f64, floor: f64) -> f64 {
    (64.0 * f64::EPSILON * time.abs().max(start.abs())).max(floor)
}

/// The earliest instant a root may land after the accepted point `start`:
/// one minimum step past it, and never on it.
#[cfg(feature = "veriloga")]
pub(crate) fn first_landing_after(start: f64, minimum_timestep: f64) -> f64 {
    let mut first = (start + minimum_timestep).max(start.next_up());
    if first - start < minimum_timestep {
        first = first.next_up();
    }
    first
}

/// Where a root lands for a crossing it located at `crossing`, in an interval
/// from the accepted point `start` whose first instant a root may land on is
/// `first` ([`first_landing_after`]).
///
/// Past the crossing by half the resolution an interpolated crossing is
/// trusted to, 32 ulps of it and never less than one, as a Verilog-AMS
/// `cross()` lands past its root. A crossing has happened only where its
/// input reads past the threshold (VAMS-LRM 2.4 5.10.3.1), and one
/// representable instant past a crossing interpolated from rounded samples
/// can still read short of it, as 4 of the 200 edges of a 2 ns ramp did.
/// Half the window keeps the landing on the crossing as
/// [`endpoint_root_window`] judges it.
#[cfg(feature = "veriloga")]
pub(crate) fn root_landing(crossing: f64, start: f64, first: f64) -> f64 {
    let at = crossing.max(start);
    (at + 32.0 * f64::EPSILON * at.abs())
        .max(at.next_up())
        .max(first)
}

/// Whether both samples of a crossing lie within floating-point resolution of
/// the threshold — 64 ulps of the larger magnitude, the trust
/// [`endpoint_root_window`] gives an interpolation.
///
/// Such a crossing has no instant inside the interval: the signal never left
/// the threshold by more than roundoff across it, so the interpolated root is
/// roundoff too. Refining towards it cannot converge. A landed sample reads
/// the threshold to within the same few ulps and the decision law may hold the
/// old state there, so the next interval chases a root from that sample, one
/// solver floor at a time. That pinned C4's `full` SAR at the floor from
/// t = 0: its comparator output rests on exactly `vcc/2`, the converter's
/// threshold, while the top plate is grounded, and drifts a few ulps either
/// side of it at every step. The first instant the decision law reads the new
/// state is the candidate endpoint, so the transition is dated there; its
/// error is bounded by an interval across which the signal sat on the
/// threshold.
///
/// A crossing with either sample farther away — including an edge driven
/// through a converter resting on the threshold — is interpolated and refined
/// as before.
#[cfg(feature = "veriloga")]
pub(crate) fn crossing_below_resolution(accepted: f64, voltage: f64, threshold: f64) -> bool {
    let at_threshold = |sample: f64| {
        (sample - threshold).abs() <= 64.0 * f64::EPSILON * threshold.abs().max(sample.abs())
    };
    at_threshold(accepted) && at_threshold(voltage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "veriloga")]
    #[test]
    fn connect_events_round_towards_the_crossed_side() {
        // Accepted endpoints of a 3.3 V / 100 ns ramp bracketing 70%.
        // The nearest clock is one ulp before the first crossed clock.
        let edge = 0.7 * 3.3;
        for sign in [-1.0, 1.0] {
            assert_eq!(
                chord_event_time(
                    7.00000000000005e-8,
                    6.992799999999975e-8,
                    sign * 2.3076239999999917,
                    sign * 2.3100000000000165,
                    sign * edge,
                ),
                edge / (3.3 / 100e-9)
            );
            for (level, expected) in [(1.0, 0.1), (2.5, 0.25), (3.0, 0.3_f64.next_up())] {
                assert_eq!(
                    chord_event_time(1.0, 0.0, 0.0, sign * 10.0, sign * level),
                    expected
                );
            }
        }
    }

    #[test]
    fn a_crossing_is_dated_where_the_line_meets_the_threshold() {
        // 0 V to 1 V across 1 ns, threshold 0.25 V: a quarter of the way in.
        let crossing = threshold_crossing_time(1.0e-9, 0.0, 1.0e-9, 0.0, 1.0, 0.25);
        assert!(
            (crossing - 0.25e-9).abs() < 1.0e-24,
            "expected 0.25 ns, got {crossing:e}"
        );

        // Falling is the same line read the other way.
        let crossing = threshold_crossing_time(2.0e-9, 1.0e-9, 1.0e-9, 1.0, 0.0, 0.75);
        assert!(
            (crossing - 1.25e-9).abs() < 1.0e-24,
            "expected 1.25 ns, got {crossing:e}"
        );
    }

    #[test]
    fn small_and_extreme_finite_voltages_retain_their_crossing_fraction() {
        for (previous, voltage, threshold) in [
            (0.0, 1e-300, 2.5e-301),
            (-1e308, 1e308, -5e307),
            (1e308, -1e308, 5e307),
        ] {
            let crossing = threshold_crossing_time(1e-9, 0.0, 1e-9, previous, voltage, threshold);
            assert!(
                (crossing - 0.25e-9).abs() < 1e-24,
                "{previous:e} -> {voltage:e}, threshold={threshold:e}: {crossing:e}"
            );
        }
    }

    #[test]
    fn a_crossing_is_clamped_into_the_step_that_produced_it() {
        // A threshold already passed at the start of the step extrapolates
        // backwards; the answer is the start of the step, never before it.
        let crossing = threshold_crossing_time(2.0e-9, 1.0e-9, 1.0e-9, 2.0, 3.0, 0.5);
        assert!(
            (crossing - 1.0e-9).abs() < 1.0e-24,
            "expected the step start, got {crossing:e}"
        );

        // A threshold not yet reached extrapolates forwards; the answer is the
        // end of the step.
        let crossing = threshold_crossing_time(2.0e-9, 1.0e-9, 1.0e-9, 0.0, 0.1, 0.5);
        assert!(
            (crossing - 2.0e-9).abs() < 1.0e-24,
            "expected the step end, got {crossing:e}"
        );
    }

    #[test]
    fn a_step_with_nothing_to_interpolate_reports_its_own_end() {
        for (timestep, previous, voltage, threshold) in [
            (0.0, 0.0, 1.0, 0.5),
            (-1.0e-9, 0.0, 1.0, 0.5),
            (f64::NAN, 0.0, 1.0, 0.5),
            (1.0e-9, 0.5, 0.5, 0.5),
            (1.0e-9, f64::NAN, 1.0, 0.5),
            (1.0e-9, 0.0, f64::INFINITY, 0.5),
            (1.0e-9, 0.0, 1.0, f64::NAN),
        ] {
            assert_eq!(
                threshold_crossing_time(2.0e-9, 1.0e-9, timestep, previous, voltage, threshold),
                2.0e-9,
                "timestep {timestep:e} previous {previous} voltage {voltage} threshold {threshold}"
            );
        }
    }
}
