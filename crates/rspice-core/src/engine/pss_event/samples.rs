//! The sampling instants of the circuit's `zi_*` filters on an orbit's mesh.
//!
//! A filter samples at fixed instants, which a run lands on by itself as it
//! does on a source's corner, so a mesh need not hold them. One whose output
//! jumps there moves what it drives at once, and the run solves the step that
//! lands there with the output after the jump. Over a step of the mesh that
//! would date the jump at the step's start. So the run is given a point just
//! before such an instant, and only the sliver between them holds the jump.

use super::newton::Orbit;
use crate::Value;
use crate::engine::transient::state_capture::CapturedTransientState;
use std::borrow::Cow;

/// How far before a jump the point before it lies, as a share of the period:
/// far below what a switch's change is dated to
/// ([`crate::engine::transient::switch_crossing::RESOLVED_SHARE`]) and far
/// above the rounding of a time.
const BEFORE: Value = 1.0e-9;

/// Whether a step of `length` that ends at a jump, over a `period`, lies in
/// the sliver before it. What changes at its start changed with the jump: the
/// search for a switch's crossing finds the output on its new side at the
/// jump and on its old one anywhere before.
pub(super) fn is_sliver(length: Value, period: Value) -> bool {
    length <= 2.0 * BEFORE * period
}

/// An instant a run lands on, and whether an output jumps there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Landing {
    pub(super) time: Value,
    pub(super) jumps: bool,
}

impl Orbit<'_> {
    /// `mesh` as a run from `start` takes it: with a point before each instant
    /// a filter's output jumps at, and none of its own beside a sample.
    pub(super) fn sampled_mesh<'m>(
        &self,
        start: &CapturedTransientState,
        mesh: &'m [Value],
    ) -> Cow<'m, [Value]> {
        let Some(&end) = mesh.last() else {
            return Cow::Borrowed(mesh);
        };
        if !self.basis.samples() {
            return Cow::Borrowed(mesh);
        }
        let landings = super::basis::sample_landings(&start.circuit, end);
        Cow::Owned(laid(
            mesh,
            start.time,
            landings,
            BEFORE * self.config.period(),
        ))
    }
}

/// `mesh`, from `t0`, without its points within twice `sliver` of one of
/// `landings`, and with one `sliver` before each that an output jumps at.
/// Landings as close to one another are one instant, computed by the clocks
/// of several filters.
fn laid(mesh: &[Value], t0: Value, mut landings: Vec<Landing>, sliver: Value) -> Vec<Value> {
    let end = mesh.last().copied();
    landings.sort_by(|a, b| a.time.total_cmp(&b.time));
    let beside = |time: Value| {
        let after = landings.partition_point(|landing| landing.time < time);
        let near = |landing: &Landing| (landing.time - time).abs() <= 2.0 * sliver;
        landings.get(after).is_some_and(near)
            || after
                .checked_sub(1)
                .is_some_and(|before| near(&landings[before]))
    };
    let mut points: Vec<Value> = mesh
        .iter()
        .copied()
        .filter(|&time| Some(time) == end || !beside(time))
        .collect();
    points.extend(
        landings
            .chunk_by(|a, b| b.time - a.time <= 2.0 * sliver)
            .filter(|instant| instant.iter().any(|landing| landing.jumps))
            .map(|instant| instant[0].time - sliver)
            .filter(|&time| time > t0 + sliver && Some(time) < end),
    );
    points.sort_by(Value::total_cmp);
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A jump gets a point before it, a ramp's start none, and what the mesh
    /// had beside either goes. Two clocks' readings of one instant are one.
    #[test]
    fn a_mesh_gets_one_point_before_each_jump() {
        let landing = |time, jumps| Landing { time, jumps };
        let mesh = [1.0, 2.0, 2.0 + 1.0e-10, 3.0, 4.0];
        let landings = vec![
            landing(3.0 + 1.0e-13, false),
            landing(2.0, true),
            landing(2.0 + 1.0e-13, true),
        ];
        assert_eq!(
            laid(&mesh, 0.0, landings, 1.0e-9),
            vec![1.0, 2.0 - 1.0e-9, 4.0]
        );
    }
}
