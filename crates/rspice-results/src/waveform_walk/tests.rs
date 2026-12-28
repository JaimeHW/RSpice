use super::*;

fn rows(candidate: Curve<'_>, baseline: Curve<'_>, rule: WalkRule) -> Vec<WalkRow> {
    let mut rows = Vec::new();
    walk(candidate, baseline, rule, |row| rows.push(row)).expect("the two overlap");
    rows
}

/// Two waveforms solved at different steps are read at every X either holds,
/// inside the stretch both cover.
#[test]
fn a_walk_stops_at_every_sample_of_both_inside_the_stretch_they_share() {
    let candidate = Curve::new(&[0.0, 1.0, 4.0], &[0.0, 1.0, 4.0]);
    let baseline = Curve::new(&[1.0, 2.0, 3.0, 5.0], &[1.0, 2.0, 3.5, 5.0]);
    let mut seen = Vec::new();
    let coverage = walk(candidate, baseline, WalkRule::default(), |row| {
        seen.push((row.x, row.candidate, row.baseline));
    })
    .unwrap();
    assert_eq!(
        seen,
        vec![
            (1.0, 1.0, 1.0),
            (2.0, 2.0, 2.0),
            (3.0, 3.0, 3.5),
            (4.0, 4.0, 4.25),
        ]
    );
    assert_eq!((coverage.first, coverage.last), (1.0, 4.0));
    assert_eq!(
        (coverage.candidate_rows, coverage.candidate_samples),
        (2, 3)
    );
    assert_eq!((coverage.baseline_rows, coverage.baseline_samples), (3, 4));
}

#[test]
fn waveforms_that_share_no_x_are_not_read() {
    let candidate = Curve::new(&[0.0, 1.0], &[0.0, 1.0]);
    let baseline = Curve::new(&[2.0, 3.0], &[0.0, 1.0]);
    let read = walk(candidate, baseline, WalkRule::default(), |_| {
        panic!("there is nothing to read")
    });
    assert_eq!(read, None);
    assert_eq!(
        walk(candidate, Curve::new(&[], &[]), WalkRule::default(), |_| {}),
        None
    );
}

/// A baseline that starts later is moved before it is read, and its rows are
/// stated on the candidate's axis.
#[test]
fn a_moved_baseline_is_read_on_the_candidates_axis() {
    let candidate = Curve::new(&[0.0, 1.0, 2.0], &[0.0, 1.0, 2.0]);
    let baseline = Curve::new(&[10.0, 10.5, 12.0], &[0.0, 0.5, 2.0]);
    let rule = WalkRule {
        baseline_shift: -10.0,
        ..WalkRule::default()
    };
    let read = rows(candidate, baseline, rule);
    let xs: Vec<f64> = read.iter().map(|row| row.x).collect();
    assert_eq!(xs, vec![0.0, 0.5, 1.0, 2.0]);
    assert!(read.iter().all(|row| row.difference() == 0.0), "{read:?}");
}

/// A response that is straight in log X stays straight between the points of
/// a decade sweep.
#[test]
fn a_decade_sweep_is_read_along_log_x() {
    let coarse = [1.0, 10.0, 100.0, 1000.0];
    let fine: Vec<f64> = (0..=12)
        .map(|step| 10f64.powf(f64::from(step) / 4.0))
        .collect();
    let decades = |x: &[f64]| x.iter().map(|x| -20.0 * x.log10()).collect::<Vec<_>>();
    let (coarse_y, fine_y) = (decades(&coarse), decades(&fine));
    let found = largest_difference(
        Curve::new(&fine, &fine_y),
        Curve::new(&coarse, &coarse_y),
        WalkRule::default(),
    )
    .unwrap();
    assert!(found.row.difference().abs() < 1.0e-12, "{found:?}");
}

/// Two phases a tenth of a degree apart stay a tenth apart where they pass
/// 180 degrees, at the samples and between them.
#[test]
fn phases_are_read_the_short_way_round() {
    let x: Vec<f64> = (0..=40).map(f64::from).collect();
    let wrapped = |offset: f64| {
        x.iter()
            .map(|x| short_way(170.0 + x + offset))
            .collect::<Vec<_>>()
    };
    let shifted: Vec<f64> = x.iter().map(|x| x + 0.25).collect();
    let shifted_y: Vec<f64> = shifted.iter().map(|x| short_way(170.0 + x + 0.1)).collect();
    let rule = WalkRule {
        degrees: is_degrees(Some("\u{b0}")),
        ..WalkRule::default()
    };
    for (candidate_x, candidate_y) in [(&x, wrapped(0.1)), (&shifted, shifted_y)] {
        let found = largest_difference(
            Curve::new(candidate_x, &candidate_y),
            Curve::new(&x, &wrapped(0.0)),
            rule,
        )
        .unwrap();
        assert!(
            (found.row.difference() - 0.1).abs() < 1.0e-9,
            "{found:?} on {candidate_x:?}"
        );
    }
    // Degrees Celsius are not an angle.
    assert!(!is_degrees(Some("\u{b0}C")));
}

#[test]
fn the_largest_difference_is_found_wherever_it_is() {
    let x: Vec<f64> = (0..=1000).map(|step| f64::from(step) * 1.0e-6).collect();
    let baseline = vec![1.0; x.len()];
    let mut candidate = baseline.clone();
    candidate[10] += 1.1e-3;
    candidate[700] -= 2.0;
    let found = largest_difference(
        Curve::new(&x, &candidate),
        Curve::new(&x, &baseline),
        WalkRule::default(),
    )
    .unwrap();
    assert_eq!(found.row.x, x[700]);
    assert_eq!(found.row.difference(), -2.0);
}

/// One X is read as the walk reads it, and nothing is made up past either
/// waveform's end.
#[test]
fn one_x_is_read_as_the_walk_reads_it() {
    let candidate = Curve::new(&[0.0, 1.0, 4.0], &[0.0, 1.0, 4.0]);
    let baseline = Curve::new(&[1.0, 2.0, 3.0, 5.0], &[1.0, 2.0, 3.5, 5.0]);
    let rule = WalkRule::default();
    for row in rows(candidate, baseline, rule) {
        assert_eq!(row_at(candidate, baseline, rule, row.x), Some(row));
    }
    let row = row_at(candidate, baseline, rule, 2.5).unwrap();
    assert_eq!((row.candidate, row.baseline), (2.5, 2.75));
    assert_eq!(row_at(candidate, baseline, rule, 0.5), None);
    assert_eq!(row_at(candidate, baseline, rule, 4.5), None);
}
