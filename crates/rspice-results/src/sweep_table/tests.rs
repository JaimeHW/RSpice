//! A family read as rows of swept quantities and measured values, on
//! families whose every value is known exactly.

use super::*;
use crate::analysis_type::AnalysisType;
use crate::provenance::{
    AnalysisResultProvenance, AnalysisResultSourceDomain, AnalysisResultStepCoordinate,
};
use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};

/// The gain of a divider whose lower leg is 1 kΩ and upper leg `r`.
fn divider_gain(r: f64) -> f64 {
    1e3 / (r + 1e3)
}

fn measured(name: &str, value: f64) -> rspice_core::MeasureResult {
    rspice_core::MeasureResult {
        name: name.to_owned(),
        value: Some(value),
        raw_value: Some(value),
        error: None,
        passed: true,
        expected: None,
        tolerance: None,
        failure_limit: None,
        failure_limit_exceeded: false,
        event_axis: None,
        units: None,
    }
}

/// One `.STEP` point of a transient: `V(out)` ramps from 0 to the divider's
/// gain over one second, and `.MEAS gain` states that gain.
fn step_point(index: usize, coordinate: &[(&str, f64, &str)], gain: f64) -> AnalysisResult {
    let member = AnalysisResultFamilyMember::StepPoint {
        index,
        coordinate: coordinate
            .iter()
            .map(|(name, value, unit)| AnalysisResultStepCoordinate {
                name: (*name).to_owned(),
                value: *value,
                unit: (*unit).to_owned(),
            })
            .collect(),
    };
    let provenance = AnalysisResultProvenance::new(
        AnalysisInstanceId::new(),
        ObjectRevision::INITIAL,
        ContentDigest::from_bytes([7; 32]),
        Vec::new(),
    )
    .unwrap()
    .with_family_member(Some(member.clone()))
    .unwrap();
    let time: Vec<f64> = (0..=100).map(|step| f64::from(step) / 100.0).collect();
    let out: Vec<f64> = time.iter().map(|t| gain * t).collect();
    AnalysisResult::new(
        index as u64,
        AnalysisType::Transient,
        member.titled("Transient"),
        0.0,
    )
    .with_waveforms(vec![RetainedWaveform::new("V(out)", time, out)])
    .with_measurements(vec![measured("gain", gain)])
    .with_provenance(provenance)
}

fn close(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("a value");
    assert!(
        (actual - expected).abs() <= 1e-12 * expected.abs().max(1.0),
        "{actual} != {expected}"
    );
}

#[test]
fn a_stepped_transient_reads_each_points_measurement_against_its_stepped_value() {
    // Declared out of order: the table reads in sweep order all the same.
    let family = vec![
        step_point(2, &[("r", 4e3, "")], divider_gain(4e3)),
        step_point(0, &[("r", 1e3, "")], divider_gain(1e3)),
        step_point(1, &[("r", 2e3, "")], divider_gain(2e3)),
    ];
    let table = sweep_table(&family, 0).expect("a stepped family is a sweep");
    assert_eq!(table.rows, ["r=1k", "r=2k", "r=4k"]);
    assert_eq!(table.analyses, [1, 2, 0]);
    assert_eq!(table.axes.len(), 1);
    assert_eq!(table.axes[0].name, "r");
    let gain = table.output("gain").expect("the deck's .MEAS");
    assert_eq!(gain.kind, OutputKind::Measurement);
    for (value, r) in gain.values.iter().zip([1e3, 2e3, 4e3]) {
        close(*value, divider_gain(r));
    }
    // A retained signal reads at the end of each record, or at a time the
    // reader names, on each member's own samples.
    let end = signal_values(&family, &table, "V(out)", None);
    let half = signal_values(&family, &table, "V(out)", Some(0.5));
    for ((end, half), r) in end.iter().zip(&half).zip([1e3, 2e3, 4e3]) {
        close(*end, divider_gain(r));
        close(*half, divider_gain(r) / 2.0);
    }
    assert_eq!(table.signal_axis, Some(("time".to_owned(), "s".to_owned())));
    let curves = table.curves("r");
    assert_eq!(curves.len(), 1);
    assert_eq!(curves[0].label, "");
    assert_eq!(curves[0].rows, [0, 1, 2]);
}

/// Two swept quantities draw one curve per value of the one not on X, and
/// swapping which stands on X regroups the same rows.
#[test]
fn a_two_quantity_sweep_draws_a_curve_per_value_of_the_other_quantity() {
    let mut family = Vec::new();
    for (index, (r, c)) in [(1e3, 1e-12), (2e3, 1e-12), (1e3, 1e-11), (2e3, 1e-11)]
        .into_iter()
        .enumerate()
    {
        family.push(step_point(
            index,
            &[("r", r, ""), ("C1", c, "F")],
            divider_gain(r),
        ));
    }
    let table = sweep_table(&family, 3).expect("a two-quantity sweep");
    assert_eq!(
        table.rows,
        [
            "r=1k, C1=1pF",
            "r=2k, C1=1pF",
            "r=1k, C1=10pF",
            "r=2k, C1=10pF"
        ]
    );
    let by_r = table.curves("r");
    assert_eq!(
        by_r.iter()
            .map(|curve| (
                curve.label.as_str(),
                curve.rows.clone(),
                curve.levels.clone()
            ))
            .collect::<Vec<_>>(),
        [
            ("C1=1pF", vec![0, 1], vec![0]),
            ("C1=10pF", vec![2, 3], vec![1])
        ]
    );
    let by_c = table.curves("C1");
    assert_eq!(
        by_c.iter()
            .map(|curve| (curve.label.as_str(), curve.rows.clone()))
            .collect::<Vec<_>>(),
        [("r=1k", vec![0, 2]), ("r=2k", vec![1, 3])]
    );
}

/// An in-analysis `.STEP` family names its swept quantity from its target,
/// with the unit the swept thing names, and reads one sample per point.
#[test]
fn an_in_analysis_step_names_its_quantity_from_its_target() {
    assert_eq!(step_target_axis("PARAM rload"), ("rload".into(), "".into()));
    assert_eq!(step_target_axis("DEVICE R1"), ("R1".into(), "Ω".into()));
    assert_eq!(step_target_axis("DEVICE M1.w"), ("M1.w".into(), "".into()));
    assert_eq!(step_target_axis("TEMP"), ("temp".into(), "°C".into()));
    let values = vec![1e3, 2e3, 4e3];
    let gains: Vec<f64> = values.iter().map(|r| divider_gain(*r)).collect();
    let family = vec![
        AnalysisResult::new(1, AnalysisType::Parametric, "Sweep", 0.0)
            .with_waveforms(vec![RetainedWaveform::new(
                "V(out)",
                values.clone(),
                gains.clone(),
            )])
            .with_family_metadata(AnalysisResultFamilyMetadata::Parametric {
                target: "DEVICE R1".to_owned(),
                sweep_values: values,
                failed_points: Vec::new(),
                member_measurements: Vec::new(),
            }),
    ];
    let table = sweep_table(&family, 0).expect("an in-analysis sweep");
    assert_eq!(table.rows, ["R1=1kΩ", "R1=2kΩ", "R1=4kΩ"]);
    assert_eq!(table.analyses, [0, 0, 0]);
    assert_eq!(table.signal_axis, None);
    let out = table.output("V(out)").expect("the point's sample");
    assert_eq!(out.kind, OutputKind::Sample);
    for (value, gain) in out.values.iter().zip(&gains) {
        close(*value, *gain);
    }
}

/// A stepped operating point's points state each voltage they solved as a
/// measured value too: the table has one column for it, beside the values
/// that only the points measured.
#[test]
fn a_value_that_is_both_measured_and_drawn_is_one_output() {
    use crate::family_measurements::{
        FamilyMeasurementEvidence, FamilyMemberId, FamilyMemberMeasurements,
    };
    let evidence = |name: &str, value: f64| FamilyMeasurementEvidence {
        unit: None,
        name: name.to_owned(),
        value: Some(value),
        passed: true,
        error: None,
    };
    let values = vec![1e3, 2e3, 4e3];
    let gains: Vec<f64> = values.iter().map(|r| divider_gain(*r)).collect();
    let members = gains
        .iter()
        .zip(&values)
        .enumerate()
        .map(|(index, (gain, value))| {
            FamilyMemberMeasurements::new(
                FamilyMemberId::SweepPoint {
                    index,
                    value: *value,
                },
                vec![evidence("v(OUT)", *gain), evidence("loss", 1.0 - gain)],
            )
        })
        .collect();
    let family = vec![
        AnalysisResult::new(1, AnalysisType::Parametric, "Sweep", 0.0)
            .with_waveforms(vec![RetainedWaveform::new("V(out)", values.clone(), gains)])
            .with_family_metadata(AnalysisResultFamilyMetadata::Parametric {
                target: "DEVICE R1".to_owned(),
                sweep_values: values,
                failed_points: Vec::new(),
                member_measurements: members,
            }),
    ];
    let table = sweep_table(&family, 0).expect("an in-analysis sweep");
    let outputs: Vec<(&str, OutputKind)> = table
        .outputs
        .iter()
        .map(|output| (output.name.as_str(), output.kind))
        .collect();
    assert_eq!(
        outputs,
        [
            ("loss", OutputKind::Measurement),
            ("V(out)", OutputKind::Sample)
        ]
    );
}

/// A corner run names each row by what differs between corners: a run at
/// one temperature does not sweep the temperature.
#[test]
fn a_corner_run_keeps_only_the_quantities_that_differ() {
    let family = vec![
        AnalysisResult::new(1, AnalysisType::Corner, "Corners", 0.0)
            .with_waveforms(vec![RetainedWaveform::new(
                "V(out)",
                vec![27.0, 27.0, 27.0],
                vec![1.0, 1.1, 0.9],
            )])
            .with_family_metadata(AnalysisResultFamilyMetadata::Corner {
                x_values: vec![27.0, 27.0, 27.0],
                x_label: "Temperature".to_owned(),
                x_unit: "C".to_owned(),
                temperatures_c: vec![27.0, 27.0, 27.0],
                corner_labels: vec!["TT".into(), "FF".into(), "SS".into()],
                failed_corners: 0,
                member_measurements: Vec::new(),
            }),
    ];
    let table = sweep_table(&family, 0).expect("a corner run");
    assert_eq!(table.rows, ["TT", "FF", "SS"]);
    assert_eq!(
        table
            .axes
            .iter()
            .map(|axis| axis.name.as_str())
            .collect::<Vec<_>>(),
        ["corner"]
    );
    assert_eq!(table.numeric_axes().count(), 0);
}

/// A family that measured every point holds its members in its rows' order.
/// One that lost some names each by what it was solved at, and a corner that
/// two rows share, at two temperatures, names neither.
#[test]
fn a_member_keeps_its_row_where_the_family_lost_others() {
    use crate::family_measurements::FamilyMemberMeasurements;
    let swept =
        |values: &[f64], members: &[(usize, f64)]| AnalysisResultFamilyMetadata::Parametric {
            target: "DEVICE R1".to_owned(),
            sweep_values: values.to_vec(),
            failed_points: Vec::new(),
            member_measurements: members
                .iter()
                .map(|(index, value)| {
                    FamilyMemberMeasurements::new(
                        FamilyMemberId::SweepPoint {
                            index: *index,
                            value: *value,
                        },
                        Vec::new(),
                    )
                })
                .collect(),
        };
    let values = [1e3, 2e3, 4e3];
    let whole = swept(&values, &[(0, 1e3), (1, 2e3), (2, 4e3)]);
    assert_eq!(member_row(&whole, 2), Some(2));
    assert_eq!(member_row(&whole, 3), None);
    // The second point measured nothing.
    let lost = swept(&values, &[(0, 1e3), (2, 4e3)]);
    assert_eq!(member_row(&lost, 1), Some(2));
    // The members count the points asked for, the rows those kept.
    let counted = swept(&values, &[(3, 4e3)]);
    assert_eq!(member_row(&counted, 0), Some(2));

    let corners = AnalysisResultFamilyMetadata::Corner {
        x_values: vec![0.0, 1.0, 2.0],
        x_label: "Corner Index".to_owned(),
        x_unit: String::new(),
        temperatures_c: vec![27.0, 27.0, 125.0],
        corner_labels: vec!["TT".into(), "SS".into(), "SS".into()],
        failed_corners: 0,
        member_measurements: ["TT", "SS"]
            .iter()
            .map(|label| {
                FamilyMemberMeasurements::new(
                    FamilyMemberId::Corner {
                        index: 7,
                        label: (*label).to_owned(),
                    },
                    Vec::new(),
                )
            })
            .collect(),
    };
    assert_eq!(member_row(&corners, 0), Some(0));
    assert_eq!(member_row(&corners, 1), None);
}

/// A family of one authored analysis, one member at each point `points`
/// names: its sections, its temperature, the corner that made it and
/// whether it is the nominal point.
fn pvt_family(points: &[(&str, f64, Option<&str>, bool)]) -> Vec<AnalysisResult> {
    let authored = AnalysisInstanceId::new();
    points
        .iter()
        .enumerate()
        .map(|(index, (sections, temperature, corner, nominal))| {
            let point = AnalysisResultPvtPoint::new(*sections, None, *temperature, None, *nominal)
                .unwrap()
                .with_corner(corner.map(str::to_owned))
                .unwrap();
            let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
                AnalysisResultSourceDomain::SimulationPlan,
                AnalysisInstanceId::new(),
                authored,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([7; 32]),
                Vec::new(),
            )
            .unwrap()
            .with_pvt_point(Some(point));
            AnalysisResult::new(index as u64, AnalysisType::Ac, "AC", 0.0)
                .with_waveforms(vec![RetainedWaveform::new(
                    "V(out)",
                    vec![1.0, 10.0],
                    vec![1.0, 0.5],
                )])
                .with_provenance(provenance)
        })
        .collect()
}

/// A corner named for the section it reads is named once, and the nominal
/// point as Verify names it, never by an empty corner and a comma.
#[test]
fn a_named_corner_is_named_once_and_the_nominal_point_nominal() {
    let family = pvt_family(&[
        ("ff", 27.0, Some("ff"), false),
        ("ss", 27.0, Some("ss"), false),
        ("typical", 27.0, None, true),
    ]);
    let table = sweep_table(&family, 2).expect("a PVT family");
    assert_eq!(table.rows, ["ff", "ss", "Nominal"]);
}

/// A corner the run also steps over temperature names each of its points by
/// the temperature too, which is what tells them apart.
#[test]
fn a_corner_swept_over_temperature_names_each_temperature() {
    let family = pvt_family(&[
        ("ff", -40.0, Some("fast"), false),
        ("ff", 125.0, Some("fast"), false),
        ("typical", 27.0, None, true),
    ]);
    let table = sweep_table(&family, 2).expect("a PVT family");
    assert_eq!(
        table.rows,
        ["fast, temp=\u{2212}40 °C", "fast, temp=125 °C", "Nominal"]
    );
}

/// Points of one authored analysis solved at PVT corners read as one table:
/// the process and the temperature, each where it differs.
#[test]
fn a_pvt_family_reads_its_corners_and_temperatures() {
    let authored = AnalysisInstanceId::new();
    let points = [
        ("tt", 27.0),
        ("ff", -40.0),
        ("ss", 125.0),
        ("tt", -40.0),
        ("tt", 125.0),
    ];
    let family: Vec<AnalysisResult> = points
        .iter()
        .enumerate()
        .map(|(index, (process, temperature))| {
            let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
                AnalysisResultSourceDomain::SimulationPlan,
                AnalysisInstanceId::new(),
                authored,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([7; 32]),
                Vec::new(),
            )
            .unwrap()
            .with_pvt_point(Some(
                AnalysisResultPvtPoint::new(*process, None, *temperature, None, index == 0)
                    .unwrap(),
            ));
            AnalysisResult::new(index as u64, AnalysisType::Ac, "AC", 0.0)
                .with_waveforms(vec![RetainedWaveform::new(
                    "V(out)",
                    vec![1.0, 10.0],
                    vec![1.0, 0.5],
                )])
                .with_provenance(provenance)
        })
        .collect();
    let table = sweep_table(&family, 2).expect("a PVT family");
    assert_eq!(
        table.rows,
        [
            "tt, temp=27 °C",
            "ff, temp=\u{2212}40 °C",
            "ss, temp=125 °C",
            "tt, temp=\u{2212}40 °C",
            "tt, temp=125 °C"
        ]
    );
    assert_eq!(
        table
            .numeric_axes()
            .map(|axis| axis.name.as_str())
            .collect::<Vec<_>>(),
        ["temp"]
    );
    // Drawn against the temperature, the typical corner is one curve of
    // three points; the fast and slow corners are a point each.
    let curves = table.curves("temp");
    assert_eq!(
        curves
            .iter()
            .map(|curve| (curve.label.as_str(), curve.rows.clone()))
            .collect::<Vec<_>>(),
        [("tt", vec![3, 0, 4]), ("ff", vec![1]), ("ss", vec![2])]
    );
    assert_eq!(
        table.signal_axis,
        Some(("frequency".to_owned(), "Hz".to_owned()))
    );
}

/// `family` with the points `trials` marks drawn as Monte Carlo trials.
fn with_trials(family: Vec<AnalysisResult>, trials: &[Option<u64>]) -> Vec<AnalysisResult> {
    family
        .into_iter()
        .zip(trials)
        .map(|(analysis, trial)| {
            let provenance = analysis.provenance().expect("a run-set point").clone();
            let point = provenance.pvt_point().expect("a run-set point").clone();
            let drawn =
                trial.map(|number| crate::provenance::AnalysisResultTrial { number, seed: 7 });
            analysis.with_provenance(provenance.with_pvt_point(Some(point.with_trial(drawn))))
        })
        .collect()
}

/// The trials of a Monte Carlo run are a population, not a sweep: a plain run
/// has no table, and one over several corners lists the corners' own points.
#[test]
fn a_monte_carlo_run_lists_no_trial_as_a_point_of_a_sweep() {
    let plain = with_trials(
        pvt_family(&[
            ("tt", 27.0, None, true),
            ("tt", 27.0, Some("Trial 1"), false),
            ("tt", 27.0, Some("Trial 2"), false),
        ]),
        &[None, Some(1), Some(2)],
    );
    for index in 0..plain.len() {
        assert!(!has_sweep_table(&plain, index), "analysis {index}");
        assert!(sweep_table(&plain, index).is_none(), "analysis {index}");
    }
    assert!(!is_sweep_point(&plain[1]));

    let over_corners = with_trials(
        pvt_family(&[
            ("ff", 27.0, Some("ff"), false),
            ("ff", 27.0, Some("ff \u{b7} Trial 1"), false),
            ("ss", 27.0, Some("ss"), false),
            ("ss", 27.0, Some("ss \u{b7} Trial 1"), false),
        ]),
        &[None, Some(1), None, Some(1)],
    );
    let table = sweep_table(&over_corners, 0).expect("the corners are a sweep");
    assert_eq!(table.rows, ["ff", "ss"]);
    assert_eq!(table.analyses, [0, 2]);
    assert!(!has_sweep_table(&over_corners, 1));
}

/// Twenty thousand points are named, levelled and laid in curves by one pass
/// over them, each as a short family's are.
#[test]
fn a_family_of_many_points_is_named_in_one_pass() {
    const CORNERS: usize = 10_000;
    let corner = |row: usize| format!("corner {}", row / 2);
    let rows = 2 * CORNERS;
    let axes = vec![
        SweptAxis {
            name: CORNER_AXIS.to_owned(),
            unit: String::new(),
            values: (0..rows).map(|row| SweptValue::Text(corner(row))).collect(),
        },
        SweptAxis {
            name: "sections".to_owned(),
            unit: String::new(),
            values: (0..rows).map(|row| SweptValue::Text(corner(row))).collect(),
        },
        SweptAxis {
            name: "r".to_owned(),
            unit: String::new(),
            values: (0..rows)
                .map(|row| SweptValue::Number(if row.is_multiple_of(2) { 1.0 } else { 2.0 }))
                .collect(),
        },
    ];
    let names = point_names(&axes, rows);
    assert_eq!(names[0], "corner 0, r=1");
    assert_eq!(names[rows - 1], format!("corner {}, r=2", CORNERS - 1));
    let levels = axes[0].row_levels();
    assert_eq!((levels[0], levels[rows - 1]), (0, CORNERS - 1));
    let table = SweepTable {
        rows: names,
        analyses: (0..rows).collect(),
        axes,
        outputs: Vec::new(),
        signal_axis: None,
    };
    let curves = table.curves("r");
    assert_eq!(curves.len(), CORNERS);
    assert_eq!(curves[CORNERS - 1].rows, [rows - 2, rows - 1]);
    assert_eq!(curves[CORNERS - 1].levels, [CORNERS - 1, CORNERS - 1]);
}
