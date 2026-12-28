use super::*;

fn within(limit: f64) -> impl Fn(f64) -> f64 {
    move |_| limit
}

/// The nearest value to `y` that the waveform takes within `skew` of `at`, by
/// looking through every one of its segments.
fn nearest((x, y): (&[f64], &[f64]), at: f64, value: f64, skew: f64) -> Option<f64> {
    let mut best: Option<f64> = None;
    for index in 0..x.len() - 1 {
        let from = (at - skew).max(x[index]);
        let to = (at + skew).min(x[index + 1]);
        if from > to {
            continue;
        }
        let read = |at: f64| {
            y[index] + (y[index + 1] - y[index]) * ((at - x[index]) / (x[index + 1] - x[index]))
        };
        let (low, high) = (read(from).min(read(to)), read(from).max(read(to)));
        let apart = (low - value).max(value - high).max(0.0);
        best = Some(best.map_or(apart, |held: f64| held.min(apart)));
    }
    best
}

/// A waveform of uneven steps whose values wander.
fn wandering(seed: u64, samples: usize) -> (Vec<f64>, Vec<f64>) {
    let mut state = seed;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as f64 / (1_u64 << 31) as f64
    };
    let mut at = 0.0;
    (0..samples)
        .map(|_| {
            at += 0.05 + next();
            (at, 4.0 * next() - 2.0)
        })
        .unzip()
}

/// The answer is the one a look through every segment for every sample gives,
/// with and without a skew and a window.
#[test]
fn an_envelope_agrees_with_a_search_of_every_segment() {
    for seed in 1..40_u64 {
        let (bx, by) = wandering(seed, 40);
        let (cx, cy) = wandering(seed + 1000, 55);
        for (skew, window) in [
            (0.0, None),
            (0.4, None),
            (3.0, None),
            (0.0, Some((4.0, 12.5))),
            (1.1, Some((4.0, 12.5))),
        ] {
            let rule = EnvelopeRule {
                skew,
                window,
                degrees: false,
            };
            let (candidate, baseline) = (Curve::new(&cx, &cy), Curve::new(&bx, &by));
            let found = envelope(candidate, baseline, rule, within(0.7)).expect("compared");

            let mut largest = 0.0_f64;
            let mut covered = true;
            for ((x, y), other) in [((&bx, &by), (&cx, &cy)), ((&cx, &cy), (&bx, &by))] {
                let mut samples = x
                    .iter()
                    .copied()
                    .zip(y.iter().copied())
                    .filter(|(x, _)| window.is_none_or(|(start, end)| *x > start && *x < end))
                    .collect::<Vec<_>>();
                if let Some((start, end)) = window {
                    for at in [start, end] {
                        samples.push((at, value_at(Curve::new(x, y), at, false).unwrap()));
                    }
                }
                for (x, y) in samples {
                    match nearest((other.0, other.1), x, y, skew) {
                        Some(apart) => largest = largest.max(apart),
                        None => covered = false,
                    }
                }
            }
            let at = found.largest.expect("they overlap");
            assert!(
                (at.difference - largest).abs() < 1e-9,
                "seed {seed}, skew {skew}: {} against {largest}",
                at.difference
            );
            assert_eq!(found.covered, covered);
            assert_eq!(found.outside.is_some(), largest > 0.7);
        }
    }
}

/// A small error early on does not hide a large one later, and the place is
/// that of the largest.
#[test]
fn the_largest_difference_is_not_the_first_past_the_tolerance() {
    let x = [0.0, 1.0, 2.0, 3.0, 4.0];
    let reference = [0.0; 5];
    let current = [0.0, 1.1e-3, 0.0, 2.0, 0.0];
    let found = envelope(
        Curve::new(&x, &current),
        Curve::new(&x, &reference),
        EnvelopeRule::default(),
        within(1.0e-3),
    )
    .expect("compared");
    let largest = found.largest.expect("a difference");
    assert_eq!((largest.x, largest.difference), (3.0, 2.0));
    assert_eq!(found.outside, Some(largest));
    assert!(found.covered);
}

/// Two waveforms of different length are compared where both have values, and
/// the answer says that one does not reach the other's end.
#[test]
fn a_waveform_that_ends_early_is_compared_as_far_as_it_goes() {
    let long = [0.0, 1.0, 2.0, 3.0];
    let found = envelope(
        Curve::new(&long[..3], &[0.0, 0.5, 0.0]),
        Curve::new(&long, &[0.0; 4]),
        EnvelopeRule::default(),
        within(1.0),
    )
    .expect("compared");
    assert_eq!(found.largest.map(|at| at.difference), Some(0.5));
    assert!(!found.covered);
    assert_eq!(found.outside, None);
    assert!(
        envelope(
            Curve::new(&long[..3], &[0.0; 3]),
            Curve::new(&long, &[0.0; 4]),
            EnvelopeRule {
                window: Some((0.5, 2.5)),
                ..EnvelopeRule::default()
            },
            within(1.0),
        )
        .is_err()
    );
}

/// A phase that crosses 180 degrees at another place is as far off as it is
/// turned, not a whole turn, with a skew and without.
#[test]
fn a_phase_is_compared_the_short_way_round() {
    let x = [1.0, 2.0, 3.0];
    let reference = [170.0, 179.95, -170.0];
    let current = [170.0, -179.95, -170.0];
    for skew in [0.0, 0.01] {
        let found = envelope(
            Curve::new(&x, &current),
            Curve::new(&x, &reference),
            EnvelopeRule {
                skew,
                degrees: true,
                ..EnvelopeRule::default()
            },
            within(1.0),
        )
        .expect("compared");
        let largest = found.largest.expect("a difference").difference;
        assert!(largest <= 0.1 + 1e-9, "{largest}");
        assert_eq!(found.outside, None);
    }
}
