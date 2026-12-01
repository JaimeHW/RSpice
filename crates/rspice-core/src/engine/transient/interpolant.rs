//! Values between two accepted points, read off the step's linear interpolant.
//!
//! An accepted step joins its two points by a line, and a time inside the step reads its values
//! off that line: the steady-state search reads each capacitor's voltage and inductor's flux at a
//! clock edge this way, and a `.WAVE` file each of its samples. Neither solves anything more.

use crate::Value;

/// Write into `into` the values at `at` on the line from `from` at `step.0` to `to` at `step.1`.
/// A time outside the step reads its nearer end, and a step of no length reads `to`.
pub(super) fn read_between(
    step: (Value, Value),
    at: Value,
    from: &[Value],
    to: &[Value],
    into: &mut [Value],
) {
    let (start, end) = step;
    if end > start {
        let fraction = ((at - start) / (end - start)).clamp(0.0, 1.0);
        for ((value, &from), &to) in into.iter_mut().zip(from).zip(to) {
            *value = fraction.mul_add(to - from, from);
        }
    } else {
        into.copy_from_slice(to);
    }
}
