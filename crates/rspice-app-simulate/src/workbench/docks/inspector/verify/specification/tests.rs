//! The Specifications view's inspector: each property of the selected
//! specification commits alone, as one plan change, and with nothing selected
//! it states the plan's acceptance settings and the run being judged.

use rspice_results::specification::SpecificationComparison;
use rspice_ui_kit::raster::HeadlessContext as _;

use super::*;
use crate::product::ObjectRevision;
use crate::state::{SpecEntry, VerificationPage};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;
use crate::workbench::state::Workspace;

type Harness = FeatureHarness<SimulateFeature>;

fn revision(harness: &Harness) -> ObjectRevision {
    harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the harness plan is stable")
        .revision()
}

fn harness_with_gain() -> Harness {
    let mut harness = SimulateTestHost::harness();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the harness plan is stable")
        .id();
    harness.model.workspace.content.replace_active_specs(
        plan_id,
        vec![SpecEntry {
            measurement: "gain".to_owned(),
            expression: String::new(),
            min: Some(40.0),
            max: None,
            unit: "dB".to_owned(),
            scope: SpecPointScope::AllPoints,
        }],
    );
    harness.wb.activate(Workspace::Verify);
    harness.state.verification_page = VerificationPage::Specifications;
    harness
}

/// Every word one pass of the inspector painted.
fn inspector_words(harness: &mut Harness) -> Vec<String> {
    fn walk(shape: &egui::Shape, words: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => words.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, words)),
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 1200.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                super::super::verify(ui, &mut harness.cx());
            });
        },
    );
    let mut words = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut words);
    }
    words
}

/// After a Monte Carlo run the panel counts the trials the yield counts. The
/// nominal point the run solved beside them is judged too, and stands on a
/// line of its own.
#[test]
fn the_trials_in_bound_are_those_of_the_yield() {
    let mut harness = harness_with_gain();
    crate::workbench::surfaces::verify::raster::seed_monte_carlo_after_the_nominal_point(
        &mut harness.model,
    );
    harness.state.selected_specification = Some("gain".to_owned());

    let sheet = harness
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let counted = sheet.rows[0]
        .statistics
        .as_ref()
        .and_then(|statistics| statistics.yield_count)
        .expect("the trials have a yield");
    assert_eq!((counted.passing, counted.total), (37, 40));

    let words = inspector_words(&mut harness);
    for (name, value) in [
        ("Trials", "40"),
        ("In bound", "37 of 40 trials"),
        ("Nominal point", "Inside its limit"),
    ] {
        assert!(
            words
                .windows(2)
                .any(|pair| pair[0] == name && pair[1] == value),
            "{name} reads {value}: {words:?}"
        );
    }
}

/// Change the selected specification's draft as `edit` does and commit it,
/// as the inspector does when a field lets go of the keyboard; then commit
/// the same draft again, which changes nothing.
fn commit_edit(harness: &mut Harness, property: &str, edit: impl FnOnce(&mut SpecDraft)) {
    let measurement = harness
        .state
        .selected_specification
        .clone()
        .expect("a selected specification");
    let definition = plan_definition(&harness.model, &measurement).expect("its definition");
    let mut draft = SpecDraft::from_definition(&definition, Default::default(), Default::default());
    edit(&mut draft);
    let before = revision(harness);
    harness.state.verification.specification_draft = Some(SpecificationInspectorDraft {
        specification: Some(definition.id),
        revision: Some(before),
        draft,
    });
    commit_draft(&mut harness.cx(), &definition, property);
    assert_eq!(
        harness.state.verification.action_problem, None,
        "{property} commits"
    );
    assert_eq!(
        revision(harness),
        before.next().expect("a next revision"),
        "{property} is one plan change"
    );
    let measurement = harness
        .state
        .selected_specification
        .clone()
        .expect("the specification stays selected");
    let committed = plan_definition(&harness.model, &measurement).expect("its definition");
    let after = revision(harness);
    commit_draft(&mut harness.cx(), &committed, property);
    assert_eq!(revision(harness), after, "{property} committed once");
}

fn selected(harness: &Harness) -> SpecificationDefinition {
    let measurement = harness
        .state
        .selected_specification
        .as_deref()
        .expect("a selected specification");
    plan_definition(&harness.model, measurement).expect("its definition")
}

#[test]
fn every_property_commits_alone_as_one_plan_change() {
    let mut harness = harness_with_gain();
    harness.state.selected_specification = Some("gain".to_owned());
    let words = inspector_words(&mut harness);
    assert!(
        words.iter().any(|word| word == "Specification"),
        "{words:?}"
    );
    assert!(words.iter().any(|word| word == "Verdict"), "{words:?}");

    commit_edit(&mut harness, "name", |draft| {
        draft.requirement_name = "Open-loop gain".to_owned();
    });
    assert_eq!(selected(&harness).requirement_name, "Open-loop gain");

    commit_edit(&mut harness, "comparison", |draft| {
        draft.comparison = ComparisonDraftKind::Range;
        draft.primary_limit = "40".to_owned();
        draft.secondary_limit = "60".to_owned();
    });
    assert_eq!(
        selected(&harness).comparison,
        SpecificationComparison::Range {
            minimum: 40.0,
            maximum: 60.0
        }
    );

    commit_edit(&mut harness, "guard band", |draft| {
        draft.guard_band = "1".to_owned();
    });
    assert_eq!(selected(&harness).guard_band, Some(1.0));

    commit_edit(&mut harness, "unit", |draft| {
        draft.unit = "V/V".to_owned();
    });
    assert_eq!(selected(&harness).unit, "V/V");

    commit_edit(&mut harness, "role", |draft| {
        draft.role = SpecificationRole::Review;
    });
    assert_eq!(selected(&harness).role, SpecificationRole::Review);

    commit_edit(&mut harness, "points it applies to", |draft| {
        draft.scope = SpecPointScope::Nominal;
    });
    assert_eq!(selected(&harness).scope, SpecPointScope::Nominal);

    let producer = analysis_options(&harness.model)
        .first()
        .map(|(id, _)| *id)
        .expect("the plan holds an analysis");
    commit_edit(&mut harness, "producing analysis", |draft| {
        draft.producing_analysis = Some(producer);
    });
    assert_eq!(selected(&harness).producing_analysis, Some(producer));
    assert_eq!(selected(&harness).measurement, "gain");
}

/// A specification is a limit on an output or on a measurement the run
/// writes: no row names its measurement, writes a `.MEAS` card or chooses
/// where its measurement comes from, for a measurement's limit or for an
/// output's.
#[test]
fn no_row_writes_a_measurement_of_its_own() {
    let mut harness = harness_with_gain();
    harness.state.selected_specification = Some("gain".to_owned());
    let words = inspector_words(&mut harness);
    assert!(words.iter().any(|word| word == "Output"), "{words:?}");
    for gone in [
        "Measurement",
        "Source",
        "Card",
        "Expression",
        "Build measurement card\u{2026}",
    ] {
        assert!(!words.iter().any(|word| word == gone), "{gone}: {words:?}");
    }
}

/// A specification's requirement key is its internal id: the inspector
/// neither shows nor edits it, and an edit keeps it.
#[test]
fn the_requirement_key_stays_internal() {
    let mut harness = harness_with_gain();
    harness.state.selected_specification = Some("gain".to_owned());
    let key = selected(&harness).requirement_key;
    let words = inspector_words(&mut harness);
    assert!(!words.iter().any(|word| word == "Key"), "{words:?}");
    assert!(!words.iter().any(|word| word.contains(&key)), "{words:?}");

    commit_edit(&mut harness, "name", |draft| {
        draft.requirement_name = "Open-loop gain".to_owned();
    });
    assert_eq!(selected(&harness).requirement_name, "Open-loop gain");
    assert_eq!(selected(&harness).requirement_key, key);
}

/// An imported specification keeps the `.MEAS` card it came with through an
/// edit of a row, and gives it up once it limits an output instead.
#[test]
fn an_imported_card_survives_a_row_edit_until_an_output_is_limited() {
    let entry = SpecEntry {
        measurement: "okt".to_owned(),
        expression: ".MEAS TRAN okt WHEN V(ok)=0.5 RISE=1".to_owned(),
        min: None,
        max: None,
        unit: "s".to_owned(),
        scope: SpecPointScope::AllPoints,
    };
    let mut imported = SpecificationDefinition::new_from_projection(&entry);
    imported.define_measurement = true;

    let mut draft = SpecDraft::from_definition(&imported, Default::default(), Default::default());
    draft.requirement_name = "Trim settles".to_owned();
    let renamed = draft.parse().expect("a definition").expect("named");
    assert!(renamed.define_measurement);
    assert_eq!(renamed.expression, entry.expression);
    assert_eq!(renamed.measurement, "okt");

    draft.output = Some(crate::product::SavedOutputId::new());
    let limited = draft.parse().expect("a definition").expect("named");
    assert!(!limited.define_measurement);
    assert!(limited.expression.is_empty());
}

/// A limit typed in the inspector is the limit the table's cell reads from the
/// same words, and a unit changed beside it keeps the number.
#[test]
fn a_limit_is_read_in_the_specification_s_unit() {
    let mut harness = harness_with_gain();
    harness.state.selected_specification = Some("gain".to_owned());
    commit_edit(&mut harness, "unit", |draft| {
        draft.unit = "Hz".to_owned();
    });
    assert_eq!(selected(&harness).unit, "Hz");
    for (text, limit) in [("10 MHz", 10e6), ("20M", 20e6), ("50k", 50e3)] {
        commit_edit(&mut harness, "limit", |draft| {
            draft.comparison = ComparisonDraftKind::Minimum;
            draft.primary_limit = text.to_owned();
        });
        assert_eq!(
            selected(&harness).comparison,
            SpecificationComparison::Minimum { limit },
            "{text}"
        );
    }
    let draft =
        SpecDraft::from_definition(&selected(&harness), Default::default(), Default::default());
    assert_eq!(draft.primary_limit, "50 kHz");
}

/// A draft that does not make a valid definition commits nothing: the plan
/// keeps what it had and the reason is on the inspector.
#[test]
fn a_draft_that_is_not_a_definition_commits_nothing() {
    let mut harness = harness_with_gain();
    harness.state.selected_specification = Some("gain".to_owned());
    let definition = selected(&harness);
    let mut draft = SpecDraft::from_definition(&definition, Default::default(), Default::default());
    draft.primary_limit = "forty".to_owned();
    let before = revision(&harness);
    harness.state.verification.specification_draft = Some(SpecificationInspectorDraft {
        specification: Some(definition.id),
        revision: Some(before),
        draft,
    });
    commit_draft(&mut harness.cx(), &definition, "limit");
    assert_eq!(revision(&harness), before);
    let words = inspector_words(&mut harness);
    assert!(
        words
            .iter()
            .any(|word| word.contains("minimum limit: 'forty' is not a number.")),
        "{words:?}"
    );
}

#[test]
fn nothing_selected_states_acceptance_and_evidence() {
    let mut harness = harness_with_gain();
    harness.state.selected_specification = None;
    let words = inspector_words(&mut harness);
    for word in [
        "Acceptance",
        "Nominal failure",
        "Missing measurement",
        "Monte Carlo gate",
        "Regression check",
        "Evidence",
        "This test has no run yet.",
    ] {
        assert!(
            words.iter().any(|painted| painted == word),
            "{word}: {words:?}"
        );
    }
}

/// The run another test made is no evidence of this one: the panel says that
/// this test has no run, and the navigator counts no checks of that run.
#[test]
fn the_evidence_of_a_test_without_a_run_is_not_another_tests_run() {
    use crate::workbench::docks::navigator::verify::verification_flow_presentation;
    use crate::workbench::surfaces::verify::raster::sealed_run;

    let mut harness = harness_with_gain();
    harness.state.selected_specification = None;
    let run = |plan| {
        sealed_run(
            1,
            plan,
            crate::product::AnalysisInstanceId::new(),
            19,
            crate::state::AnalysisResult::new(1, crate::state::AnalysisType::Transient, "TRAN"),
        )
    };
    let other = run(crate::product::SimulationPlanId::new());
    harness.model.simulation.retained.runs = vec![other].into();
    harness.model.simulation.place_shown_run(Some(0));
    let words = inspector_words(&mut harness);
    assert!(
        words.iter().any(|word| word == "This test has no run yet."),
        "{words:?}"
    );
    assert!(
        !words.iter().any(|word| word.contains("Run 1")),
        "{words:?}"
    );
    let checks = |harness: &Harness| {
        let page = VerificationPage::Checks;
        verification_flow_presentation(&harness.model, &harness.state, page).result
    };
    assert_eq!(checks(&harness), "No checks");

    let plan = harness.model.sim_setup.stable_analysis_plan();
    let own = run(plan.expect("the harness plan is stable").id());
    harness.model.simulation.retained.runs = vec![own].into();
    harness.model.simulation.place_shown_run(Some(0));
    let words = inspector_words(&mut harness);
    assert!(words.iter().any(|word| word == "Run"), "{words:?}");
    assert_eq!(checks(&harness), "None in this run");
}

/// The points a specification may apply to are the plan's: every point, the
/// nominal one, and each process corner the run set declares. A scope the
/// run set no longer declares stays listed, so the choice shows what the
/// specification holds.
#[test]
fn the_scope_choices_are_the_corners_the_run_set_declares() {
    use crate::product::ModelSections;
    use rspice_simulation_contract::corner_config::{CornerBaseAnalysis, CornerConfig};

    let reads = |section: &str| ModelSections::chosen().with("models", &[section.to_owned()]);
    let mut harness = harness_with_gain();
    harness.model.sim_setup.run_set =
        crate::simulation::controller::test_execution::pvt::from_corner_config(&CornerConfig {
            section_sets: vec![reads("TT"), reads("SS")],
            voltages: vec![1.0],
            supply_source_names: Vec::new(),
            temperatures: vec![-40.0, 27.0, 125.0],
            full_matrix: true,
            points: Vec::new(),
            base_analysis: CornerBaseAnalysis::Op,
        });
    let labels = |current: &SpecPointScope| {
        scope_options(&harness.model, current)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(&SpecPointScope::AllPoints),
        ["Every point", "The nominal point", "Corner TT", "Corner SS"]
    );
    assert_eq!(
        labels(&SpecPointScope::SelectedCorners {
            corners: vec!["FF".to_owned()],
        }),
        [
            "Every point",
            "The nominal point",
            "Corner TT",
            "Corner SS",
            "Corners FF"
        ]
    );
}

/// The selection names a specification by its measurement, so removing one
/// never hands the selection to the specification that took its place.
#[test]
fn a_removed_specification_hands_its_selection_to_no_other() {
    let mut harness = harness_with_gain();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the harness plan is stable")
        .id();
    harness.model.workspace.content.replace_active_specs(
        plan_id,
        vec![SpecEntry {
            measurement: "bandwidth".to_owned(),
            expression: String::new(),
            min: Some(1.0e6),
            max: None,
            unit: "Hz".to_owned(),
            scope: SpecPointScope::AllPoints,
        }],
    );
    harness.state.selected_specification = Some("gain".to_owned());
    let words = inspector_words(&mut harness);
    assert!(
        words.iter().any(|word| word == "Acceptance"),
        "nothing resolves, so the inspector edits the plan's acceptance: {words:?}"
    );
    assert!(
        !words.iter().any(|word| word.contains("bandwidth")),
        "{words:?}"
    );
}

/// A draft edits the properties its rows show and keeps the rest of the
/// definition it was taken from: its identity, the requirement table it was
/// imported from, its waiver, its producer, its comparison and its scope.
#[test]
fn a_draft_keeps_what_its_rows_do_not_show() {
    use rspice_results::specification::{SpecificationSource, SpecificationWaiver};

    let producer = AnalysisInstanceId::new();
    let entry = SpecEntry {
        measurement: "offset".to_owned(),
        expression: "avg V(out)".to_owned(),
        min: Some(-0.1),
        max: Some(0.1),
        unit: "V".to_owned(),
        scope: SpecPointScope::Nominal,
    };
    let mut definition =
        SpecificationDefinition::from_legacy(crate::product::SimulationPlanId::new(), 0, &entry);
    definition.requirement_key = "REQ-OFFSET-1".to_owned();
    definition.comparison = SpecificationComparison::EqualWithin {
        target: 0.0,
        tolerance: 0.1,
    };
    definition.guard_band = Some(0.01);
    definition.role = SpecificationRole::Review;
    definition.producing_analysis = Some(producer);
    definition.source = Some(SpecificationSource {
        logical_path: "requirements/analog.csv".to_owned(),
        row: 12,
        imported_revision: "req-19".to_owned(),
        source_digest: crate::product::ContentDigest::from_bytes([0x71; 32]),
    });
    definition.waiver = Some(SpecificationWaiver {
        reference: "WVR-7".to_owned(),
        owner: "Analog lead".to_owned(),
        rationale: "Characterization disposition".to_owned(),
    });

    let mut draft = SpecDraft::from_definition(&definition, Default::default(), Default::default());
    draft.requirement_name = "Input-referred offset".to_owned();
    let retained = draft
        .parse()
        .expect("the draft is a definition")
        .expect("a named measurement is kept");

    assert_eq!(retained.id, definition.id);
    assert_eq!(retained.requirement_name, "Input-referred offset");
    assert_eq!(retained.requirement_key, "REQ-OFFSET-1");
    assert_eq!(retained.comparison, definition.comparison);
    assert_eq!(retained.source, definition.source);
    assert_eq!(retained.waiver, definition.waiver);
    assert_eq!(retained.producing_analysis, Some(producer));
    assert_eq!(retained.scope, SpecPointScope::Nominal);
}
