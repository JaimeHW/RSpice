//! Rows, cells and points: each test checks the rows against the judge.

use super::*;
use crate::provenance::{AnalysisResultSweptAxis, AnalysisResultSweptValue};
use crate::specification::SpecificationWaiver;
use crate::verification::{Acceptance, CellStatus, LimitsSinceRun, PointAxis, StatusCounts};

fn cell_statuses(sheet: &Sheet, row: usize) -> Vec<CellStatus> {
    sheet.rows[row]
        .cells
        .iter()
        .map(|cell| cell.status)
        .collect()
}

/// The fixture the corner views once gave four different answers for: the
/// sheet's rows are the judge's, and the near ones are near.
#[test]
fn the_corner_fixture_reads_as_the_judge_reads_it() {
    let specifications = corner_limits();
    let policy = SpecificationPolicy::default();
    let run = history(vec![corners()]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let statuses = sheet.rows.iter().map(|row| row.status).collect::<Vec<_>>();
    assert_eq!(
        statuses,
        [
            Some(RowStatus::Fail),
            Some(RowStatus::Pass),
            Some(RowStatus::Near),
            Some(RowStatus::Near),
        ]
    );
    // One point per corner, headed by the coordinates that vary.
    assert_eq!(sheet.points.len(), CORNERS.len());
    assert_eq!(
        sheet.axes,
        [
            PointAxis::Sections,
            PointAxis::Supply,
            PointAxis::Temperature
        ]
    );
    assert_eq!(sheet.points[1].label, "SS 1.62 V 125 \u{00b0}C");
    assert_eq!(sheet.points[2].label, "SS 1.62 V \u{2212}40 \u{00b0}C");
    assert_eq!(sheet.points[1].sections.as_deref(), Some("SS"));
    // Gain fails at SS hot and nowhere else; that is its worst point.
    use CellStatus::{Near, Pass};
    assert_eq!(
        cell_statuses(&sheet, 0),
        [Pass, CellStatus::Fail, Pass, Pass, Pass, Pass, Pass]
    );
    assert_eq!(
        sheet.rows[0].worst.as_ref().and_then(|worst| worst.point),
        Some(1)
    );
    assert_eq!(
        cell_statuses(&sheet, 2),
        [Pass, Pass, Pass, Near, Pass, Pass, Pass]
    );
    assert_eq!(
        cell_statuses(&sheet, 3),
        [Pass, Pass, Pass, Near, Pass, Pass, Pass]
    );
    assert_eq!(
        sheet.summary.counts,
        StatusCounts {
            pass: 1,
            near: 2,
            fail: 1,
            ..StatusCounts::default()
        }
    );
    assert_eq!(
        sheet.summary.acceptance,
        Some(Acceptance {
            blocked: true,
            blocking: vec![0],
        })
    );
    assert_eq!(sheet.summary.limits, LimitsSinceRun::NotSealed);
}

#[test]
fn the_nominal_point_heads_the_sheet() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        measured(
            AnalysisType::Ac,
            Some(at("SS", 1.62, 125.0, false)),
            &[("gain", 39.0)],
        ),
        measured(
            AnalysisType::Ac,
            Some(at("TT", 1.8, 27.0, true)),
            &[("gain", 44.0)],
        ),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert!(sheet.points[0].nominal);
    assert_eq!(sheet.points[0].sections.as_deref(), Some("TT"));
    let row = &sheet.rows[0];
    let nominal = row.nominal.as_ref().expect("a nominal point");
    assert_eq!(nominal.value, Some(44.0));
    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Fail]
    );
    assert_eq!(row.worst.as_ref().and_then(|worst| worst.point), Some(1));
}

/// An AC and a transient solved at one point are one column, and the cell
/// states the worse of their values. The point answered once.
#[test]
fn analyses_solved_at_one_point_share_its_column() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let typical = at("TT", 1.8, 27.0, true);
    let run = history(vec![
        measured(AnalysisType::Ac, Some(typical.clone()), &[("gain", 44.0)]),
        measured(
            AnalysisType::Transient,
            Some(typical),
            &[("gain", 43.0), ("slew", 5.0)],
        ),
        measured(
            AnalysisType::Ac,
            Some(at("SS", 1.62, 125.0, false)),
            &[("gain", 45.0)],
        ),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(sheet.points.len(), 2);
    let cell = &sheet.rows[0].cells[0];
    assert_eq!(cell.evidence_count, 1);
    assert_eq!(cell.value, Some(43.0));
    let verdict = sheet.rows[0].verdict.as_ref().expect("a judged row");
    assert_eq!(verdict.evidence_count(), 2, "two points answered");
    assert_eq!(sheet.rows[0].cells[1].evidence_count, 1);
}

/// Each coordinate of a deck sweep is a point even without a PVT record.
#[test]
fn deck_steps_share_a_column_only_at_the_same_coordinates() {
    use crate::provenance::{AnalysisResultFamilyMember, AnalysisResultStepCoordinate};

    let step = |index, resistance, kind, value| {
        let member = AnalysisResultFamilyMember::StepPoint {
            index,
            coordinate: vec![
                AnalysisResultStepCoordinate {
                    name: "temp".into(),
                    value: 125.0,
                    unit: "°C".into(),
                },
                AnalysisResultStepCoordinate {
                    name: "r".into(),
                    value: resistance,
                    unit: String::new(),
                },
            ],
        };
        measured(kind, None, &[("gain", value)])
            .with_provenance(provenance(None).with_family_member(Some(member)).unwrap())
    };
    let run = history(vec![
        step(0, 1000.0, AnalysisType::Ac, 44.0),
        step(0, 1000.0, AnalysisType::Transient, 43.0),
        step(1, 2000.0, AnalysisType::Ac, 39.0),
    ]);
    let specs = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let sheet = build(&specs, &policy, &run, None);
    assert_rows_agree(&sheet, &specs, &policy, &run);
    assert_eq!(sheet.points.len(), 2);
    assert_eq!(sheet.points[0].temperature_celsius, Some(125.0));
    assert_eq!(sheet.points[0].label, "r = 1k");
    assert_eq!(sheet.points[1].label, "r = 2k");
    assert_eq!(sheet.rows[0].cells[0].value, Some(43.0));
    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Fail]
    );
    assert_eq!(sheet.rows[0].verdict.as_ref().unwrap().evidence_count(), 2);
}

/// A run set that swept a design variable gives one column per value,
/// though every value ran at the same corner.
#[test]
fn a_run_set_sweep_gives_a_point_per_value() {
    let swept = |value: &str| {
        at("TT", 1.8, 27.0, false)
            .with_swept_values(vec![AnalysisResultSweptValue {
                axis: AnalysisResultSweptAxis::Parameter,
                name: "CLOAD".to_owned(),
                value: value.to_owned(),
            }])
            .expect("a valid swept value")
    };
    let specifications = vec![limit("pm", Some(45.0), None, "deg")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        measured(AnalysisType::Ac, Some(swept("2p")), &[("pm", 61.0)]),
        measured(AnalysisType::Ac, Some(swept("20p")), &[("pm", 44.0)]),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(
        sheet.axes,
        [PointAxis::Swept {
            axis: AnalysisResultSweptAxis::Parameter,
            name: "CLOAD".to_owned(),
        }]
    );
    let labels = sheet
        .points
        .iter()
        .map(|point| point.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["CLOAD = 2p", "CLOAD = 20p"]);
    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Fail]
    );
}

/// A point a named corner made is headed by its corner, the first axis, and
/// named by it; its coordinates stay in its detail.
#[test]
fn a_named_corner_heads_and_names_its_point() {
    let named = at("SS", 1.62, 125.0, false)
        .with_corner(Some("SS_hot".to_owned()))
        .expect("a valid corner name");
    let specifications = vec![limit("pm", Some(45.0), None, "deg")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        measured(
            AnalysisType::Ac,
            Some(at("TT", 1.8, 27.0, true)),
            &[("pm", 61.0)],
        ),
        measured(AnalysisType::Ac, Some(named), &[("pm", 44.0)]),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(
        sheet.axes,
        [
            PointAxis::Corner,
            PointAxis::Sections,
            PointAxis::Supply,
            PointAxis::Temperature
        ]
    );
    assert_eq!(sheet.points[0].label, "TT 1.8 V 27 \u{00b0}C");
    assert_eq!(sheet.points[1].label, "SS_hot");
    assert_eq!(sheet.points[1].corner.as_deref(), Some("SS_hot"));
    assert_eq!(
        sheet.points[1].detail,
        "SS_hot \u{b7} SS \u{b7} 1.62 V \u{b7} 125 \u{00b0}C"
    );
    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Fail]
    );
}

/// A point whose record says which file each section came from is headed
/// by a column for each file whose sections vary, named by the file, and
/// never by the sections of every file run together.
#[test]
fn sections_read_file_by_file_head_a_column_per_file_that_varies() {
    let read = |foundry: &[&str], vendor: &str, nominal: bool, corner: &str| {
        let names = |sections: &[&str]| {
            sections
                .iter()
                .map(|section| (*section).to_owned())
                .collect::<Vec<_>>()
        };
        let sections = rspice_vocabulary::product::ModelSections::chosen()
            .with("foundry.lib", &names(foundry))
            .with("vendor.lib", &names(&[vendor]))
            .with("passives.lib", &names(&["typ"]));
        at("", 1.8, 27.0, nominal)
            .reading(sections)
            .with_corner(Some(corner.to_owned()))
            .expect("a valid corner name")
    };
    let specifications = vec![limit("pm", Some(45.0), None, "deg")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        measured(
            AnalysisType::Ac,
            Some(read(&["typical", "diode_typical"], "typ", true, "nominal")),
            &[("pm", 61.0)],
        ),
        measured(
            AnalysisType::Ac,
            Some(read(&["ff", "diode_ff"], "fast", false, "fast")),
            &[("pm", 52.0)],
        ),
        measured(
            AnalysisType::Ac,
            Some(read(&["fs", "diode_typical"], "typ", false, "fast_slow")),
            &[("pm", 47.0)],
        ),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    // The passives' file reads one section throughout, so it heads nothing.
    let file = |name: &str| PointAxis::File {
        file: name.to_owned(),
    };
    assert_eq!(
        sheet.axes,
        [PointAxis::Corner, file("foundry.lib"), file("vendor.lib")]
    );
    assert_eq!(
        sheet.points[0].file_sections("foundry.lib").as_deref(),
        Some("typical + diode_typical")
    );
    assert_eq!(
        sheet.points[1].file_sections("VENDOR.lib").as_deref(),
        Some("fast")
    );
    assert_eq!(sheet.points[2].label, "fast_slow");
    assert_eq!(
        sheet.points[2].sections.as_deref(),
        Some("fs + diode_typical, typ, typ")
    );
}

/// A sweep solved inside one analysis gives its members as points: a
/// temperature sweep, a temperature each.
#[test]
fn a_sweep_family_gives_its_members_as_points() {
    let members = [(0, 25.0, 12.0), (1, 75.0, 7.25), (2, 125.0, 11.0)]
        .into_iter()
        .map(|(index, celsius, gain)| {
            member(
                FamilyMemberId::SweepPoint {
                    index,
                    value: celsius,
                },
                &[("gain", Some(gain))],
            )
        })
        .collect();
    let sweep = AnalysisResult::new(1, AnalysisType::Parametric, "Parametric", 0.0)
        .with_family_metadata(AnalysisResultFamilyMetadata::Parametric {
            target: "TEMP".to_owned(),
            sweep_values: vec![25.0, 75.0, 125.0],
            failed_points: Vec::new(),
            member_measurements: members,
        })
        .with_provenance(provenance(None));
    let specifications = vec![limit("gain", Some(10.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![sweep]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(sheet.axes, [PointAxis::Temperature]);
    let temperatures = sheet
        .points
        .iter()
        .map(|point| point.temperature_celsius)
        .collect::<Vec<_>>();
    assert_eq!(temperatures, [Some(25.0), Some(75.0), Some(125.0)]);
    assert_eq!(sheet.points[1].label, "75 \u{00b0}C");
    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Fail, CellStatus::Pass]
    );
    assert_eq!(
        sheet.rows[0].worst.as_ref().and_then(|worst| worst.point),
        Some(1)
    );
}

/// A point the specification's scope leaves out is excluded from it, and a
/// value there that would break the limit fails nothing.
#[test]
fn a_point_outside_the_scope_is_excluded_never_failed() {
    let mut nominal_only = entry("gain", Some(40.0), None, "dB");
    nominal_only.scope = SpecPointScope::Nominal;
    let specifications = vec![PreparedSpecification::new(nominal_only).expect("a valid limit")];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        measured(
            AnalysisType::Ac,
            Some(at("TT", 1.8, 27.0, true)),
            &[("gain", 44.0)],
        ),
        measured(
            AnalysisType::Ac,
            Some(at("SS", 1.62, 125.0, false)),
            &[("gain", 30.0)],
        ),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Excluded]
    );
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Pass));
}

/// A single run is solved at the test's own conditions, so it answers a
/// limit on the nominal point; a run whose corners leave that point out does
/// not.
#[test]
fn a_limit_on_the_nominal_point_is_judged_in_a_run_of_one_point() {
    let mut nominal_only = entry("vout", Some(0.3), None, "V");
    nominal_only.scope = SpecPointScope::Nominal;
    let specifications = vec![PreparedSpecification::new(nominal_only).expect("a valid limit")];
    let policy = SpecificationPolicy::default();
    let judged = |point: Option<AnalysisResultPvtPoint>| {
        let run = history(vec![measured(
            AnalysisType::DcOp,
            point,
            &[("vout", 0.7746)],
        )]);
        let sheet = build(&specifications, &policy, &run, None);
        assert_rows_agree(&sheet, &specifications, &policy, &run);
        (cell_statuses(&sheet, 0), sheet.rows[0].status)
    };
    assert_eq!(
        judged(None),
        (vec![CellStatus::Pass], Some(RowStatus::Pass))
    );
    assert_eq!(
        judged(Some(at("TT", 1.8, 27.0, true))),
        (vec![CellStatus::Pass], Some(RowStatus::Pass))
    );
    let (cells, row) = judged(Some(at("SS", 1.62, 125.0, false)));
    assert_eq!(cells, [CellStatus::Excluded]);
    assert_ne!(row, Some(RowStatus::Pass));

    // A point of the deck's own `.STEP` names no point of the run set either,
    // and is not the nominal one.
    let step = crate::provenance::AnalysisResultFamilyMember::StepPoint {
        index: 0,
        coordinate: vec![crate::provenance::AnalysisResultStepCoordinate {
            name: "r".into(),
            value: 1000.0,
            unit: String::new(),
        }],
    };
    let run = history(vec![
        measured(AnalysisType::DcOp, None, &[("vout", 0.7746)])
            .with_provenance(provenance(None).with_family_member(Some(step)).unwrap()),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_eq!(cell_statuses(&sheet, 0), [CellStatus::Excluded]);
}

#[test]
fn a_guard_band_turns_a_narrow_pass_into_a_fail() {
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        governed(&gain, |definition| definition.guard_band = Some(1.0)),
    ];
    let policy = SpecificationPolicy::default();
    let run = history(vec![measured(
        AnalysisType::Ac,
        Some(at("TT", 1.8, 27.0, true)),
        &[("gain", 40.5)],
    )]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(sheet.rows[0].status, Some(RowStatus::Near));
    assert_eq!(sheet.rows[1].status, Some(RowStatus::Fail));
    assert_eq!(sheet.rows[1].bounds_in_force(), (Some(41.0), None));
    assert_eq!(sheet.rows[1].signed_margin(40.5), Some(-0.5));
    assert_eq!(cell_statuses(&sheet, 1), [CellStatus::Fail]);
    assert_eq!(
        sheet
            .summary
            .acceptance
            .as_ref()
            .map(|acceptance| acceptance.blocking.clone()),
        Some(vec![1])
    );
}

/// Near is near the limit in force: 42.5 dB is well clear of 40 dB and a
/// hair over the 42 dB its guard band leaves.
#[test]
fn a_value_is_near_the_limit_its_guard_band_leaves() {
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        governed(&gain, |definition| definition.guard_band = Some(2.0)),
    ];
    let run = history(vec![measured(
        AnalysisType::Ac,
        Some(at("TT", 1.8, 27.0, true)),
        &[("gain", 42.5)],
    )]);
    let sheet = build(&specifications, &SpecificationPolicy::default(), &run, None);
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Pass));
    assert_eq!(cell_statuses(&sheet, 0), [CellStatus::Pass]);
    assert_eq!(sheet.rows[1].status, Some(RowStatus::Near));
    assert_eq!(cell_statuses(&sheet, 1), [CellStatus::Near]);
}

#[test]
fn a_failed_measurement_is_an_error() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let failed = AnalysisResult::new(1, AnalysisType::Ac, "Ac", 0.0)
        .with_measurements(vec![rspice_core::MeasureResult::failed(
            "gain",
            "no unity-gain crossing",
        )])
        .with_provenance(provenance(Some(at("SS", 1.62, 125.0, false))));
    let run = history(vec![
        measured(
            AnalysisType::Ac,
            Some(at("TT", 1.8, 27.0, true)),
            &[("gain", 44.0)],
        ),
        failed,
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(
        cell_statuses(&sheet, 0),
        [CellStatus::Pass, CellStatus::Error]
    );
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Error));
}

/// An operating point states its temperature and the analyses beside it state
/// no conditions, and all were solved under the test's own: one point.
#[test]
fn an_operating_point_and_the_analyses_beside_it_are_one_point() {
    let specifications = vec![
        limit("gain", Some(40.0), None, "dB"),
        limit("idd", None, Some(1.2e-3), "A"),
    ];
    let policy = SpecificationPolicy::default();
    let own = AnalysisResultPvtPoint::new("", None, 27.0, None, true).expect("a point");
    let run = history(vec![
        measured(AnalysisType::Ac, None, &[("gain", 44.0)]),
        measured(AnalysisType::DcOp, Some(own), &[("idd", 1.0e-3)]),
        measured(AnalysisType::Transient, None, &[]),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);
    assert_eq!(sheet.points.len(), 1);
    assert_eq!(sheet.points[0].temperature_celsius, Some(27.0));
    assert_eq!(cell_statuses(&sheet, 0), [CellStatus::Pass]);
    assert_eq!(cell_statuses(&sheet, 1), [CellStatus::Pass]);
    assert_eq!(
        [0, 1, 2].map(|analysis| sheet.point_of_analysis(analysis)),
        [Some(0); 3]
    );

    // Solved at another temperature it is a point of its own.
    let hot = AnalysisResultPvtPoint::new("", None, 85.0, None, false).expect("a point");
    let run = history(vec![
        measured(AnalysisType::Ac, None, &[("gain", 44.0)]),
        measured(AnalysisType::DcOp, Some(hot), &[("idd", 1.0e-3)]),
    ]);
    assert_eq!(build(&specifications, &policy, &run, None).points.len(), 2);
}

/// A row names where its worst value was among several points. A run of one
/// point has nowhere else, and a drawn test has no deck to name.
#[test]
fn a_worst_value_is_placed_only_among_several_points() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let placed = |analyses| {
        let sheet = build(&specifications, &policy, &history(analyses), None);
        let worst = sheet.rows[0].worst.clone().expect("a worst value");
        sheet.worst_at(&worst)
    };
    let solved = |point, gain| measured(AnalysisType::Ac, point, &[("gain", gain)]);
    assert_eq!(placed(vec![solved(None, 44.0)]), None);
    let two = vec![
        solved(Some(at("TT", 1.8, 27.0, true)), 44.0),
        solved(Some(at("SS", 1.8, 27.0, false)), 41.0),
    ];
    assert_eq!(placed(two).as_deref(), Some("SS"));
}

/// A waived failure is stated as waived and does not block; another row's
/// failure still does, and the summary names that row.
#[test]
fn a_waived_failure_does_not_block_acceptance() {
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![
        governed(&gain, |definition| {
            definition.waiver = Some(SpecificationWaiver {
                reference: "WVR-7".to_owned(),
                owner: "Analog lead".to_owned(),
                rationale: "Accepted at the design review".to_owned(),
            });
        }),
        limit("pm", Some(45.0), None, "deg"),
    ];
    let policy = SpecificationPolicy::default();
    let run = history(vec![measured(
        AnalysisType::Ac,
        Some(at("TT", 1.8, 27.0, true)),
        &[("gain", 38.0), ("pm", 60.0)],
    )]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Waived));
    assert_eq!(
        sheet.summary.acceptance,
        Some(Acceptance {
            blocked: false,
            blocking: Vec::new(),
        })
    );

    let failing = history(vec![measured(
        AnalysisType::Ac,
        Some(at("TT", 1.8, 27.0, true)),
        &[("gain", 38.0), ("pm", 40.0)],
    )]);
    let sheet = build(&specifications, &policy, &failing, None);
    assert_rows_agree(&sheet, &specifications, &policy, &failing);
    assert_eq!(
        sheet.summary.acceptance,
        Some(Acceptance {
            blocked: true,
            blocking: vec![1],
        })
    );
    assert_eq!(sheet.summary.counts.waived, 1);
}

/// A requirement with no limit records its values and is not judged.
#[test]
fn a_tracked_requirement_has_no_verdict() {
    let specifications = vec![governed(&entry("idd", None, None, "A"), |_| {})];
    let policy = SpecificationPolicy::default();
    let run = history(vec![measured(
        AnalysisType::DcOp,
        Some(at("TT", 1.8, 27.0, true)),
        &[("idd", 0.8e-3)],
    )]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    let row = &sheet.rows[0];
    assert_eq!(row.status, Some(RowStatus::Tracked));
    assert_eq!(row.cells[0].value, Some(0.8e-3));
    assert_eq!(sheet.summary.counts.tracked, 1);
    assert_eq!(sheet.summary.counts.judged(), 0);
    assert_eq!(
        sheet
            .summary
            .acceptance
            .as_ref()
            .map(|acceptance| acceptance.blocked),
        Some(false)
    );
}

/// A requirement with no limit whose measurement failed reads as the error
/// it is, not as a tracked value.
#[test]
fn a_tracked_requirement_whose_measurement_failed_is_an_error() {
    let specifications = vec![governed(&entry("idd", None, None, "A"), |_| {})];
    let policy = SpecificationPolicy::default();
    let run = history(vec![
        AnalysisResult::new(1, AnalysisType::DcOp, "DcOp", 0.0)
            .with_measurements(vec![rspice_core::MeasureResult::failed(
                "idd",
                "the supply branch was not found",
            )])
            .with_provenance(provenance(Some(at("TT", 1.8, 27.0, true)))),
    ]);
    let sheet = build(&specifications, &policy, &run, None);
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert_eq!(cell_statuses(&sheet, 0), [CellStatus::Error]);
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Error));
    assert_eq!(sheet.summary.counts.error, 1);
    assert_eq!(sheet.summary.counts.tracked, 0);
}

/// Another plan's run shows its values and no verdict: its limits are not
/// this plan's to judge it by.
#[test]
fn a_foreign_plans_run_gives_values_and_no_verdict() {
    let specifications = vec![limit("gain", Some(40.0), None, "dB")];
    let policy = SpecificationPolicy::default();
    let run = sealed(
        SimulationPlanId::new(),
        &specifications,
        &policy,
        vec![
            measured(
                AnalysisType::Ac,
                Some(at("TT", 1.8, 27.0, true)),
                &[("gain", 39.0)],
            ),
            monte_carlo(None, 7, &[("gain", &[Some(41.0), Some(38.0)])]),
        ],
    );
    let sheet = build(
        &specifications,
        &policy,
        &run,
        Some(SimulationPlanId::new()),
    );
    assert_rows_agree(&sheet, &specifications, &policy, &run);

    assert!(!sheet.is_judged());
    assert!(sheet.refusal().is_some());
    let row = &sheet.rows[0];
    let nominal = row.nominal.as_ref().expect("a nominal point");
    assert_eq!(nominal.value, Some(39.0));
    assert_eq!(row.cells[0].value, Some(38.0), "its worst trial's");
    assert_eq!(row.cells[0].status, CellStatus::Pass, "no limit judges it");
    let statistics = row.statistics.as_ref().expect("the trials are shown");
    assert_eq!(statistics.samples(), [41.0, 38.0]);
    assert_eq!(statistics.yield_count, None);
    assert_eq!(sheet.summary.counts, StatusCounts::default());
    assert_eq!(sheet.summary.limits, LimitsSinceRun::NotSealed);
}

#[test]
fn limits_edited_since_the_run_are_detected() {
    let plan = SimulationPlanId::new();
    let gain = entry("gain", Some(40.0), None, "dB");
    let specifications = vec![governed(&gain, |_| {})];
    let policy = SpecificationPolicy::default();
    let run = sealed(
        plan,
        &specifications,
        &policy,
        vec![measured(
            AnalysisType::Ac,
            Some(at("TT", 1.8, 27.0, true)),
            &[("gain", 44.0)],
        )],
    );
    let sheet = build(&specifications, &policy, &run, Some(plan));
    assert_rows_agree(&sheet, &specifications, &policy, &run);
    assert_eq!(sheet.summary.limits, LimitsSinceRun::Unchanged);

    let mut raised = specifications[0]
        .definition()
        .expect("a governed requirement")
        .clone();
    raised.comparison = SpecificationComparison::Minimum { limit: 45.0 };
    let edited = vec![PreparedSpecification::from_definition(raised).expect("a valid requirement")];
    let sheet = build(&edited, &policy, &run, Some(plan));
    assert_rows_agree(&sheet, &edited, &policy, &run);
    assert_eq!(sheet.summary.limits, LimitsSinceRun::Edited);
    assert_eq!(
        sheet.rows[0].status,
        Some(RowStatus::Fail),
        "judged by the plan's limit"
    );

    let looser = SpecificationPolicy {
        missing_measurement: crate::specification::MissingMeasurementPolicy::ReportUnmapped,
        ..SpecificationPolicy::default()
    };
    let sheet = build(&specifications, &looser, &run, Some(plan));
    assert_eq!(
        sheet.summary.limits,
        LimitsSinceRun::Edited,
        "a policy edit"
    );
}
