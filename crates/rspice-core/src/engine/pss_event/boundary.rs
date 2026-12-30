//! The quiet boundary and the nominal mesh.
//!
//! The boundary `t0` lies in the last stabilization period, at the candidate
//! instant farthest from every event: no event within the guard `g` and no
//! `transition` or `slew` ramp in flight. The segment restarts the
//! integrator at order one at `t0`, so the period map depends on the image's
//! accepted state alone. An event is known only to the step it was found in,
//! so candidates whose distances differ by less than that step are equally
//! quiet, and the earliest of them is the boundary: which one is farther is
//! then where the stabilization's steps fell, which roundoff moves. A switch
//! closed for exactly half its period puts a candidate in each phase at the
//! same distance from its two changes.
//!
//! The nominal mesh is the stabilization's accepted points over the window
//! `(t0, t0 + T]`, without the points beside its state-dependent events: the
//! last before each change and the first after it. The stabilization's step
//! control lands on such a change, short of a switch's by a fraction of its
//! resolution and past a root's, and a traversal locates its own events and
//! cuts the step it finds them in, so the old landings would only leave
//! slivers beside the new ones. A landing kept a few picoseconds short of a
//! switch's change put the traversal's change on one side of it or the other
//! as the state moved, so the period map was only piecewise smooth there and
//! its linearization could not be certified. The period boundary `nT` inside
//! the window is added, so the orbit has a sample at phase zero.

use super::basis::{Probe, ShootingBasis};
use crate::Value;

/// One event a run met: when, which discrete quantity changed, and whether
/// the change follows from the analog state (a crossing or a switch).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ObservedEvent {
    /// The first instant the new value was seen.
    pub(super) time: Value,
    /// The last instant the old value was seen: the change lies after it,
    /// and at or before `time`.
    pub(super) before: Value,
    /// Index of the quantity in the basis's discrete fingerprint.
    pub(super) quantity: usize,
    /// The value it changed to.
    pub(super) value: u64,
    pub(super) state_dependent: bool,
    /// The rate of the crossing expression at the event, when one crossed.
    pub(super) slope: Option<Value>,
}

/// The events between consecutive probes, in time order.
pub(super) fn events(basis: &ShootingBasis, probes: &[Probe]) -> Vec<ObservedEvent> {
    let mut events = Vec::new();
    let fingerprints: Vec<_> = probes
        .iter()
        .map(|probe| basis.fingerprint(probe))
        .collect();
    let crossing_start = basis.crossing_offset();
    for index in 1..probes.len() {
        let (before, after) = (&fingerprints[index - 1], &fingerprints[index]);
        for (quantity, (old, new)) in before.values.iter().zip(&after.values).enumerate() {
            if old == new {
                continue;
            }
            let crossing = quantity
                .checked_sub(crossing_start)
                .filter(|detector| *detector < probes[index].crossings.len());
            // A crossing against a detector's direction changes nothing the
            // model reads, so a comparator's rising and falling detectors on
            // one threshold are one event each way and not two.
            let detectors = |at: usize| probes.get(at)?.crossings.get(crossing?);
            if let (Some(earlier), Some(here)) = (detectors(index - 1), detectors(index))
                && !here.fired_since(earlier)
            {
                continue;
            }
            let slope = detectors(index + 1).and_then(|next| {
                let here = detectors(index)?;
                let dt = probes[index + 1].time - probes[index].time;
                (dt > 0.0).then(|| (next.value - here.value) / dt)
            });
            events.push(ObservedEvent {
                time: probes[index].time,
                before: probes[index - 1].time,
                quantity,
                value: *new,
                state_dependent: basis.is_state_dependent(quantity),
                slope,
            });
        }
    }
    events
}

/// Order by quantity the events that follow one another within
/// `resolution`. Such changes are one instant at the orbit's resolution: a
/// logic output that switches a switch changes it at the instant the logic
/// changed, and whether a traversal saw the two at one accepted point or at
/// two a picosecond apart is where its steps fell, which the mesh moves.
pub(super) fn order_simultaneous(events: &mut [ObservedEvent], resolution: Value) {
    let mut start = 0;
    while start < events.len() {
        let mut end = start + 1;
        while end < events.len() && events[end].time - events[end - 1].time <= resolution {
            end += 1;
        }
        events[start..end].sort_by_key(|event| event.quantity);
        start = end;
    }
}

/// The boundary instant chosen among the candidates.
#[derive(Clone, Debug)]
pub(super) struct BoundaryChoice {
    /// Index of the chosen candidate.
    pub(super) candidate: usize,
    /// Its distance to the nearest event, in seconds.
    pub(super) distance: Value,
}

/// Why no candidate is quiet: the busiest reason any of them gave.
#[derive(Clone, Debug)]
pub(super) enum NoQuietBoundary {
    /// A ramp in flight at every candidate, in this instance.
    Ramping(String),
    /// An event within the guard of every candidate, on this quantity.
    Busy(usize),
}

/// Choose the quietest candidate.
///
/// `events` are the stabilization's events; an event `e` of the last period
/// also stands for `e + T` and `e - T`. A candidate is quiet when no event
/// and no ramp in flight lies within `guard` of it. `candidates` are in time
/// order, and a later one is quieter only by more than the steps the events
/// nearest the two were found in.
pub(super) fn choose(
    candidates: &[(Value, &Probe)],
    events: &[ObservedEvent],
    period: Value,
    guard: Value,
) -> Result<BoundaryChoice, NoQuietBoundary> {
    // The quietest candidate so far, and the step its nearest event was
    // found in.
    let mut best: Option<(BoundaryChoice, Value)> = None;
    let mut ramping = None;
    let mut busiest = None;
    for (index, &(time, probe)) in candidates.iter().enumerate() {
        if let Some(instance) = &probe.ramping {
            ramping.get_or_insert_with(|| instance.clone());
            continue;
        }
        let mut distance = Value::INFINITY;
        let mut nearest: Option<&ObservedEvent> = None;
        for event in events {
            for shift in [-period, 0.0, period] {
                let gap = (event.time + shift - time).abs();
                if gap < distance {
                    distance = gap;
                    nearest = Some(event);
                }
            }
        }
        if distance <= guard {
            busiest = busiest.or(nearest.map(|event| event.quantity));
            continue;
        }
        let found_in = nearest.map_or(0.0, |event| event.time - event.before);
        if best.as_ref().is_none_or(|(best, best_found_in)| {
            distance > best.distance + found_in.max(*best_found_in)
        }) {
            best = Some((
                BoundaryChoice {
                    candidate: index,
                    distance,
                },
                found_in,
            ));
        }
    }
    best.map(|(choice, _)| choice)
        .ok_or(match (ramping, busiest) {
            (Some(instance), _) => NoQuietBoundary::Ramping(instance),
            (None, Some(quantity)) => NoQuietBoundary::Busy(quantity),
            (None, None) => NoQuietBoundary::Busy(0),
        })
}

/// `candidates` moved between the samples of `clocks`, each a sampling period
/// and its first instant: each stays between the two samples it lies between,
/// in the middle half and at its own share of the way. Candidates spread
/// evenly over a period would all fall on the samples of a filter that takes
/// a multiple of their number. Those that leave `window` are left out.
pub(super) fn between_samples(
    candidates: Vec<Value>,
    window: (Value, Value),
    clocks: &[(Value, Value)],
) -> Vec<Value> {
    // The multiples of the golden section are as far apart as any.
    const SECTION: Value = 0.618_033_988_749_894_9;
    let mut moved: Vec<Value> = candidates
        .iter()
        .enumerate()
        .map(|(place, &time)| {
            let (before, after) = clocks.iter().fold(
                (Value::NEG_INFINITY, Value::INFINITY),
                |(before, after), &(every, first)| {
                    let last = first + ((time - first) / every).floor() * every;
                    (before.max(last), after.min(last + every))
                },
            );
            let share = 0.25 + 0.5 * ((place + 1) as Value * SECTION).fract();
            before + share * (after - before)
        })
        .filter(|&time| time > window.0 && time < window.1)
        .collect();
    moved.sort_by(Value::total_cmp);
    moved.dedup();
    if moved.is_empty() { candidates } else { moved }
}

/// The last whole multiple of the period at or before `end`, as the double
/// nearest the exact multiple. It is formed by dividing by the frequency, not
/// multiplying by the period, so it is the instant a source's repetition
/// lands on; `n * period` can fall an ulp short of it and leave a step of one
/// ulp.
pub(super) fn phase_zero_before(end: Value, period: Value) -> Value {
    (end / period).floor() / period.recip()
}

/// The nominal mesh over `(t0, t0 + period]`.
///
/// `accepted` are a run's accepted times, which must reach `t0 + period`;
/// those in the window are kept except the instants in `excluded` (the points
/// beside the run's state-dependent events). The window's end and the period
/// boundary inside the window are always points of the mesh.
pub(super) fn nominal_mesh(
    accepted: &[Value],
    t0: Value,
    period: Value,
    excluded: &[Value],
) -> Vec<Value> {
    let end = t0 + period;
    let spacing_floor = period * 1.0e-9;
    let kept = |time: Value| {
        excluded
            .iter()
            .all(|&event| (event - time).abs() > spacing_floor)
    };
    let mut mesh: Vec<Value> = accepted
        .iter()
        .copied()
        .filter(|&time| time > t0 && time < end && kept(time))
        .collect();
    // An accepted instant within the floor of the boundary is the boundary
    // as the circuit's own sources reach it.
    let multiple = phase_zero_before(end, period);
    let phase_zero = mesh
        .iter()
        .copied()
        .filter(|time| (time - multiple).abs() <= spacing_floor)
        .min_by(|a, b| (a - multiple).abs().total_cmp(&(b - multiple).abs()))
        .unwrap_or(multiple);
    if phase_zero > t0 && phase_zero < end {
        mesh.push(phase_zero);
    }
    mesh.push(end);
    mesh.sort_by(Value::total_cmp);
    let mut thinned: Vec<Value> = Vec::with_capacity(mesh.len());
    let mut previous = t0;
    for time in mesh {
        if time - previous <= spacing_floor {
            // The window's end and the period boundary are kept over a
            // point that sits on top of them.
            if (time == end || time == phase_zero)
                && let Some(last) = thinned.last_mut()
                && *last - t0 > spacing_floor
            {
                *last = time;
                previous = time;
            }
            continue;
        }
        thinned.push(time);
        previous = time;
    }
    if thinned.last() != Some(&end) {
        thinned.push(end);
    }
    thinned
}

/// `mesh` moved by `shift` seconds.
pub(super) fn shifted(mesh: &[Value], shift: Value) -> Vec<Value> {
    mesh.iter().map(|time| time + shift).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nominal_mesh_keeps_the_window_and_lands_on_phase_zero() {
        let accepted = [1.0, 1.25, 1.6, 1.75, 2.0 + 1.0e-12, 2.25, 2.5, 2.75];
        let mesh = nominal_mesh(&accepted, 1.6, 1.0, &[2.25]);
        assert_eq!(mesh, vec![1.75, 2.0 + 1.0e-12, 2.5, 2.6]);
        let mesh = nominal_mesh(&[1.6, 1.75, 2.25, 2.75], 1.6, 1.0, &[]);
        assert_eq!(mesh, vec![1.75, 2.0, 2.25, 2.6]);
    }

    #[test]
    fn the_quietest_candidate_is_the_one_farthest_from_every_event() {
        let probe = |time| Probe::quiet(time);
        let (a, b, c) = (probe(0.1), probe(0.5), probe(0.9));
        let candidates = [(0.1, &a), (0.5, &b), (0.9, &c)];
        let event = ObservedEvent {
            time: 0.0,
            before: 0.0,
            quantity: 3,
            value: 1,
            state_dependent: false,
            slope: None,
        };
        let choice = choose(&candidates, std::slice::from_ref(&event), 1.0, 1e-3).expect("quiet");
        assert_eq!(choice.candidate, 1);
        let busy = choose(
            &candidates[..1],
            &[ObservedEvent { time: 0.1, ..event }],
            1.0,
            1e-3,
        );
        assert!(matches!(busy, Err(NoQuietBoundary::Busy(3))));
    }

    #[test]
    fn candidates_nearer_than_their_events_were_found_tie_to_the_earliest() {
        // Changes at a quarter and three quarters of the period: the
        // candidates at 0 and 0.5 are equally far from them but for the 1e-6
        // the later change was found late by.
        let (a, b) = (Probe::quiet(0.0), Probe::quiet(0.5));
        let candidates = [(0.0, &a), (0.5, &b)];
        let changes = |found_in: Value| {
            [0.25, 0.75 + 1.0e-6].map(|time| ObservedEvent {
                time,
                before: time - found_in,
                quantity: 0,
                value: 1,
                state_dependent: true,
                slope: None,
            })
        };
        let choice = choose(&candidates, &changes(1.0e-3), 1.0, 1e-9).expect("quiet");
        assert_eq!(choice.candidate, 0);
        let choice = choose(&candidates, &changes(1.0e-9), 1.0, 1e-9).expect("quiet");
        assert_eq!(choice.candidate, 1);
    }
}
