//! Corners: a run-set sweep and a corner family both fill it, the head names
//! every point without a legend, Transpose and Failing only rearrange the
//! same cells, a selection is the same cell however the rows are sorted,
//! every colour is the sheet's, the turned table groups its points and pins
//! each specification's worst, least and greatest value, and the inspector
//! states each specification while no point is selected.

use egui::{Color32, Event, Modifiers, PointerButton, Pos2};

use super::super::raster::{
    PageGeometry, VerifyStage, limit, page_input, page_pass, refresh_verification, seed_corner,
    seed_run_set, set_limits,
};
use super::layout::last_layout;
use super::*;
use crate::ui::widgets::table::{Group, Selection, Sort, SortDirection};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

const PROCESSES: [&str; 5] = ["TT", "SS", "FF", "SF", "FS"];
const SUPPLIES: [f64; 3] = [1.62, 1.8, 1.98];
const TEMPERATURES: [f64; 3] = [-40.0, 27.0, 125.0];

/// A run set's sweep of `processes` × `supplies` × `temperatures`, with no
/// corner analysis, open on Corners.
fn run_set_app(
    processes: &[&str],
    supplies: &[f64],
    temperatures: &[f64],
) -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    seed_run_set(&mut harness.model, processes, supplies, temperatures);
    harness.open(VerificationPage::Corners);
    // These tests start from a point a row, as Transpose arranges the table.
    harness.state.verification.corners_by_point = true;
    harness
}

/// The seven-corner family run, open on Corners.
fn corner_app() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    harness.open(VerificationPage::Corners);
    // These tests start from a point a row, as Transpose arranges the table.
    harness.state.verification.corners_by_point = true;
    harness
}

fn sheet(harness: &FeatureHarness<SimulateFeature>) -> &Sheet {
    harness
        .model
        .simulation
        .verification_sheet()
        .expect("the fixture judged its run")
}

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx
}

/// One frame of the open page over `events`.
fn frame(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
    events: Vec<Event>,
) -> (egui::FullOutput, PageGeometry) {
    page_pass(ctx, page_input(events), |ui| harness.draw(ui))
}

/// The page laid out until it settles.
fn settled(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
) -> (egui::FullOutput, PageGeometry) {
    let _ = frame(ctx, harness, Vec::new());
    let _ = frame(ctx, harness, Vec::new());
    frame(ctx, harness, Vec::new())
}

/// Every run of words the frame painted, with its colour.
fn painted(output: &egui::FullOutput) -> Vec<(String, Color32)> {
    fn walk(shape: &egui::Shape, words: &mut Vec<(String, Color32)>) {
        match shape {
            egui::Shape::Text(text) => {
                words.push((text.galley.text().to_owned(), text.fallback_color));
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, words);
                }
            }
            _ => {}
        }
    }
    let mut words = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut words);
    }
    words
}

fn click(pos: Pos2) -> Vec<Event> {
    let edge = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), edge(true), edge(false)]
}

fn right_click(pos: Pos2) -> Vec<Event> {
    let edge = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Secondary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), edge(true), edge(false)]
}

/// The text the frame put on the clipboard.
fn copied(output: &egui::FullOutput) -> Option<String> {
    output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
}

/// The toolbar's line, as it was painted.
fn summary_words(output: &egui::FullOutput) -> Option<String> {
    painted(output)
        .into_iter()
        .map(|(words, _)| words)
        .find(|words| words.contains(" points \u{00b7} "))
}

#[test]
fn a_run_set_sweep_with_no_corner_analysis_fills_corners() {
    let mut harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    assert!(
        harness.model.simulation.active_run().is_some_and(|run| run
            .analyses
            .iter()
            .all(|analysis| analysis.analysis_type != crate::state::AnalysisType::Corner)),
        "the run holds no corner analysis"
    );
    let sheet = sheet(&harness);
    assert_eq!(sheet.points.len(), 18);
    assert_eq!(
        sheet.axes,
        [
            PointAxis::Sections,
            PointAxis::Supply,
            PointAxis::Temperature
        ]
    );
    assert_eq!(
        corners_summary(sheet),
        Summary::failing("18 points \u{00b7} 1 fails at SS 1.62 V 125 \u{00b0}C")
    );

    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let ctx = context();
    let (output, geometry) = settled(&ctx, &mut harness);
    assert_eq!(
        geometry.all("table.row").len(),
        2,
        "gain and supply current"
    );
    assert_eq!(geometry.all("table.band").len(), 2, "process and supply");
    assert!(geometry.one("empty").is_none());
    assert!(geometry.one("toolbar.summary").is_some());
    assert_eq!(
        summary_words(&output).as_deref(),
        Some("18 points \u{00b7} 1 fails at SS 1.62 V 125 \u{00b0}C")
    );
    let words = painted(&output);
    assert!(
        words
            .iter()
            .any(|(words, _)| words == "Nominal 27 \u{00b0}C"),
        "the nominal point's head carries the mark"
    );
}

#[test]
fn a_corner_family_fills_corners_too() {
    let mut harness = corner_app();
    let sheet = sheet(&harness);
    assert_eq!(sheet.points.len(), 7);
    assert_eq!(sheet.rows.len(), 4);
    assert!(
        sheet.points.iter().all(|point| !point.nominal),
        "a corner family names no nominal point"
    );
    let heads = point_heads(sheet);
    assert_eq!(heads.bands.len(), 2);
    assert_eq!(
        heads.bands[0]
            .iter()
            .map(|span| (span.label.as_str(), span.first, span.last))
            .collect::<Vec<_>>(),
        [
            ("TT", 2, 2),
            ("SS", 3, 4),
            ("FF", 5, 6),
            ("SF", 7, 7),
            ("FS", 8, 8)
        ]
    );
    assert_eq!(
        heads.heads,
        [
            "27 \u{00b0}C",
            "125 \u{00b0}C",
            "\u{2212}40 \u{00b0}C",
            "125 \u{00b0}C",
            "\u{2212}40 \u{00b0}C",
            "27 \u{00b0}C",
            "27 \u{00b0}C"
        ]
    );
    assert_eq!(
        corners_summary(sheet),
        Summary::failing("7 points \u{00b7} 1 fails at SS 1.62 V 125 \u{00b0}C")
    );
    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let ctx = context();
    let (_, geometry) = settled(&ctx, &mut harness);
    assert_eq!(geometry.all("table.row").len(), 4);
}

/// Forty-five points read without a legend: the process band spans its nine
/// columns, the supply band runs of equal neighbours that never cross a
/// process, and the head row the temperature.
#[test]
fn five_by_three_by_three_heads_merge_equal_neighbours() {
    let harness = run_set_app(&PROCESSES, &SUPPLIES, &TEMPERATURES);
    let sheet = sheet(&harness);
    assert_eq!(sheet.points.len(), 45);
    let heads = point_heads(sheet);
    assert_eq!(heads.bands.len(), 2);
    let processes = &heads.bands[0];
    assert_eq!(
        processes
            .iter()
            .map(|span| (span.label.as_str(), span.last - span.first + 1))
            .collect::<Vec<_>>(),
        PROCESSES.map(|process| (process, 9)),
        "one span of nine per process"
    );
    assert_eq!(processes[0].first, LEADING);
    let supplies = &heads.bands[1];
    assert_eq!(
        supplies.len(),
        16,
        "three supplies per process, and the nominal supply split off"
    );
    for span in supplies {
        assert!(
            processes
                .iter()
                .any(|process| process.first <= span.first && span.last <= process.last),
            "{span:?} crosses a process"
        );
    }
    assert!(supplies.iter().all(|span| span.label.ends_with(" V")));
    assert_eq!(heads.heads.len(), 45);
    assert_eq!(heads.heads[0], "Nominal 27 \u{00b0}C");
    assert!(heads.heads[1..].iter().all(|head| {
        ["\u{2212}40 \u{00b0}C", "27 \u{00b0}C", "125 \u{00b0}C"].contains(&head.as_str())
    }));
}

/// Five hundred points: the page names them and measures its columns once
/// for each sheet, arrangement and filter, and makes only the rows that show.
#[test]
fn a_large_sweep_is_laid_out_once_and_only_its_rows_in_view_are_made() {
    let supplies = (0..10)
        .map(|index| 1.62 + 0.04 * f64::from(index))
        .collect::<Vec<_>>();
    let temperatures = (0..10)
        .map(|index| 125.0 - 15.0 * f64::from(index))
        .collect::<Vec<_>>();
    let mut harness = run_set_app(&PROCESSES, &supplies, &temperatures);
    let ctx = context();
    let _ = settled(&ctx, &mut harness);
    let drawn = last_layout(&ctx).expect("the page laid its table out");
    assert_eq!(drawn.order.len(), 500);
    assert!(
        (1..80).contains(&drawn.rows_made()),
        "{} of 500 rows were made",
        drawn.rows_made()
    );
    let _ = frame(&ctx, &mut harness, Vec::new());
    let again = last_layout(&ctx).expect("a layout");
    assert!(std::sync::Arc::ptr_eq(&drawn, &again), "nothing changed");

    // The filter, the arrangement and another sheet each need their own.
    harness.state.verification.corners_failing_only = true;
    let _ = frame(&ctx, &mut harness, Vec::new());
    let failing = last_layout(&ctx).expect("a layout");
    assert_eq!(failing.order.len(), 1, "SS at 1.62 V and 125 \u{00b0}C");
    harness.state.verification.corners_failing_only = false;
    harness.state.verification.corners_by_point = false;
    let _ = settled(&ctx, &mut harness);
    let transposed = last_layout(&ctx).expect("a layout");
    assert_eq!((transposed.order.len(), transposed.rows_made()), (2, 2));
    assert_eq!(transposed.columns.len(), LEADING + 500);
    set_limits(
        &mut harness.model,
        vec![limit("gain", Some(41.0), None, "dB")],
    );
    refresh_verification(&mut harness.model);
    let _ = frame(&ctx, &mut harness, Vec::new());
    assert_eq!(last_layout(&ctx).expect("a layout").order.len(), 1);
}

/// A run that varies one coordinate has no band: the head row says it all.
#[test]
fn one_varying_axis_has_no_band() {
    let mut harness = run_set_app(&["TT"], &[1.8], &TEMPERATURES);
    let sheet = sheet(&harness);
    assert_eq!(sheet.axes, [PointAxis::Temperature]);
    let heads = point_heads(sheet);
    assert!(heads.bands.is_empty());
    assert_eq!(
        heads.heads,
        [
            "Nominal 27 \u{00b0}C",
            "\u{2212}40 \u{00b0}C",
            "125 \u{00b0}C"
        ]
    );
    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let ctx = context();
    let (_, geometry) = settled(&ctx, &mut harness);
    assert!(geometry.one("table.band").is_none());
    let toolbar = geometry.one("toolbar").expect("toolbar");
    let head = geometry.one("table.head").expect("head");
    assert_eq!(head.top(), toolbar.bottom());
}

#[test]
fn transpose_and_failing_only_rearrange_the_same_cells() {
    let mut harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    let sheet = sheet(&harness);
    assert_eq!(shown_specifications(sheet, false), [0, 1]);
    assert_eq!(
        shown_specifications(sheet, true),
        [0],
        "supply current is near its ceiling, not over it"
    );
    assert_eq!(shown_points(sheet, false).len(), 18);
    let failing = shown_points(sheet, true);
    assert_eq!(failing.len(), 1);
    assert_eq!(sheet.points[failing[0]].label, "SS 1.62 V 125 \u{00b0}C");
    assert_eq!(point_status(sheet, failing[0]), Some(CellStatus::Fail));
    let nominal = sheet.points.iter().position(|point| point.nominal);
    assert_eq!(nominal, Some(0));

    let ctx = context();
    let rows = |harness: &mut FeatureHarness<SimulateFeature>, transposed: bool, failing_only| {
        harness.state.verification.corners_by_point = !transposed;
        harness.state.verification.corners_failing_only = failing_only;
        let (_, geometry) = settled(&ctx, harness);
        (
            geometry.all("table.row").len(),
            geometry.all("table.band").len(),
        )
    };
    assert_eq!(
        rows(&mut harness, false, false),
        (18, 0),
        "a point per row, and no band over the specifications"
    );
    assert_eq!(rows(&mut harness, false, true), (1, 0));
    assert_eq!(rows(&mut harness, true, false), (2, 2));
    assert_eq!(rows(&mut harness, true, true), (1, 2));
}

/// The toolbar's Transpose turns the table and keeps the selected cell: the
/// same specification at the same point.
#[test]
fn transposing_keeps_the_selected_cell() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    assert!(
        harness.state.verification.corners_by_point,
        "Corners opens with a point a row"
    );
    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let point = sheet(&harness)
        .points
        .iter()
        .position(|point| point.label == "SS 1.62 V 125 \u{00b0}C")
        .expect("the slow corner");
    harness.state.verification.corners_table.selection = Some(Selection {
        row: 0,
        key: Some(RowKey::Number(0)),
        column: Some(LEADING + point),
    });
    assert_eq!(
        selected_point(sheet(&harness), &harness.state.verification),
        Some(SelectedPoint {
            point,
            row: Some(0)
        })
    );
    let ctx = context();
    let (_, geometry) = settled(&ctx, &mut harness);
    // The toolbar lays its actions out right to left; Transpose is the first.
    let transpose = geometry
        .all("toolbar.action")
        .into_iter()
        .min_by(|left, right| left.left().total_cmp(&right.left()))
        .expect("Transpose stands on the row");
    let _ = frame(&ctx, &mut harness, click(transpose.center()));
    assert!(
        harness.state.verification.corners_by_point,
        "Transpose turns the table back to a point a row"
    );
    let selection = harness
        .state
        .verification
        .corners_table
        .selection
        .clone()
        .expect("the selection survives");
    assert_eq!(selection.key, Some(RowKey::Number(point as u64)));
    assert_eq!(
        selected_point(sheet(&harness), &harness.state.verification),
        Some(SelectedPoint {
            point,
            row: Some(0)
        })
    );
}

/// Sorting a transposed column moves the rows within their section, and the
/// selection follows its point rather than its place.
#[test]
fn sorting_a_transposed_column_keeps_the_selected_point() {
    let mut harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    let sheet_now = sheet(&harness);
    let slow = sheet_now
        .points
        .iter()
        .position(|point| point.label == "SS 1.62 V 125 \u{00b0}C")
        .expect("the slow corner");
    assert_ne!(slow, 0);
    let gain = point_leading(sheet_now);
    harness.state.verification.corners_table.selection = Some(Selection {
        row: slow,
        key: Some(RowKey::Number(slow as u64)),
        column: Some(gain),
    });
    harness.state.verification.corners_table.sort = Some(Sort {
        column: gain,
        direction: SortDirection::Ascending,
    });
    let ctx = context();
    let (_, geometry) = settled(&ctx, &mut harness);
    let selection = harness
        .state
        .verification
        .corners_table
        .selection
        .clone()
        .expect("the selection survives the sort");
    assert_eq!(selection.key, Some(RowKey::Number(slow as u64)));
    let rows = geometry.all("table.row");
    assert_eq!(
        geometry.one("table.selected").map(|row| row.top()),
        rows.get(1).map(|row| row.top()),
        "the lowest gain sorts first among the sweep's points, under the nominal \
         point's section, and the selection moved with it"
    );
    assert_eq!(
        selected_point(sheet(&harness), &harness.state.verification),
        Some(SelectedPoint {
            point: slow,
            row: Some(0)
        })
    );
}

/// A limit that fails under a waiver is not one Corners calls failing, and a
/// specification nothing measured is not one it leaves out: the page, its
/// cells and the navigator's row state the counts Specifications states.
#[test]
fn a_waived_failure_and_a_specification_nothing_measured_are_both_counted() {
    use crate::ui::widgets::Problem;
    use crate::workbench::docks::navigator::verify::{FlowMark, verification_flow_presentation};

    let mut harness = corner_app();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let content = &mut harness.model.workspace.content;
    let mut definitions = content
        .ensure_active_plan_data(plan_id)
        .specification_definitions
        .clone();
    for definition in &mut definitions {
        match definition.measurement.as_str() {
            // 39.4 dB at one corner is under the 40 dB floor.
            "gain" => {
                definition.waiver = Some(rspice_results::specification::SpecificationWaiver {
                    owner: "Analogue".to_owned(),
                    reference: "ECO 12".to_owned(),
                    rationale: "Accepted for this mask".to_owned(),
                });
            }
            "pm" => definition.measurement = "phase_margin".to_owned(),
            _ => {}
        }
    }
    content.replace_active_specification_definitions(plan_id, definitions);
    refresh_verification(&mut harness.model);

    let line = corners_line(sheet(&harness));
    assert!(line.starts_with("7 points"), "{line}");
    assert!(
        line.ends_with("1 not measured \u{b7} 1 waived") && !line.contains("fail"),
        "{line}"
    );
    let gain = &sheet(&harness).rows[0];
    let under = format!("{:?}", value_cell(gain, &gain.cells[1]));
    assert!(
        under.contains("39.4 dB") && under.contains("Waived under ECO 12\""),
        "{under}"
    );

    let flow =
        verification_flow_presentation(&harness.model, &harness.state, VerificationPage::Corners);
    assert_eq!(flow.mark, FlowMark::Problem(Problem::Warning));
    assert_eq!(flow.result, "7 points");
    assert_eq!(flow.sentence, line);
}

/// The view inks a cell by the sheet's status for it and nothing else: with
/// a guard band on gain, values above the bare 40 dB floor fail, which only
/// the sheet can know.
#[test]
fn every_colour_is_the_sheets_status() {
    let mut harness = corner_app();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let content = &mut harness.model.workspace.content;
    let mut definitions = content
        .ensure_active_plan_data(plan_id)
        .specification_definitions
        .clone();
    let gain = definitions
        .iter_mut()
        .find(|definition| definition.measurement == "gain")
        .expect("the plan limits gain");
    gain.guard_band = Some(2.5);
    content.replace_active_specification_definitions(plan_id, definitions);
    refresh_verification(&mut harness.model);
    let row = &sheet(&harness).rows[0];
    assert_eq!(row.guard_band, 2.5);
    assert_eq!(
        row.cells.iter().map(|cell| cell.status).collect::<Vec<_>>(),
        [
            CellStatus::Fail,
            CellStatus::Fail,
            CellStatus::Near,
            CellStatus::Near,
            CellStatus::Near,
            CellStatus::Fail,
            CellStatus::Near
        ],
        "42.3 and 42.4 dB clear the floor but not its guard band, and the rest \
         are within a twentieth of 42.5 dB"
    );

    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let ctx = context();
    let (output, _) = settled(&ctx, &mut harness);
    let t = crate::ui::tokens::Tokens::get(&ctx);
    let words = painted(&output);
    let inks = |shown: &str| {
        words
            .iter()
            .filter(|(words, _)| words == shown)
            .map(|(_, colour)| *colour)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        inks("42.3 dB"),
        [t.color.err],
        "fails only by its guard band"
    );
    assert_eq!(inks("39.4 dB"), [t.color.err]);
    assert_eq!(inks("52.3 deg"), [t.color.text], "a pass is neutral");
    assert_eq!(inks("47 deg"), [t.color.warn], "near its floor");
}

/// A point outside a specification's scope reads "n/a" in the faint
/// register; a pass reads its value.
#[test]
fn a_point_outside_the_scope_reads_not_applicable() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.8], &[27.0, 125.0]);
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let mut idd = super::super::raster::limit("idd", None, Some(1.2e-3), "A");
    idd.scope = crate::state::SpecPointScope::Nominal;
    harness.model.workspace.content.replace_active_specs(
        plan_id,
        vec![
            super::super::raster::limit("gain", Some(40.0), None, "dB"),
            idd,
        ],
    );
    refresh_verification(&mut harness.model);
    let row = &sheet(&harness).rows[1];
    assert_eq!(row.cells[0].status, CellStatus::Pass);
    assert!(
        row.cells[1..]
            .iter()
            .all(|cell| cell.status == CellStatus::Excluded)
    );
    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let ctx = context();
    let (output, _) = settled(&ctx, &mut harness);
    let t = crate::ui::tokens::Tokens::get(&ctx);
    let words = painted(&output);
    assert_eq!(
        words
            .iter()
            .filter(|(words, colour)| words == "n/a" && *colour == t.color.text_faint)
            .count(),
        3
    );
}

/// The value of a family Results was asked to draw, and whether the run was
/// brought in front of any document to draw it.
fn asked_of_results(
    harness: &mut FeatureHarness<SimulateFeature>,
) -> (Option<ShowFamilyValue>, bool) {
    use crate::workbench::framework::command_registry::ids;
    use crate::workbench::framework::feature::Execute;
    let value = harness.wb.outbox.take::<ShowFamilyValue>();
    let mut executed = std::iter::from_fn(|| harness.wb.outbox.take::<Execute>());
    (
        value,
        executed.any(|execute| execute.0 == ids::OPEN_RUN_IN_RESULTS),
    )
}

/// Double-clicking a cell opens the analysis that gave its value: a run-set
/// point's own analysis whole, or a corner table's on the value, at its point.
#[test]
fn a_cell_opens_its_analysis_and_point_in_results() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.8], &[27.0, 125.0]);
    let sheet_now = sheet(&harness);
    let point = 2;
    let evidence = sheet_now.rows[0].cells[point]
        .evidence
        .expect("an analysis gave the value");
    assert_eq!(evidence.sample, None);
    let analysis = &harness.model.simulation.active_run().expect("run").analyses[evidence.analysis];
    assert_eq!(
        analysis
            .provenance()
            .and_then(|provenance| provenance.pvt_point())
            .map(crate::state::AnalysisResultPvtPoint::sections),
        sheet_now.points[point].sections.as_deref()
    );
    open_in_results(&mut harness.cx(), evidence, "gain");
    assert_eq!(
        harness.model.simulation.view.active_analysis_idx,
        Some(evidence.analysis)
    );
    assert_eq!(
        harness.wb.workspace,
        crate::workbench::state::Workspace::Results
    );
    assert_eq!(
        asked_of_results(&mut harness),
        (None, true),
        "a run-set point is a whole analysis"
    );

    let mut harness = corner_app();
    let evidence = sheet(&harness).rows[0].cells[3]
        .evidence
        .expect("the family gave the value");
    assert_eq!(evidence.sample, Some(3));
    open_in_results(&mut harness.cx(), evidence, "gain");
    assert_eq!(
        asked_of_results(&mut harness),
        (
            Some(ShowFamilyValue {
                output: Some("gain".to_owned()),
                row: Some(3),
            }),
            true
        )
    );
}

/// A cell whose point gave no result keeps Open in Results in its row menu,
/// greyed, and a press on it says why and opens nothing.
#[test]
fn a_cell_with_no_result_is_greyed_with_why() {
    let ctx = context();
    let harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    let mut judged = sheet(&harness).clone();
    judged.rows[0].cells[0].evidence = None;
    let mut asked = Some(ContextRequest {
        cell: crate::ui::widgets::table::CellRef {
            row: 0,
            column: None,
        },
        position: egui::pos2(40.0, 40.0),
    });
    let mut draw = |events: Vec<Event>| {
        page_pass(&ctx, page_input(events), |ui| {
            let run = harness.model.simulation.active_run();
            let at = |_| Some((0, 0));
            let taken = cell_menu(ui, "test", asked.take(), (run, &judged), at);
            assert_eq!(taken, None);
        })
    };
    let _ = draw(Vec::new());
    let (_, geometry) = draw(Vec::new());
    let item = geometry
        .one("menu.0")
        .expect("the menu's first item")
        .center();
    // A mouse's press and its release come in frames of their own.
    let mut press = click(item);
    let release = press.split_off(press.len() - 1);
    let _ = draw(press);
    let _ = draw(release);
    let (output, _) = draw(Vec::new());
    let words = painted(&output);
    assert!(
        words
            .iter()
            .any(|(words, _)| words == "This point has no result to open."),
        "{words:?}"
    );
}

/// The inspector states the selected cell's point and what it gave.
#[test]
fn the_selected_cell_states_its_point_value_margin_and_analysis() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    // Transposed: a specification a row, the points across.
    harness.state.verification.corners_by_point = false;
    let point = sheet(&harness)
        .points
        .iter()
        .position(|point| point.label == "SS 1.62 V 125 \u{00b0}C")
        .expect("the slow corner");
    harness.state.verification.corners_table.selection = Some(Selection {
        row: 0,
        key: Some(RowKey::Number(0)),
        column: Some(LEADING + point),
    });
    let facts = corners_facts(&harness.model, &harness.state.verification);
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].title, "gain");
    assert_eq!(facts[1].title, "SS 1.62 V 125 \u{00b0}C");
    assert_eq!(
        facts[1].rows[facts[1].rows.len() - 4..],
        [
            ("Model sections".to_owned(), "SS".to_owned()),
            ("Supply".to_owned(), "1.62 V".to_owned()),
            ("Temperature".to_owned(), "125 \u{00b0}C".to_owned()),
            ("Nominal".to_owned(), "No".to_owned()),
        ]
    );
    let value = |label: &str| {
        facts[1]
            .rows
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(value("Value"), Some("39.4 dB"));
    let margin = sheet(&harness).rows[0].cells[point]
        .signed_margin
        .expect("a judged value has a margin");
    assert!(margin < 0.0);
    assert_eq!(value("Margin"), Some("\u{2212}0.6 dB"));
    assert_eq!(value("Status"), Some("Fail"));
    assert_eq!(value("Analysis"), Some("Transient"));
}

/// The file holds the sheet as the page shows it: values at full precision,
/// every coordinate of a point in its head.
#[test]
fn the_exported_file_is_the_sheet_as_shown() {
    let harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    let sheet = sheet(&harness);
    let transposed = corners_csv(sheet, true, false);
    let lines = transposed.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with(
        "Specification,Unit,Limit,Min,Max,TT \u{00b7} 1.8 V \u{00b7} 27 \u{00b0}C (nominal),"
    ));
    assert!(lines[1].starts_with("gain,dB,\u{2265} 40 dB,39.4,"));
    let failing = corners_csv(sheet, true, true);
    assert_eq!(failing.lines().count(), 2, "only gain fails");
    let points = corners_csv(sheet, false, true);
    let lines = points.lines().collect::<Vec<_>>();
    assert_eq!(
        lines[0],
        "Point,Model sections,Supply,Temperature,Status,gain (dB),idd (A)"
    );
    assert_eq!(lines.len(), 2);
    assert!(lines[1].starts_with(
        "SS \u{00b7} 1.62 V \u{00b7} 125 \u{00b0}C,SS,1.62 V,125 \u{00b0}C,Fail,39.4,"
    ));
}

/// Fewer than two points is one line under the toolbar with the action that
/// adds corners; no run at all says so too.
#[test]
fn one_point_is_one_line_and_the_run_set() {
    let ctx = context();
    let mut harness = run_set_app(&["TT"], &[1.8], &[27.0]);
    assert_eq!(sheet(&harness).points.len(), 1);
    let (output, geometry) = settled(&ctx, &mut harness);
    let toolbar = geometry.one("toolbar").expect("toolbar");
    let empty = geometry.one("empty").expect("one line");
    assert_eq!(empty.top(), toolbar.bottom());
    assert!(geometry.one("table.head").is_none());
    assert!(geometry.one("toolbar.summary").is_none());
    assert!(geometry.all("toolbar.action").is_empty());
    let words = painted(&output);
    assert!(words.iter().any(|(words, _)| words
        == "This run solved one point. Add rows on Corners & sweeps to verify across corners."));
    assert!(
        words
            .iter()
            .any(|(words, _)| words == "Open Corners & sweeps")
    );

    let mut empty = SimulateTestHost::harness();
    empty.open(VerificationPage::Corners);
    let (_, geometry) = settled(&ctx, &mut empty);
    assert!(geometry.one("empty").is_some());
    assert!(geometry.one("table.head").is_none());
}

/// Turned, a point's row holds each coordinate as a value alone under the
/// axis's head, its unit muted where the axis has one, and the nominal
/// point says so in the Corner column rather than in front of a value.
#[test]
fn a_transposed_row_holds_values_alone_and_the_nominal_mark_under_corner() {
    use rspice_results::provenance::{AnalysisResultSweptAxis, AnalysisResultSweptValue};

    let mut harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    let sheet = sheet(&harness);
    let axes = point_axes(sheet);
    assert_eq!(axes.first(), Some(&PointAxis::Corner));
    assert_eq!(point_leading(sheet), axes.len() + 1);
    let nominal = sheet
        .points
        .iter()
        .find(|point| point.nominal)
        .expect("the run's nominal point");
    let words = |point: &Point| {
        axes.iter()
            .map(|axis| coordinate_cell(point, axis).text)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        words(nominal),
        ["Nominal", "TT", "1.8 V", "27 \u{00b0}C"],
        "{axes:?}"
    );
    let slow = sheet
        .points
        .iter()
        .find(|point| point.label == "SS 1.62 V 125 \u{00b0}C")
        .expect("the slow corner");
    assert_eq!(words(slow), ["", "SS", "1.62 V", "125 \u{00b0}C"]);

    let mut swept = slow.clone();
    swept.corner = Some("hot_heavy".to_owned());
    swept.swept_values = vec![AnalysisResultSweptValue {
        axis: AnalysisResultSweptAxis::Parameter,
        name: "rload".to_owned(),
        value: "1k".to_owned(),
    }];
    let rload = PointAxis::Swept {
        axis: AnalysisResultSweptAxis::Parameter,
        name: "rload".to_owned(),
    };
    assert_eq!(coordinate_cell(&swept, &rload).text, "1k");
    assert_eq!(
        coordinate_cell(&swept, &PointAxis::Corner).text,
        "hot_heavy"
    );

    let ctx = context();
    let (output, _) = settled(&ctx, &mut harness);
    let painted = painted(&output);
    assert!(
        painted.iter().any(|(words, _)| words == "Nominal"),
        "the nominal mark is painted on its own"
    );
    assert!(
        !painted
            .iter()
            .any(|(words, _)| words.starts_with("Nominal ")),
        "no coordinate carries the nominal mark: {painted:?}"
    );
}

/// A whole point selected in the turned table states every condition it was
/// solved at, one the table has no column for among them, then what it gave
/// each specification against its limit and by its margin, a fact row each.
#[test]
fn a_selected_point_states_its_conditions_and_every_value_limit_and_margin() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[125.0]);
    let point = point_at(sheet(&harness), "SS", 1.62, 125.0);
    assert!(
        !point_axes(sheet(&harness)).contains(&PointAxis::Temperature),
        "one temperature: no column for it"
    );
    harness.state.verification.corners_table.selection = Some(Selection {
        row: 0,
        key: Some(RowKey::Number(point as u64)),
        column: Some(0),
    });
    let facts = corners_facts(&harness.model, &harness.state.verification);
    assert_eq!(facts.len(), 2, "{facts:?}");
    assert_eq!(
        facts[0].rows,
        [
            ("Model sections".to_owned(), "SS".to_owned()),
            ("Supply".to_owned(), "1.62 V".to_owned()),
            ("Temperature".to_owned(), "125 \u{00b0}C".to_owned()),
            ("Nominal".to_owned(), "No".to_owned()),
        ]
    );
    assert_eq!(facts[1].title, "Values");
    let sheet = sheet(&harness);
    let expected = sheet
        .rows
        .iter()
        .map(|row| {
            let words = reading_words(row, &row.cells[point]).expect("each specification measured");
            (row.name.clone(), words)
        })
        .collect::<Vec<_>>();
    assert_eq!(facts[1].rows, expected);
    assert_eq!(
        facts[1].rows[0],
        (
            "gain".to_owned(),
            "39.4 dB: 0.6 dB over \u{2265} 40 dB".to_owned()
        )
    );
}

/// A point is judged by the specifications the status bar counts and by
/// nothing else: points fail where a counted specification fails, and a
/// point none of whose specifications has a limit has a blank Status, as
/// the status bar counts none of them.
#[test]
fn a_point_is_judged_by_the_specifications_the_status_bar_counts() {
    let mut harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    let statuses = |sheet: &Sheet| {
        (0..sheet.points.len())
            .map(|point| point_status(sheet, point))
            .collect::<Vec<_>>()
    };
    let judged = sheet(&harness);
    assert!(
        judged.summary.counts.fail > 0,
        "{:?}",
        judged.summary.counts
    );
    let limited = statuses(judged);
    assert!(limited.iter().all(Option::is_some), "{limited:?}");
    assert!(limited.contains(&Some(CellStatus::Fail)));

    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    harness.model.workspace.content.replace_active_specs(
        plan_id,
        vec![
            super::super::raster::limit("gain", None, None, "dB"),
            super::super::raster::limit("idd", None, None, "A"),
        ],
    );
    refresh_verification(&mut harness.model);
    let tracked = sheet(&harness);
    assert_eq!(
        tracked.summary.counts.judged(),
        0,
        "the status bar counts no specification"
    );
    assert!(statuses(tracked).iter().all(Option::is_none));
}

/// The turned table lists the nominal point first, then the named corners,
/// then the sweep's points, each run under its band in the sheet's order; a
/// run with no point shown has no band.
#[test]
fn the_turned_table_groups_the_nominal_point_the_named_corners_then_the_sweep() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    let mut named = sheet(&harness).clone();
    let nominal = named
        .points
        .iter()
        .position(|point| point.nominal)
        .expect("the run's nominal point");
    let swept = (0..named.points.len())
        .filter(|point| *point != nominal)
        .collect::<Vec<_>>();
    let (hot, cold) = (swept[4], swept[1]);
    named.points[hot].corner = Some("hot_heavy".to_owned());
    named.points[cold].corner = Some("cold_light".to_owned());
    let all = (0..named.points.len()).collect::<Vec<_>>();
    let grouped::Grouping { order, groups } = grouped::grouping(&named, &all);
    let rest = swept
        .iter()
        .copied()
        .filter(|point| ![hot, cold].contains(point));
    let expected = [nominal, cold, hot]
        .into_iter()
        .chain(rest)
        .collect::<Vec<_>>();
    assert_eq!(order, expected);
    assert_eq!(
        groups,
        [
            Group::new("Nominal", 0),
            Group::new("Corners", 1),
            Group::new("Sweep points", 3),
        ]
    );
    let grouped::Grouping { order, groups } = grouped::grouping(&named, &[hot, swept[0]]);
    assert_eq!(order, [hot, swept[0]]);
    assert_eq!(
        groups,
        [Group::new("Corners", 0), Group::new("Sweep points", 1)],
        "no nominal point shown, no Nominal band"
    );

    let ctx = context();
    let (output, geometry) = settled(&ctx, &mut harness);
    let painted = painted(&output);
    for band in ["Nominal", "Sweep points"] {
        assert!(
            painted.iter().any(|(words, _)| words == band),
            "{band}: {painted:?}"
        );
    }
    assert_eq!(
        geometry.all("table.band").len(),
        0,
        "one head row, no band row"
    );
}

/// A specification's head states its limit under its name.
#[test]
fn a_specifications_head_states_its_limit() {
    let mut harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    let ctx = context();
    let (output, _) = settled(&ctx, &mut harness);
    let painted = painted(&output);
    for row in &sheet(&harness).rows {
        let limit = limit_text(row);
        assert!(!limit.is_empty(), "{} has a limit", row.name);
        assert!(
            painted.iter().any(|(words, _)| *words == limit),
            "{limit}: {painted:?}"
        );
    }
}

/// The point of a run-set sweep at `process`, `volts` and `celsius`.
fn point_at(sheet: &Sheet, process: &str, volts: f64, celsius: f64) -> usize {
    sheet
        .points
        .iter()
        .position(|point| {
            point.sections.as_deref() == Some(process)
                && point.supply_voltage == Some(volts)
                && point.temperature_celsius == Some(celsius)
        })
        .expect("the sweep solved the point")
}

/// A value's hover states it in full, then how far inside or over its limit
/// it is, inside as a share of the limit too, and says so where it is near;
/// the plain arrangement's cells and the turned one's hover alike.
#[test]
fn a_value_states_its_limit_and_its_margin_on_hover() {
    let harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    let sheet = sheet(&harness);
    let (gain, idd) = (&sheet.rows[0], &sheet.rows[1]);
    let slow = point_at(sheet, "SS", 1.62, 125.0);
    let fast = point_at(sheet, "FF", 1.98, 125.0);
    let typical = point_at(sheet, "TT", 1.8, 27.0);
    assert_eq!(gain.cells[slow].status, CellStatus::Fail);
    assert_eq!(
        reading_words(gain, &gain.cells[slow]).as_deref(),
        Some("39.4 dB: 0.6 dB over \u{2265} 40 dB")
    );
    assert_eq!(idd.cells[fast].status, CellStatus::Near);
    assert_eq!(
        reading_words(idd, &idd.cells[fast]).as_deref(),
        Some("1.16 mA: 40 \u{00b5}A inside \u{2264} 1.2 mA (3.3 %), near its limit")
    );
    assert_eq!(idd.cells[typical].status, CellStatus::Pass);
    let typical_words = reading_words(idd, &idd.cells[typical]).expect("a value");
    let value = idd.cells[typical].value.expect("a value");
    assert!(
        typical_words.starts_with(&format!("{}: ", format_value(value, &idd.unit)))
            && typical_words.ends_with(" inside \u{2264} 1.2 mA (33 %)"),
        "a passing value states its share of the limit and nothing of being near: \
         {typical_words}"
    );
}

/// The right panel states one specification's answer across the run: the
/// first failing one's while nothing is selected, and the one whose row or
/// column is.
#[test]
fn the_panel_states_the_selected_specifications_answer() {
    let mut harness = run_set_app(&["TT", "SS", "FF"], &SUPPLIES, &[27.0, 125.0]);
    assert!(harness.state.verification.corners_table.selection.is_none());
    let facts = corners_facts(&harness.model, &harness.state.verification);
    let titles = |facts: &[FactSection]| {
        facts
            .iter()
            .map(|facts| facts.title.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&facts), ["gain"], "gain is the one that fails");
    let gain = sheet(&harness).rows[0].clone();
    let worst = gain.worst.as_ref().expect("gain has a worst");
    let (low, high) = extremes(&gain).expect("every point measured");
    let row = |label: &str, value: String| (label.to_owned(), value);
    assert_eq!(
        facts[0].rows,
        [
            row(
                "Worst",
                format_value(worst.value.expect("a value"), &gain.unit)
            ),
            row("Worst at", "SS 1.62 V 125 \u{00b0}C".to_owned()),
            row("Min", format_value(low, &gain.unit)),
            row("Max", format_value(high, &gain.unit)),
            row("Limit", limit_text(&gain)),
            row("Passing", "17 of 18".to_owned()),
        ]
    );
    // The row of a specification, chosen by its name.
    harness.state.verification.corners_by_point = false;
    harness.state.verification.corners_table.selection = Some(Selection {
        row: 1,
        key: Some(RowKey::Number(1)),
        column: Some(0),
    });
    let facts = corners_facts(&harness.model, &harness.state.verification);
    assert_eq!(titles(&facts), ["idd"]);
    // A cell of its column, with the point it is at.
    harness.state.verification.corners_by_point = true;
    harness.state.verification.corners_table.selection = Some(Selection {
        row: 0,
        key: Some(RowKey::Number(0)),
        column: Some(point_leading(sheet(&harness)) + 1),
    });
    let facts = corners_facts(&harness.model, &harness.state.verification);
    assert_eq!(titles(&facts)[0], "idd");
    assert_eq!(facts.len(), 2);
}

/// The points table's first point, the nominal one, and the centre of its
/// cell under specification `spec`, once the page has settled.
fn nominal_cell(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
    spec: usize,
) -> (usize, Pos2) {
    let (_, geometry) = settled(ctx, harness);
    let sheet = sheet(harness);
    let nominal = sheet
        .points
        .iter()
        .position(|point| point.nominal)
        .expect("the run's nominal point");
    let line = geometry.all("table.row")[0];
    let head = geometry
        .one(&format!("table.head.{}", point_leading(sheet) + spec))
        .expect("the specification's head");
    (nominal, Pos2::new(head.center().x, line.center().y))
}

/// Right-click a point's cell, then take `item` from its menu; the frame
/// that took it.
fn take_from_menu(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
    at: Pos2,
    item: usize,
) -> egui::FullOutput {
    let _ = frame(ctx, harness, right_click(at));
    let (output, geometry) = frame(ctx, harness, Vec::new());
    let words = painted(&output)
        .into_iter()
        .map(|(words, _)| words)
        .collect::<Vec<_>>();
    for label in ["Open in Results", "Plot across corners", "Copy"] {
        assert!(
            words.iter().any(|words| words == label),
            "{label}: {words:?}"
        );
    }
    let row = geometry
        .one(&format!("menu.{item}"))
        .expect("the menu's item");
    frame(ctx, harness, click(row.center())).0
}

/// A point's row menu opens the analysis that gave a value in Results, as a
/// double-click and Enter do, plots the specification's own measurement
/// across every point in Results' sweep viewer, and copies the selected row
/// under its heads.
#[test]
fn a_points_menu_opens_plots_and_copies_it() {
    let app = || run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    let evidence_for = |harness: &FeatureHarness<SimulateFeature>, spec: usize, point: usize| {
        sheet(harness).rows[spec].cells[point]
            .evidence
            .expect("an analysis gave the value")
    };
    let ctx = context();

    // Open in Results.
    let mut harness = app();
    let (nominal, at) = nominal_cell(&ctx, &mut harness, 0);
    let evidence = evidence_for(&harness, 0, nominal);
    let _ = take_from_menu(&ctx, &mut harness, at, 0);
    assert_eq!(
        harness.model.simulation.view.active_analysis_idx,
        Some(evidence.analysis)
    );
    assert_eq!(
        harness.wb.workspace,
        crate::workbench::state::Workspace::Results
    );

    // Enter opens the selected cell as the menu does.
    let mut harness = app();
    let (_, at) = nominal_cell(&ctx, &mut harness, 0);
    let _ = frame(&ctx, &mut harness, click(at));
    let enter = Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let _ = frame(&ctx, &mut harness, vec![enter]);
    assert_eq!(
        harness.model.simulation.view.active_analysis_idx,
        Some(evidence.analysis)
    );
    assert_eq!(
        harness.wb.workspace,
        crate::workbench::state::Workspace::Results
    );

    // Plot across corners on supply current, the second specification: its
    // analysis in Results' sweep viewer, drawing supply current, not the
    // first measurement the viewer would draw unasked.
    let mut harness = app();
    let (nominal, at) = nominal_cell(&ctx, &mut harness, 1);
    let evidence = evidence_for(&harness, 1, nominal);
    let _ = take_from_menu(&ctx, &mut harness, at, 1);
    assert_eq!(
        harness.model.simulation.view.active_analysis_idx,
        Some(evidence.analysis)
    );
    assert_eq!(
        harness.wb.workspace,
        crate::workbench::state::Workspace::Results
    );
    assert_eq!(
        asked_of_results(&mut harness),
        (
            Some(ShowFamilyValue {
                output: Some("idd".to_owned()),
                row: None,
            }),
            true
        )
    );

    // Copy: the selected point's row under the named heads.
    let mut harness = app();
    let (nominal, at) = nominal_cell(&ctx, &mut harness, 0);
    let _ = take_from_menu(&ctx, &mut harness, at, 2);
    let (output, _) = frame(&ctx, &mut harness, Vec::new());
    let sheet = sheet(&harness);
    let point = &sheet.points[nominal];
    let axes = point_axes(sheet);
    let heads = axes
        .iter()
        .map(axis_name)
        .chain(sheet.rows.iter().map(|row| row.name.clone()))
        .collect::<Vec<_>>()
        .join("\t");
    let line = axes
        .iter()
        .map(|axis| coordinate_cell(point, axis).text)
        .chain(
            sheet
                .rows
                .iter()
                .map(|row| format_value(row.cells[nominal].value.expect("a value"), &row.unit)),
        )
        .collect::<Vec<_>>()
        .join("\t");
    assert_eq!(copied(&output), Some(format!("{heads}\n{line}")));
}

/// A specification's copied row carries its least and its greatest value
/// after its limit, though the table has no column for them.
#[test]
fn a_copied_specification_row_carries_its_min_and_max() {
    let mut harness = run_set_app(&["TT", "SS"], &[1.62, 1.8], &[27.0, 125.0]);
    harness.state.verification.corners_by_point = false;
    let ctx = context();
    let (_, geometry) = settled(&ctx, &mut harness);
    let at = geometry.all("table.row")[0].left_center() + egui::vec2(20.0, 0.0);
    let _ = take_from_menu(&ctx, &mut harness, at, 2);
    let (output, _) = frame(&ctx, &mut harness, Vec::new());
    let copied = copied(&output).expect("the row is copied");
    let lines = copied
        .lines()
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(lines[0][..4], ["Specification", "Limit", "Min", "Max"]);
    let row = &sheet(&harness).rows[0];
    let (low, high) = extremes(row).expect("every point measured");
    assert_eq!(
        lines[1][..4],
        [
            "gain".to_owned(),
            limit_text(row),
            format_value(low, &row.unit),
            format_value(high, &row.unit),
        ]
    );
    assert_eq!(lines[1].len(), 4 + sheet(&harness).points.len());
}
