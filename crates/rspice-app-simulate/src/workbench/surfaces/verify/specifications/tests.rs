//! The Specifications view: what it states of the sheet, and how each edit
//! made from it reaches the plan — as one plan change, judged again at once,
//! without running again.

use rspice_results::specification::{PreparedSpecification, PreparedSpecificationPolicy};
use rspice_results::verification::{RowStatus, limit_text};

use super::super::corners::reading_words;
use super::super::format_value;
use super::super::raster::{limit, page_input, page_pass, seed_corner, set_limits};
use super::*;
use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision, SimulationPlanId};
use crate::state::{AnalysisResult, AnalysisType, SimulationRun, SpecificationPolicy};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;
use crate::workbench::state::Workspace;

type Harness = FeatureHarness<SimulateFeature>;

fn refresh(harness: &mut Harness) {
    let model = &mut harness.model;
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
}

fn plan_id(harness: &Harness) -> SimulationPlanId {
    harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the harness plan is stable")
        .id()
}

fn revision(harness: &Harness) -> ObjectRevision {
    harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the harness plan is stable")
        .revision()
}

fn definitions(harness: &Harness) -> Vec<SpecificationDefinition> {
    harness
        .model
        .workspace
        .content
        .plan_data(plan_id(harness))
        .map(|payload| payload.specification_definitions.clone())
        .unwrap_or_default()
}

fn sheet(harness: &Harness) -> &Sheet {
    harness
        .model
        .simulation
        .verification_sheet()
        .expect("the run has been judged")
}

fn row_status(harness: &Harness, measurement: &str) -> Option<RowStatus> {
    sheet(harness)
        .rows
        .iter()
        .find(|row| row.measurement == measurement)
        .and_then(|row| row.status)
}

/// Make the plan's one run a run of it, sealed with the limits the plan holds
/// now, whose one analysis measured `measured`.
fn run_against_the_plan(harness: &mut Harness, measured: &[(&str, f64)]) {
    run_ended_at(harness, measured, None);
}

/// [`run_against_the_plan`], cut short as `cut_short` says.
fn run_ended_at(
    harness: &mut Harness,
    measured: &[(&str, f64)],
    cut_short: Option<rspice_results::cut_short::CutShort>,
) {
    let plan_id = plan_id(harness);
    let payload = harness.model.workspace.content.plan_data(plan_id);
    let specifications = match payload {
        Some(payload) if !payload.specification_definitions.is_empty() => payload
            .specification_definitions
            .iter()
            .filter_map(|definition| {
                PreparedSpecification::from_definition(definition.clone()).ok()
            })
            .collect(),
        _ => harness
            .model
            .workspace
            .content
            .active_specs(plan_id)
            .iter()
            .filter_map(|entry| PreparedSpecification::new(entry.clone()).ok())
            .collect(),
    };
    let policy = payload
        .and_then(|payload| {
            PreparedSpecificationPolicy::new(payload.specification_policy.clone()).ok()
        })
        .unwrap_or_default();
    let source = AnalysisInstanceId::new();
    let task = crate::state::PreparedRunTaskReceipt::new(
        source,
        ObjectRevision::INITIAL,
        Vec::new(),
        2,
        ContentDigest::from_bytes([2; 32]),
    )
    .expect("fixture task receipt is internally valid");
    let receipt = crate::state::PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
        source_domain: crate::state::AnalysisResultSourceDomain::SimulationPlan,
        simulation_plan_id: Some(plan_id),
        project_revision: ObjectRevision::INITIAL,
        prepared_snapshot_digest: ContentDigest::from_bytes([0x5a; 32]),
        source_content_digest: ContentDigest::from_bytes([0x41; 32]),
        source_check_receipt: crate::state::PreparedSourceCheckReceipt::SchematicDrc(
            ContentDigest::from_bytes([0x42; 32]),
        ),
        project_model_sources: Vec::new(),
        specifications,
        specification_policy: policy,
        tasks: vec![task],
    })
    .expect("fixture run receipt is internally valid");
    let mut run = SimulationRun::new_prepared(1, receipt);
    let mut analysis = AnalysisResult::new(1, AnalysisType::Ac, "AC")
        .with_measurements(
            measured
                .iter()
                .map(|(name, value)| rspice_core::MeasureResult::success(name, *value))
                .collect(),
        )
        .with_provenance(
            crate::state::AnalysisResultProvenance::new(
                source,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([0x5a; 32]),
                Vec::new(),
            )
            .expect("fixture provenance is internally valid"),
        );
    analysis.checks.cut_short = cut_short;
    run.add_analysis(analysis);
    harness.model.simulation.retained.runs = vec![run].into();
    assert!(harness.model.simulation.select_run(0));
    refresh(harness);
}

/// Every word a pass painted, in paint order.
fn painted(output: &egui::FullOutput) -> Vec<String> {
    fn walk(shape: &egui::Shape, words: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => words.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, words)),
            _ => {}
        }
    }
    let mut words = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut words);
    }
    words
}

/// Draw the Verify surface three times, as a reader's first look does, and
/// say what the last pass painted and where.
fn draw(harness: &mut Harness) -> (egui::FullOutput, super::super::raster::PageGeometry) {
    harness.wb.activate(Workspace::Verify);
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let mut last = None;
    for _ in 0..3 {
        last = Some(page_pass(&ctx, page_input(Vec::new()), |ui| {
            super::super::show(ui, &mut harness.cx());
        }));
    }
    last.expect("three passes")
}

/// The table states the sheet's own words for every row, and the table, the
/// toolbar and the navigator count the same specifications and failures.
#[test]
fn the_table_the_toolbar_and_the_navigator_state_the_sheet() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    refresh(&mut harness);
    let sheet = sheet(&harness).clone();
    assert!(sheet.is_judged());
    assert_eq!(counts_line(&sheet), "4 specifications · 1 fails · 2 near");

    let view = sheet_view(&harness.model, None, egui::Color32::TRANSPARENT);
    assert_eq!(
        view.columns,
        [
            Col::Mark,
            Col::Specification,
            Col::Limit,
            Col::Worst,
            Col::Margin,
            Col::At
        ],
        "seven points name where the worst was, read last; no trials, no yield, and no point the \
         run marks nominal"
    );
    let cell = |measurement: &str, col: Col| {
        let row = view
            .row(measurement)
            .expect("a row for every specification");
        view.rows[row].cells[view.column(col).expect("a shown column")]
            .text
            .clone()
    };
    for row in &sheet.rows {
        let measurement = row.measurement.as_str();
        assert_eq!(cell(measurement, Col::Mark), "", "a mark has no words");
        let worst = row.worst.as_ref().expect("every row has a worst value");
        assert_eq!(
            cell(measurement, Col::Worst),
            format_value(worst.value.expect("a measured worst"), &row.unit)
        );
        assert_eq!(
            cell(measurement, Col::At),
            sheet.worst_at(worst).expect("a named point")
        );
    }
    assert_eq!(row_status(&harness, "gain"), Some(RowStatus::Fail));
    assert_eq!(row_status(&harness, "bw"), Some(RowStatus::Pass));
    assert_eq!(cell("gain", Col::Limit), "\u{2265} 40 dB");
    assert_eq!(cell("idd", Col::Limit), "\u{2264} 1.2 mA");
    assert_eq!(cell("bw", Col::Limit), "\u{2265} 10 MHz");

    let summary = view.summary.as_ref().expect("a summary").text.clone();
    assert!(summary.starts_with(&counts_line(&sheet)), "{summary}");
    let navigator = crate::workbench::docks::navigator::verify::verification_flow_presentation(
        &harness.model,
        &harness.state,
        VerificationPage::Specifications,
    );
    let counts = sheet.summary.counts;
    assert_eq!(
        navigator.result,
        format!(
            "{} of {} fail",
            counts.fail + counts.error,
            sheet.rows.len()
        )
    );
    assert_eq!(navigator.sentence, counts_line(&sheet));
    assert_eq!(
        navigator.mark,
        crate::workbench::docks::navigator::verify::FlowMark::Problem(Problem::Failure)
    );

    let (output, geometry) = draw(&mut harness);
    assert_eq!(geometry.all("table.row").len(), 4);
    assert!(geometry.one("toolbar.summary").is_some());
    let words = painted(&output);
    assert!(
        words.iter().any(|word| word == "Specifications"),
        "{words:?}"
    );
}

/// A limit the run was cut short of deciding is not decided in the table and
/// in the navigator, with a warning's mark and no failure's.
#[test]
fn a_limit_a_run_was_cut_short_of_is_not_decided() {
    use crate::workbench::docks::navigator::verify::{FlowMark, verification_flow_presentation};

    let mut harness = SimulateTestHost::harness();
    set_limits(
        &mut harness.model,
        vec![limit("gain", Some(40.0), None, "dB")],
    );
    run_ended_at(
        &mut harness,
        &[("gain", 41.0)],
        Some(rspice_results::cut_short::CutShort {
            last_time: 3.0e-3,
            stop_time: 10.0e-3,
            measurements: vec!["gain".to_owned()],
            assertions: Vec::new(),
        }),
    );
    let status = row_status(&harness, "gain").expect("the run is judged");
    assert_eq!(status_word(status), "Not decided");
    assert_eq!(
        counts_line(sheet(&harness)),
        "1 specification \u{b7} 1 not decided"
    );
    assert_eq!(counts_problem(sheet(&harness)), Some(Problem::Warning));
    let navigator = verification_flow_presentation(
        &harness.model,
        &harness.state,
        VerificationPage::Specifications,
    );
    assert_eq!(navigator.result, "1 of 1 not decided");
    assert_eq!(navigator.mark, FlowMark::Problem(Problem::Warning));
}

/// The shell's filter field narrows the table to the rows it matches, and
/// cleared shows them all again.
#[test]
fn the_shell_filter_narrows_the_rows() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    refresh(&mut harness);
    harness.wb.activate(Workspace::Verify);
    harness.wb.set_navigator_filter("idd");
    let (_, geometry) = draw(&mut harness);
    assert_eq!(geometry.all("table.row").len(), 1);
    harness.wb.set_navigator_filter("");
    let (_, geometry) = draw(&mut harness);
    assert_eq!(geometry.all("table.row").len(), 4);
}

/// A plan with no run keeps its rows, with dashes where a verdict would be,
/// and the summary says why nothing is judged.
#[test]
fn without_a_run_the_rows_stay_and_the_summary_says_why() {
    let mut harness = SimulateTestHost::harness();
    set_limits(
        &mut harness.model,
        vec![limit("gain", Some(40.0), None, "dB")],
    );
    harness.model.simulation.clear_runs();
    refresh(&mut harness);
    let view = sheet_view(&harness.model, None, egui::Color32::TRANSPARENT);
    assert_eq!(view.rows.len(), 1);
    let mark = view.column(Col::Mark).expect("a mark column");
    assert_eq!(view.rows[0].cells[mark].text, "");
    let worst = view.column(Col::Worst).expect("a worst column");
    assert_eq!(view.rows[0].cells[worst].text, "\u{2014}");
    let summary = view.summary.expect("a summary").text;
    assert!(
        summary == "1 specification \u{b7} not judged until the test runs",
        "{summary}"
    );
}

/// A limit typed after the run is one plan change, judged against the run
/// already held — no run is started — and the summary says the limits moved
/// since it. One undo puts the limit back.
#[test]
fn a_limit_typed_after_the_run_rejudges_it_without_running_again() {
    let mut harness = SimulateTestHost::harness();
    set_limits(
        &mut harness.model,
        vec![limit("gain", Some(41.0), None, "dB")],
    );
    run_against_the_plan(&mut harness, &[("gain", 40.0)]);
    assert_eq!(row_status(&harness, "gain"), Some(RowStatus::Fail));
    assert_eq!(sheet(&harness).summary.limits, LimitsSinceRun::Unchanged);

    let before = revision(&harness);
    let view = sheet_view(&harness.model, Some("gain"), egui::Color32::TRANSPARENT);
    let row = &view.rows[view.row("gain").expect("the gain row")];
    let typed = SpecificationCellDraft {
        measurement: "gain".to_owned(),
        cell: SpecificationCell::Limit,
        text: "\u{2265} 30 dB".to_owned(),
        seed: "\u{2265} 41 dB".to_owned(),
        focus: false,
    };
    apply_cell(&mut harness.cx(), row, &typed).expect("the limit is set");

    assert_eq!(revision(&harness), before.next().expect("a next revision"));
    assert_eq!(
        definitions(&harness)[0].comparison,
        SpecificationComparison::Minimum { limit: 30.0 }
    );
    assert_eq!(row_status(&harness, "gain"), Some(RowStatus::Pass));
    assert_eq!(sheet(&harness).summary.limits, LimitsSinceRun::Edited);
    assert_eq!(harness.model.simulation.retained.runs.len(), 1);
    let summary = sheet_view(&harness.model, None, egui::Color32::TRANSPARENT)
        .summary
        .expect("a summary")
        .text;
    assert!(summary.ends_with("limits edited since Run 1"), "{summary}");

    assert!(harness.model.can_undo_simulation_setup());
    let _ = harness.model.undo_simulation_setup();
    refresh(&mut harness);
    assert_eq!(row_status(&harness, "gain"), Some(RowStatus::Fail));
}

/// A limit the reader cannot mean is refused with the reason, and the plan
/// keeps the one it had.
#[test]
fn a_limit_that_says_no_direction_is_refused() {
    let mut harness = SimulateTestHost::harness();
    set_limits(&mut harness.model, vec![limit("gain", None, None, "dB")]);
    refresh(&mut harness);
    let before = revision(&harness);
    let view = sheet_view(&harness.model, Some("gain"), egui::Color32::TRANSPARENT);
    let typed = SpecificationCellDraft {
        measurement: "gain".to_owned(),
        cell: SpecificationCell::Limit,
        text: "40".to_owned(),
        seed: String::new(),
        focus: false,
    };
    let refused = apply_cell(&mut harness.cx(), &view.rows[0], &typed).expect_err("no direction");
    assert!(refused.contains("\u{2265} 40 or \u{2264} 40"), "{refused}");
    assert_eq!(revision(&harness), before);
}

#[test]
fn every_way_of_writing_a_limit_reads_as_written() {
    let policy = rspice_vocabulary::quantity::QuantityPresentationPolicy::default();
    let locale = rspice_vocabulary::quantity::UiNumberLocale::default();
    let tracked = SpecificationComparison::Tracked;
    let read = |text: &str, unit: &str| parse_limit(text, unit, &tracked, policy, locale);
    assert_eq!(
        read("\u{2265} 40 dB", "dB"),
        Ok(SpecificationComparison::Minimum { limit: 40.0 })
    );
    assert_eq!(
        read(">= 40", "dB"),
        Ok(SpecificationComparison::Minimum { limit: 40.0 })
    );
    assert_eq!(
        read("<= 1.2m", "A"),
        Ok(SpecificationComparison::Maximum { limit: 1.2e-3 })
    );
    assert_eq!(
        read("10M..20M", "Hz"),
        Ok(SpecificationComparison::Range {
            minimum: 10.0e6,
            maximum: 20.0e6
        })
    );
    assert_eq!(
        read("50 \u{b1} 1", "\u{3a9}"),
        Ok(SpecificationComparison::EqualWithin {
            target: 50.0,
            tolerance: 1.0
        })
    );
    assert_eq!(read("", "dB"), Ok(SpecificationComparison::Tracked));
    assert_eq!(
        parse_limit(
            "42 dB",
            "dB",
            &SpecificationComparison::Minimum { limit: 40.0 },
            policy,
            locale
        ),
        Ok(SpecificationComparison::Minimum { limit: 42.0 }),
        "a bare value keeps the direction it replaces"
    );
    // What a cell opens with reads back as the limit it shows.
    for comparison in [
        SpecificationComparison::Minimum { limit: 40.0 },
        SpecificationComparison::Maximum { limit: 1.2e-3 },
        SpecificationComparison::Range {
            minimum: 10.0e6,
            maximum: 20.0e6,
        },
    ] {
        let spelled = limit_spelling(&comparison, "Hz", policy, locale);
        assert_eq!(
            parse_limit(&spelled, "Hz", &tracked, policy, locale),
            Ok(comparison),
            "{spelled}"
        );
    }
    let half_a_decibel = SpecificationComparison::Minimum { limit: 0.5 };
    let spelled = limit_spelling(&half_a_decibel, "dB", policy, locale);
    assert_eq!(spelled, "\u{2265} 0.5 dB");
    assert_eq!(
        parse_limit(&spelled, "dB", &tracked, policy, locale),
        Ok(half_a_decibel)
    );
}

/// A margin reads like the value it is the difference of: no finer than the
/// worst value's last digit, in its own prefix, signed either way.
#[test]
fn a_margin_carries_the_resolution_of_its_worst_value() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    refresh(&mut harness);
    let view = sheet_view(&harness.model, None, egui::Color32::TRANSPARENT);
    let cell = |measurement: &str, col: Col| {
        let row = view.row(measurement).expect("a row");
        view.rows[row].cells[view.column(col).expect("a shown column")]
            .text
            .clone()
    };
    for (measurement, worst, margin) in [
        ("gain", "39.4 dB", "\u{2212}0.6 dB"),
        ("bw", "11.9 MHz", "+1.9 MHz"),
        ("pm", "47 deg", "+2 deg"),
        ("idd", "1.16 mA", "+40 \u{b5}A"),
    ] {
        assert_eq!(cell(measurement, Col::Worst), worst, "{measurement}");
        assert_eq!(cell(measurement, Col::Margin), margin, "{measurement}");
    }

    // Under the value's last digit a margin has digits of its own, and none
    // is zero spelled as the value is; past four significant digits it
    // rounds as a value does.
    assert_eq!(difference_text(-0.004, 39.996, "dB"), "\u{2212}0.004 dB");
    assert_eq!(difference_text(0.0, 1.2e-3, "A"), "0.0 mA");
    assert_eq!(difference_text(12.345_6, 0.5, "V"), "+12.35 V");
    assert_eq!(difference_text(-2.4e-9, 1.0e-6, "s"), "\u{2212}2 ns");
}

/// The worst value says on hover what Corners' value does: in full, how far
/// over or inside its limit it is, inside as a share of the limit, and near
/// its limit where it is.
#[test]
fn the_worst_value_states_its_limit_and_its_margin_on_hover() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    refresh(&mut harness);
    let sheet = sheet(&harness);
    let words = |measurement: &str| {
        let row = sheet
            .rows
            .iter()
            .find(|row| row.measurement == measurement)
            .expect("a row");
        // The Worst cell is Corners' reading of this cell, its hover these
        // words.
        reading_words(row, &worst_reading(row)?)
    };
    assert_eq!(
        words("gain").as_deref(),
        Some("39.4 dB: 0.6 dB over \u{2265} 40 dB")
    );
    assert_eq!(
        words("bw").as_deref(),
        Some("11.9 MHz: 1.9 MHz inside \u{2265} 10 MHz (19 %)")
    );
    assert_eq!(
        words("idd").as_deref(),
        Some("1.16 mA: 40 \u{b5}A inside \u{2264} 1.2 mA (3.3 %), near its limit")
    );
}

/// A level in decibels, a percentage and an angle take no SI prefix: six
/// tenths of a decibel is `−0.6 dB`, never `−600 mdB`.
#[test]
fn a_level_or_an_angle_takes_no_si_prefix() {
    assert_eq!(format_value(-0.6, "dB"), "\u{2212}0.6 dB");
    assert_eq!(format_value(2.0, "deg"), "2 deg");
    assert_eq!(format_value(40.0e-6, "A"), "40 \u{b5}A");
    assert_eq!(
        limit_text(&SpecificationComparison::Maximum { limit: 1.2e-3 }, "A").as_deref(),
        Some("\u{2264} 1.2 mA")
    );
}

#[test]
fn a_name_typed_into_its_cell_renames_the_specification_not_its_measurement() {
    let mut harness = SimulateTestHost::harness();
    set_limits(
        &mut harness.model,
        vec![limit("gain", Some(40.0), None, "dB")],
    );
    refresh(&mut harness);
    let before = revision(&harness);
    let view = sheet_view(&harness.model, Some("gain"), egui::Color32::TRANSPARENT);
    let typed = SpecificationCellDraft {
        measurement: "gain".to_owned(),
        cell: SpecificationCell::Name,
        text: "Open-loop gain".to_owned(),
        seed: "gain".to_owned(),
        focus: false,
    };
    apply_cell(&mut harness.cx(), &view.rows[0], &typed).expect("the name is set");
    assert_eq!(revision(&harness), before.next().expect("a next revision"));
    let definition = &definitions(&harness)[0];
    assert_eq!(definition.requirement_name, "Open-loop gain");
    assert_eq!(definition.measurement, "gain");
    let view = sheet_view(&harness.model, None, egui::Color32::TRANSPARENT);
    let name = view.column(Col::Specification).expect("a name column");
    assert_eq!(view.rows[0].cells[name].text, "Open-loop gain");
}

/// Add offers the run's measurements no specification names, and adds the
/// one picked tracked and selected.
#[test]
fn adding_offers_the_run_measurements_no_specification_names() {
    let mut harness = SimulateTestHost::harness();
    set_limits(
        &mut harness.model,
        vec![limit("gain", Some(40.0), None, "dB")],
    );
    run_against_the_plan(&mut harness, &[("gain", 42.0), ("bw", 1.0e6)]);
    assert_eq!(
        unnamed_measurements(&harness.model),
        [("bw".to_owned(), String::new())]
    );

    let before = revision(&harness);
    add_specification(&mut harness.cx(), "bw", "");
    assert_eq!(revision(&harness), before.next().expect("a next revision"));
    let added = definitions(&harness);
    assert_eq!(added.len(), 2);
    assert_eq!(added[1].measurement, "bw");
    assert_eq!(added[1].comparison, SpecificationComparison::Tracked);
    assert_eq!(harness.state.selected_specification.as_deref(), Some("bw"));
    assert!(unnamed_measurements(&harness.model).is_empty());
    assert_eq!(row_status(&harness, "bw"), Some(RowStatus::Tracked));
}

#[test]
fn deleting_a_specification_is_one_plan_change() {
    let mut harness = SimulateTestHost::harness();
    set_limits(
        &mut harness.model,
        vec![
            limit("gain", Some(40.0), None, "dB"),
            limit("bw", Some(10.0e6), None, "Hz"),
        ],
    );
    refresh(&mut harness);
    harness.state.selected_specification = Some("gain".to_owned());
    let before = revision(&harness);
    delete_specification(&mut harness.cx(), "gain");
    assert_eq!(revision(&harness), before.next().expect("a next revision"));
    let left = definitions(&harness);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].measurement, "bw");
    assert_eq!(harness.state.selected_specification, None);
    assert_eq!(sheet(&harness).rows.len(), 1);
}

/// The acceptance settings commit as one plan change each; a gate the plan
/// cannot hold is refused, and the plan keeps the policy it had.
#[test]
fn an_acceptance_policy_commits_atomically_and_refuses_an_invalid_yield_gate() {
    use crate::state::{
        MissingMeasurementPolicy, MonteCarloSpecificationGate, NominalFailurePolicy,
        RegressionSpecificationPolicy,
    };

    let mut harness = SimulateTestHost::harness();
    let id = plan_id(&harness);
    let before = revision(&harness);
    let accepted = SpecificationPolicy {
        nominal_failure: NominalFailurePolicy::RecordDisposition,
        monte_carlo: MonteCarloSpecificationGate::YieldAtLeast { percent: 99.9 },
        regression: RegressionSpecificationPolicy::LimitOnly,
        missing_measurement: MissingMeasurementPolicy::ReportUnmapped,
    };
    super::super::specification_edit::edit_policy(&mut harness.cx(), accepted.clone())
        .expect("the policy commits");
    let stored = &harness
        .model
        .workspace
        .content
        .plan_data(id)
        .expect("plan payload")
        .specification_policy;
    assert!(stored.bitwise_eq(&accepted));
    assert_eq!(revision(&harness), before.next().expect("a next revision"));

    let after_accept = revision(&harness);
    super::super::specification_edit::edit_policy(
        &mut harness.cx(),
        SpecificationPolicy {
            monte_carlo: MonteCarloSpecificationGate::YieldAtLeast { percent: 100.1 },
            ..accepted.clone()
        },
    )
    .expect_err("no yield passes more than every trial");
    let stored = &harness
        .model
        .workspace
        .content
        .plan_data(id)
        .expect("plan payload")
        .specification_policy;
    assert!(stored.bitwise_eq(&accepted));
    assert_eq!(
        revision(&harness),
        after_accept,
        "a refused policy cannot move the plan revision"
    );
    assert!(harness.model.analysis_lifecycle_status.is_refusal());
}

/// The sheet as shown leaves the file: the columns on screen and the rows the
/// filter keeps, each value a number in its row's unit at full precision.
#[test]
fn the_csv_is_the_sheet_as_shown() {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    refresh(&mut harness);
    let view = sheet_view(&harness.model, None, egui::Color32::TRANSPARENT);
    let sheet = harness
        .model
        .simulation
        .verification_sheet()
        .expect("judged");
    let text = sheet_csv(sheet, &view, "");
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(
        lines[0],
        "Status,Specification,Unit,Minimum,Maximum,Worst,Margin,At"
    );
    assert_eq!(lines.len(), 5);
    let margin = 39.4 - 40.0;
    assert!(
        lines[1].starts_with(&format!("Fail,gain,dB,40,,39.4,{margin},")),
        "the mark is spelled as a status: {}",
        lines[1]
    );
    let filtered = sheet_csv(sheet, &view, "idd");
    assert_eq!(filtered.lines().count(), 2);
}

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx
}

/// One pass of the Verify surface over `events`, on a context kept across
/// passes so a selection, the keyboard and an open menu carry over.
fn frame(
    ctx: &egui::Context,
    harness: &mut Harness,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, super::super::raster::PageGeometry) {
    harness.wb.activate(Workspace::Verify);
    page_pass(ctx, page_input(events), |ui| {
        super::super::show(ui, &mut harness.cx());
    })
}

/// The surface laid out until it settles.
fn settled(
    ctx: &egui::Context,
    harness: &mut Harness,
) -> (egui::FullOutput, super::super::raster::PageGeometry) {
    let _ = frame(ctx, harness, Vec::new());
    let _ = frame(ctx, harness, Vec::new());
    frame(ctx, harness, Vec::new())
}

/// A press and release of `button` at `at`.
fn press(at: egui::Pos2, button: egui::PointerButton) -> Vec<egui::Event> {
    let edge = |pressed| egui::Event::PointerButton {
        pos: at,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(at), edge(true), edge(false)]
}

fn key(key: Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// The centre of the run of words `words` the pass painted.
fn painted_at(output: &egui::FullOutput, words: &str) -> Option<egui::Pos2> {
    fn walk(shape: &egui::Shape, words: &str) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == words => {
                Some(text.pos + text.galley.rect.center().to_vec2())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| walk(shape, words)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|clipped| walk(&clipped.shape, words))
}

/// The corner sweep's four specifications on Verify > Specifications.
fn corner_harness() -> Harness {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    refresh(&mut harness);
    harness.state.verification_page = VerificationPage::Specifications;
    harness
}

/// A point inside the first row, on its last column, which opens no cell.
fn first_row(ctx: &egui::Context, harness: &mut Harness) -> egui::Pos2 {
    let (_, geometry) = settled(ctx, harness);
    let row = geometry.all("table.row")[0];
    egui::pos2(row.right() - 24.0, row.center().y)
}

/// The first row's menu, open and settled.
fn first_rows_menu(ctx: &egui::Context, harness: &mut Harness) -> egui::FullOutput {
    harness.state.verification_page = VerificationPage::Specifications;
    let at = first_row(ctx, harness);
    let _ = frame(ctx, harness, press(at, egui::PointerButton::Secondary));
    let _ = frame(ctx, harness, Vec::new());
    frame(ctx, harness, Vec::new()).0
}

/// Take `item` from the first row's menu.
fn take_from_menu(ctx: &egui::Context, harness: &mut Harness, item: &str) {
    let output = first_rows_menu(ctx, harness);
    let at = painted_at(&output, item).unwrap_or_else(|| panic!("the menu offers {item}"));
    let _ = frame(ctx, harness, press(at, egui::PointerButton::Primary));
}

/// The analysis behind the gain row's worst value, and the place of the row
/// and of the point it fell at.
fn gains_worst(harness: &Harness) -> (Evidence, usize, usize) {
    let sheet = sheet(harness);
    let row = sheet
        .rows
        .iter()
        .position(|row| row.measurement == "gain")
        .expect("a gain row");
    let worst = sheet.rows[row].worst.as_ref().expect("gain has a worst");
    (
        worst.evidence.expect("an analysis gave it"),
        row,
        worst.point.expect("a point holds gain's worst"),
    )
}

/// The worst of forty trials solved at one point opens on that trial's own
/// analysis, not on the first the point has, and Corners names the trial.
#[test]
fn the_worst_value_opens_the_trial_that_gave_it() {
    let mut harness = SimulateTestHost::harness();
    super::super::raster::seed_monte_carlo(&mut harness.model);
    open_worst_point(&mut harness.cx(), "gain");
    let opened = harness
        .model
        .simulation
        .active_analysis()
        .and_then(|analysis| analysis.trial())
        .map(|trial| trial.number);
    assert_eq!(opened, Some(32), "trial 32 gave 38.9 dB, the lowest");
    assert_eq!(harness.wb.workspace, Workspace::Results);

    // At three corners each trial is solved three times: a corner's cell is
    // of the one trial whose value stands there.
    let mut harness = SimulateTestHost::harness();
    super::super::raster::seed_monte_carlo_at_three_corners(&mut harness.model);
    let (evidence, row, point) = gains_worst(&harness);
    let trial = harness
        .model
        .simulation
        .active_run()
        .and_then(|run| run.analyses[evidence.analysis].trial())
        .expect("the worst value is a trial's");
    harness.state.verification.corners_table.selection = super::super::corners::turned_selection(
        sheet(&harness),
        SelectedPoint {
            point,
            row: Some(row),
        },
        !harness.state.verification.corners_by_point,
    );
    let facts = super::super::corners::corners_facts(&harness.model, &harness.state.verification);
    assert!(
        facts
            .iter()
            .flat_map(|section| &section.rows)
            .any(|(label, value)| label == "Trial" && *value == trial.number.to_string()),
        "{facts:?}"
    );
}

/// A row's menu offers the four things a specification's row does: Show in
/// Corners selects its column at its worst point, Open worst point in Results
/// opens the analysis behind its worst value, Duplicate copies only a limit
/// on an output, and Delete deletes it.
#[test]
fn a_rows_menu_shows_corners_opens_the_worst_point_duplicates_and_deletes() {
    let ctx = context();
    let mut harness = corner_harness();
    assert_eq!(
        sheet_view(&harness.model, None, egui::Color32::TRANSPARENT).rows[0].measurement,
        "gain"
    );
    let output = first_rows_menu(&ctx, &mut harness);
    for item in [
        "Show in Corners",
        "Open worst point in Results",
        "Duplicate",
        "Delete",
    ] {
        assert!(painted_at(&output, item).is_some(), "{item}");
    }

    let (evidence, row, point) = gains_worst(&harness);
    take_from_menu(&ctx, &mut harness, "Show in Corners");
    assert_eq!(harness.state.verification_page, VerificationPage::Corners);
    let selection = harness
        .state
        .verification
        .corners_table
        .selection
        .clone()
        .expect("a cell selected in Corners");
    // Corners opens with a specification a row and a point a column.
    assert_eq!(selection.key, Some(RowKey::Number(row as u64)));
    assert_eq!(
        selection.column,
        Some(super::super::corners::LEADING + point)
    );

    take_from_menu(&ctx, &mut harness, "Open worst point in Results");
    assert_eq!(
        harness.model.simulation.view.active_analysis_idx,
        Some(evidence.analysis)
    );
    assert_eq!(harness.wb.workspace, Workspace::Results);

    // The run writes gain under that name only, so a copy would measure
    // nothing: Duplicate does nothing here.
    take_from_menu(&ctx, &mut harness, "Duplicate");
    assert_eq!(definitions(&harness).len(), 4);

    take_from_menu(&ctx, &mut harness, "Delete");
    let left = definitions(&harness);
    assert_eq!(left.len(), 3);
    assert!(
        left.iter()
            .all(|definition| definition.measurement != "gain")
    );
}

/// With no value to open, Open worst point in Results is greyed: a press on
/// it says why, opens nothing and leaves the menu up.
#[test]
fn a_worst_point_with_no_value_is_greyed_with_why() {
    let ctx = context();
    let mut harness = corner_harness();
    assert_eq!(worst_point_refusal(&harness.model, "gain"), None);
    assert_eq!(
        worst_point_refusal(&harness.model, "unmeasured"),
        Some("This run holds no value of this specification.")
    );
    harness.model.simulation.clear_runs();
    refresh(&mut harness);
    let output = first_rows_menu(&ctx, &mut harness);
    let at = painted_at(&output, OPEN_WORST_POINT).expect("the menu lists it");
    // A mouse's press and its release come in frames of their own.
    let mut pressed = press(at, egui::PointerButton::Primary);
    let released = pressed.split_off(pressed.len() - 1);
    let _ = frame(&ctx, &mut harness, pressed);
    let _ = frame(&ctx, &mut harness, released);
    let (output, _) = frame(&ctx, &mut harness, Vec::new());
    for words in ["This test has no run yet.", OPEN_WORST_POINT] {
        assert!(painted_at(&output, words).is_some(), "{words}");
    }
    assert_eq!(harness.wb.workspace, Workspace::Verify);
}

/// A greyed row says why to a pointer that only rests on it, as a greyed row
/// of every other menu does.
#[test]
fn a_greyed_row_says_why_under_a_resting_pointer() {
    let ctx = context();
    let mut harness = corner_harness();
    harness.model.simulation.clear_runs();
    refresh(&mut harness);
    let output = first_rows_menu(&ctx, &mut harness);
    let at = painted_at(&output, "Show in Corners").expect("the menu lists it");
    let _ = frame(&ctx, &mut harness, vec![egui::Event::PointerMoved(at)]);
    // A pass is a sixtieth of a second: the pointer rests for one.
    let said = (0..60).any(|_| {
        let (output, _) = frame(&ctx, &mut harness, Vec::new());
        painted_at(&output, "This test has no run yet.").is_some()
    });
    assert!(said, "the reason shows without a press");
}

/// A limit on a plan output duplicates as one plan change: the same output
/// and limit under a fresh identity, requirement key, measurement name and a
/// numbered name, selected; one undo takes the copy away.
#[test]
fn duplicating_a_limit_on_an_output_copies_it_and_selects_the_copy() {
    use crate::state::{SavedOutput, SavedOutputCompatibility};

    let ctx = context();
    let mut harness = corner_harness();
    let plan = plan_id(&harness);
    let output = SavedOutput::new(
        "gain",
        "db(V(out)/V(in))",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output");
    let output_id = output.id;
    harness
        .model
        .workspace
        .content
        .add_saved_output(plan, output)
        .expect("the plan accepts the output");
    let mut limited = definitions(&harness);
    let gain = limited
        .iter_mut()
        .find(|definition| definition.measurement == "gain")
        .expect("a gain specification");
    gain.output = Some(output_id);
    gain.requirement_name = "Open-loop gain".to_owned();
    let original = gain.clone();
    harness
        .model
        .workspace
        .content
        .replace_active_specification_definitions(plan, limited);
    refresh(&mut harness);

    let before = revision(&harness);
    take_from_menu(&ctx, &mut harness, "Duplicate");
    assert_eq!(revision(&harness), before.next().expect("a next revision"));
    let after = definitions(&harness);
    assert_eq!(after.len(), 5);
    let copy = after
        .iter()
        .find(|definition| definition.measurement == "gain_2")
        .expect("the copy, under a measurement name of its own");
    assert_eq!(copy.output, Some(output_id));
    assert_eq!(copy.comparison, original.comparison);
    assert_eq!(copy.unit, original.unit);
    assert_eq!(copy.requirement_name, "Open-loop gain 2");
    assert_ne!(copy.id, original.id);
    assert_ne!(copy.requirement_key, original.requirement_key);
    assert_eq!(
        harness.state.selected_specification.as_deref(),
        Some("gain_2")
    );

    assert!(harness.model.can_undo_simulation_setup());
    let _ = harness.model.undo_simulation_setup();
    assert_eq!(definitions(&harness).len(), 4);
}

/// Enter opens the selected row's worst point in Results, as its menu does;
/// Delete deletes the row as one plan change, which one undo puts back.
#[test]
fn enter_opens_the_worst_point_and_delete_deletes_the_row() {
    let ctx = context();
    let mut harness = corner_harness();
    let (evidence, ..) = gains_worst(&harness);
    let at = first_row(&ctx, &mut harness);
    let _ = frame(&ctx, &mut harness, press(at, egui::PointerButton::Primary));
    assert_eq!(
        harness.state.selected_specification.as_deref(),
        Some("gain")
    );
    let _ = frame(&ctx, &mut harness, vec![key(Key::Enter)]);
    assert_eq!(
        harness.model.simulation.view.active_analysis_idx,
        Some(evidence.analysis)
    );
    assert_eq!(harness.wb.workspace, Workspace::Results);

    let at = first_row(&ctx, &mut harness);
    let _ = frame(&ctx, &mut harness, press(at, egui::PointerButton::Primary));
    let before = revision(&harness);
    let _ = frame(&ctx, &mut harness, vec![key(Key::Delete)]);
    assert_eq!(revision(&harness), before.next().expect("a next revision"));
    assert!(
        definitions(&harness)
            .iter()
            .all(|definition| definition.measurement != "gain")
    );
    assert!(harness.model.can_undo_simulation_setup());
    let _ = harness.model.undo_simulation_setup();
    assert!(
        definitions(&harness)
            .iter()
            .any(|definition| definition.measurement == "gain")
    );
}
