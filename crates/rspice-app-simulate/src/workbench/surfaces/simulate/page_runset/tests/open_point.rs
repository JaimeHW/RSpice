//! A row of the point table, opened in Results: the analysis of the run that
//! was solved at it, a row of a sweep one analysis holds, or why neither.

use rspice_results::provenance::{
    AnalysisResultPvtPoint, AnalysisResultSweptAxis, AnalysisResultSweptValue,
};
use rspice_vocabulary::product::ModelSections;

use super::super::open_point::point_target;
use super::*;
use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision, SimulationPlanId};
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisResultProvenance,
    AnalysisResultSourceDomain, AnalysisType, RetainedTrace, SimulationRun,
};
use crate::workbench::framework::requests::ShowFamilyValue;
use crate::workbench::surfaces::open_in_results::Target;

const NOT_SOLVED: &str = "The run shown did not solve this point.";

/// One analysis the task `authored` expanded to `point` produced.
fn solved_at(
    authored: AnalysisInstanceId,
    kind: AnalysisType,
    point: AnalysisResultPvtPoint,
) -> AnalysisResult {
    let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
        AnalysisResultSourceDomain::SimulationPlan,
        AnalysisInstanceId::new(),
        authored,
        ObjectRevision::INITIAL,
        ContentDigest::from_bytes([0x5a; 32]),
        Vec::new(),
    )
    .expect("valid provenance")
    .with_pvt_point(Some(point));
    AnalysisResult::new(1, kind, kind.short_label()).with_provenance(provenance)
}

/// Show a run of `analyses`, on its first.
fn show_run(harness: &mut FeatureHarness<SimulateFeature>, analyses: Vec<AnalysisResult>) {
    let mut run = SimulationRun::new(1);
    for analysis in analyses {
        run.add_analysis(analysis);
    }
    let simulation = &mut harness.model.simulation;
    simulation.retained.runs = vec![run].into();
    assert!(simulation.select_run(0));
}

/// Every row of the point table by its key, with the number each of its
/// values reads as.
fn rows(harness: &FeatureHarness<SimulateFeature>) -> Vec<(String, Vec<f64>)> {
    let frame = RunSetFrame::resolve(&harness.model);
    let table = frame.points().expect("the run set expands");
    table
        .rows
        .iter()
        .map(|row| {
            let point = run_set::point_of_key(state(harness), &row.key).expect("a row's point");
            let values = point
                .coordinates
                .iter()
                .map(|(_, value)| value.canonical.expect("a number"))
                .collect();
            (row.key.clone(), values)
        })
        .collect()
}

/// Each row opens the analysis solved at its own temperature, supply and
/// variable, of the kind the reader is on, and a row the run left out says so.
#[test]
fn a_row_opens_the_analysis_solved_at_its_point() {
    let mut harness = seeded(&[("VCM", "0.45")]);
    for row in [
        AddRow::Temperature,
        AddRow::Supply("VCC".to_owned()),
        AddRow::Variable("VCM".to_owned()),
    ] {
        add_row(&mut harness.cx(), row);
    }
    values(&mut harness, "Temperature", "27, 125");
    values(&mut harness, "VCC", "0.9, 1.1");
    values(&mut harness, "VCM", "450m, 0.5");
    let rows = rows(&harness);
    assert_eq!(rows.len(), 8);

    let (operating, transient) = (AnalysisInstanceId::new(), AnalysisInstanceId::new());
    let mut analyses = Vec::new();
    let mut solved = Vec::new();
    for celsius in [27.0, 125.0] {
        for volts in [0.9, 1.1] {
            // The run was given the variable as its row spells it, and, of
            // the last point, as another spelling of the number.
            for (vcm, spelled) in [(0.45, "450m"), (0.5, "500m")] {
                if (celsius, volts, vcm) == (125.0, 1.1, 0.5) {
                    continue;
                }
                let point = || {
                    AnalysisResultPvtPoint::new("", Some(volts), celsius, None, false)
                        .and_then(|point| {
                            point.with_swept_values(vec![AnalysisResultSweptValue {
                                axis: AnalysisResultSweptAxis::Parameter,
                                name: "VCM".to_owned(),
                                value: spelled.to_owned(),
                            }])
                        })
                        .expect("a finite point")
                };
                analyses.push(solved_at(operating, AnalysisType::DcOp, point()));
                analyses.push(solved_at(transient, AnalysisType::Transient, point()));
                solved.push(vec![celsius, volts, vcm]);
            }
        }
    }
    show_run(&mut harness, analyses);

    for (on, offset) in [(0, 0), (1, 1)] {
        assert!(harness.model.simulation.select_analysis(on));
        for (key, at) in &rows {
            let place = solved.iter().position(|solved| solved == at);
            assert_eq!(
                point_target(&harness.model, key),
                place
                    .map(|place| Target::whole(2 * place + offset))
                    .ok_or(NOT_SOLVED),
                "{at:?}"
            );
        }
    }
}

/// A named corner's row opens the analysis of that corner, not the swept
/// point at the same temperature, and the other way round.
#[test]
fn a_corners_row_opens_the_corner() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "27, 125");
    add_corner(&mut harness.cx());
    let corner = harness
        .state
        .run_set
        .axes
        .open
        .take()
        .expect("its name opens");
    let name = corner.text.clone();
    close_cell(&mut harness.cx(), corner).expect("a free name");
    let task = AnalysisInstanceId::new();
    let point = |celsius: f64, corner: Option<&str>| {
        AnalysisResultPvtPoint::new("", None, celsius, None, false)
            .and_then(|point| point.with_corner(corner.map(str::to_owned)))
            .expect("a finite point")
    };
    show_run(
        &mut harness,
        [
            point(27.0, None),
            point(125.0, None),
            point(27.0, Some(&name)),
        ]
        .into_iter()
        .map(|point| solved_at(task, AnalysisType::Transient, point))
        .collect(),
    );
    let frame = RunSetFrame::resolve(&harness.model);
    for row in &frame.points().expect("the run set expands").rows {
        let opened = point_target(&harness.model, &row.key).expect("the run solved it");
        let analysis =
            &harness.model.simulation.active_run().expect("run").analyses[opened.analysis];
        let solved = analysis
            .provenance()
            .and_then(|provenance| provenance.pvt_point())
            .expect("its point");
        assert_eq!(solved.corner(), row.corner.as_deref());
    }
}

/// A model file's row left empty reads what the test chooses, and a run
/// records no section of it: its point opens the analysis that names none,
/// beside the corners that name one each.
#[test]
fn a_row_left_to_the_test_opens_the_point_that_names_no_section() {
    let mut harness = seeded(&[]);
    let file = with_sectioned_file(&mut harness);
    harness.model.sim_setup.model_file_choices =
        vec![crate::state::model_library::ModelFileChoice {
            file: file.clone(),
            enabled: true,
            sections: vec!["tt".to_owned()],
        }];
    axes::add_corners_from_sections(
        &mut harness.cx(),
        &file,
        &["ss".to_owned(), "ff".to_owned()],
    );
    let rows: Vec<(String, Option<String>, String)> = RunSetFrame::resolve(&harness.model)
        .points()
        .expect("the run set expands")
        .rows
        .iter()
        .map(|row| (row.key.clone(), row.corner.clone(), row.values[0].shown()))
        .collect();
    assert_eq!(
        rows.iter()
            .map(|(_, corner, section)| (corner.is_some(), section.as_str()))
            .collect::<Vec<_>>(),
        [(true, "ss"), (true, "ff"), (false, "tt")]
    );
    let task = AnalysisInstanceId::new();
    let analyses = rows
        .iter()
        .map(|(_, corner, section)| {
            let read = ModelSections::chosen();
            let read = if corner.is_some() {
                read.with(&file, std::slice::from_ref(section))
            } else {
                read
            };
            let point = AnalysisResultPvtPoint::new("", None, 27.0, None, corner.is_none())
                .and_then(|point| point.with_corner(corner.clone()))
                .expect("a finite point")
                .reading(read);
            solved_at(task, AnalysisType::Transient, point)
        })
        .collect();
    show_run(&mut harness, analyses);
    for (place, (key, ..)) in rows.iter().enumerate() {
        assert_eq!(
            point_target(&harness.model, key),
            Ok(Target::whole(place)),
            "{key}"
        );
    }
}

/// A run whose corner table holds the points in one analysis opens that
/// table's row, where the table states every axis of the point.
#[test]
fn a_row_opens_its_row_of_a_corner_table() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "27, 125, -40");
    let indices = vec![0.0, 1.0];
    let table = AnalysisResult::new(1, AnalysisType::Corner, "Corners")
        .with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            indices.clone(),
            vec![0.9, 1.1],
            "#0af",
        )])
        .with_family_metadata(AnalysisResultFamilyMetadata::Corner {
            x_values: indices,
            x_label: "Corner Index".to_owned(),
            x_unit: String::new(),
            temperatures_c: vec![27.0, 125.0],
            corner_labels: vec!["TT".to_owned(), "TT".to_owned()],
            failed_corners: 0,
            member_measurements: Vec::new(),
        });
    show_run(&mut harness, vec![table]);
    for (key, at) in rows(&harness) {
        let expected = match at[..] {
            [celsius] if celsius == 27.0 => Ok(0),
            [celsius] if celsius == 125.0 => Ok(1),
            _ => Err(NOT_SOLVED),
        };
        assert_eq!(
            point_target(&harness.model, &key),
            expected.map(|row| Target {
                analysis: 0,
                value: Some(ShowFamilyValue {
                    output: None,
                    row: Some(row),
                }),
            }),
            "{at:?}"
        );
    }

    // The table does not say at what supply it was solved.
    add_row(&mut harness.cx(), AddRow::Supply("VCC".to_owned()));
    values(&mut harness, "VCC", "0.9");
    for (key, at) in rows(&harness) {
        assert_eq!(
            point_target(&harness.model, &key),
            Err(NOT_SOLVED),
            "{at:?}"
        );
    }
}

/// With no run, and with another test's run shown, the row says which.
#[test]
fn a_row_says_which_run_it_lacks() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "27");
    let (key, _) = rows(&harness).remove(0);
    assert_eq!(
        point_target(&harness.model, &key),
        Err("The test has not been run.")
    );
    let run = crate::workbench::surfaces::verify::raster::sealed_run(
        1,
        SimulationPlanId::new(),
        AnalysisInstanceId::new(),
        1,
        AnalysisResult::new(1, AnalysisType::Transient, "Transient"),
    );
    harness.model.simulation.retained.runs = vec![run].into();
    assert!(harness.model.simulation.select_run(0));
    assert_eq!(
        point_target(&harness.model, &key),
        Err("The run shown is not a run of this test.")
    );
}
