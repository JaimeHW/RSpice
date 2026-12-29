//! A strip of more lanes and panes than one page can show runs over as many as it takes.

use super::*;
use crate::sources::PLOT_WIDTH_UM;
use crate::sources::{ResultsQuickViewPresentation, resolve_results_strips};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnAxis, DrawnCurve, DrawnJoin, DrawnLane, DrawnLevel, DrawnPane, DrawnSpan,
    DrawnStrip,
};
use rspice_results::run::{SimulationRun, SimulationRunLifecycle};
use rspice_vocabulary::product::{DatasetId, ProjectId, RunId};

const WINDOW: (f64, f64) = (0.0, 2.0e-3);

fn lane(number: usize) -> DrawnLane {
    DrawnLane {
        label: format!("d{number}"),
        ink: [0xb0, 0x30, 0x20],
        spans: vec![DrawnSpan {
            from: WINDOW.0,
            to: WINDOW.1,
            level: DrawnLevel::Word("A".to_owned()),
        }],
    }
}

fn pane(number: usize) -> DrawnPane {
    let name = format!("V(n{number})");
    DrawnPane {
        axes: vec![DrawnAxis {
            key: format!("V {number}"),
            unit: "V".to_owned(),
            logarithmic: false,
            range: None,
            curves: vec![DrawnCurve {
                identity: name.clone(),
                label: name,
                family: None,
                ink: [0x1f, 0x5f, 0xbf],
                dash: None,
                join: DrawnJoin::Line,
                x: vec![0.0, 1.0e-3, 2.0e-3].into(),
                y: vec![0.0, 1.0, 0.0].into(),
                sum_of: Vec::new(),
            }],
        }],
    }
}

/// Sixty lanes and forty panes print on nine pages: two of thirty lanes, then seven of the panes,
/// each lane and pane once, every one tall enough to read and over the same time under the
/// cursor. A page is headed by its own name and its key names what that page draws, so the key of
/// a long strip leaves each page its height.
#[test]
fn a_strip_of_many_lanes_and_panes_prints_each_once_and_tall_enough_to_read() {
    let mut run: SimulationRun = SimulationRun::from_persisted_identity(
        1,
        "Run 1".to_owned(),
        0.0,
        RunId::new(),
        DatasetId::new(),
        None,
        None,
    );
    run.analyses.push(AnalysisResult::new(
        1,
        AnalysisType::Transient,
        "Transient",
        0.0,
    ));
    run.lifecycle = SimulationRunLifecycle::Completed;
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(
        r#"{
        "viewer": "Waves",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#,
    )
    .unwrap();
    let strip = DrawnStrip {
        analysis_id: 1,
        title: "Transient".to_owned(),
        abscissa: DrawnAbscissa {
            quantity: "time".to_owned(),
            unit: "s".to_owned(),
            logarithmic: false,
            window: WINDOW,
        },
        lanes: (0..60).map(lane).collect(),
        panes: (0..40).map(pane).collect(),
        interpolation: Default::default(),
        cursors: [Some(1.0e-3), None],
        markers: Vec::new(),
        notes: Vec::new(),
    };
    let resolved = resolve_results_strips(
        "strip".to_owned(),
        ProjectId::new(),
        HardcopyScope::ActivePlotDocument,
        &run,
        &presentation,
        std::slice::from_ref(&strip),
    )
    .unwrap();
    let HardcopySemanticDocument::Aggregate(aggregate) = resolved.semantic_document() else {
        panic!("a strip of so many panes is several pages")
    };
    let mut drawn = Vec::new();
    let mut held = Vec::new();
    for (index, page) in aggregate.children.iter().enumerate() {
        assert_eq!(
            page.display_name,
            format!("Waves \u{b7} Run 1 \u{b7} Transient ({} of 9)", index + 1)
        );
        let HardcopySemanticDocument::Plot(plot) = page.document.as_ref() else {
            panic!("each page is a plot")
        };
        held.push(plot.traces.len());
        drawn.extend(plot.traces.iter().map(|trace| trace.label.clone()));
        let rows = if index < 2 {
            plot.traces.len() as i64
        } else {
            1
        };
        let least = if index < 2 { 3_200 } else { 20_000 };
        for frame in &plot.frames {
            let height = (frame.maximum.y_um - frame.minimum.y_um) / rows;
            assert!(height >= least, "{height} um on page {}", index + 1);
        }
        let [cursor] = plot.cursors.as_slice() else {
            panic!("the cursor stands on every page")
        };
        assert_eq!(cursor.start.x_um, PLOT_WIDTH_UM / 2);
    }
    assert_eq!(held, [30, 30, 6, 6, 6, 6, 6, 5, 5]);
    let expected: Vec<String> = (0..60)
        .map(|number| format!("d{number}"))
        .chain((0..40).map(|number| format!("V(n{number})")))
        .collect();
    assert_eq!(drawn, expected);

    let base = setup(OutputFormat::SvgVector, false);
    let setup = HardcopySetup::try_new(
        base.physical_page().clone(),
        base.scale(),
        base.render().clone(),
        base.decorations().clone(),
        resolved.default_print_mapping().clone(),
    )
    .unwrap();
    let schematic = setup.schematic();
    let plan = HardcopyPlan::compile_with_sections(
        resolved.authority().clone(),
        setup,
        resolved.content_extent(),
        resolved.hardcopy_sections_for_setup(schematic).unwrap(),
    )
    .unwrap();
    let printed =
        HardcopyRenderer::render_resolved(&plan, &resolved, resolved_metadata(), JobLimits::Fixed)
            .expect("the pages print");
    assert_eq!(printed.parts().len(), 9);
    for (index, (part, page)) in printed
        .parts()
        .iter()
        .zip(plan.pagination().pages())
        .enumerate()
    {
        let svg = std::str::from_utf8(part.bytes()).unwrap();
        assert!(svg.contains(&format!("Transient ({} of 9)</text>", index + 1)));
        let (_, key) = svg.split_once("data-rspice-decoration=\"legend\"").unwrap();
        let (key, _) = key.split_once("</g>").unwrap();
        // The lanes are named at their rows.
        let curves = if index < 2 { 0 } else { held[index] };
        assert_eq!(key.matches("V(n").count(), curves, "page {}", index + 1);
        assert_eq!(key.matches("Cursor A").count(), 1);
        assert_eq!(key.matches("<text").count(), curves + 1);
        let scale = f64::from(page.scale().hundredths_percent()) / 10_000.0;
        assert!(scale > 0.8, "page {} is drawn at {scale}", index + 1);
    }
}
