//! Lifecycle, projection, marker-ownership and Latest-tracking tests for
//! the project-owned Results document projection.

use super::*;
use crate::state::{AnalysisResultProvenance, AnalysisResultSourceDomain, SimulationRunLifecycle};
use crate::workbench::documents::result_document::test_fixtures::{completed_prepared_run, digest};
use crate::workbench::documents::result_document::test_host::ResultsTestHost;

// -----------------------------------------------------------------
// marker ownership
// -----------------------------------------------------------------

// -----------------------------------------------------------------
// per-document selection and lifecycle
// -----------------------------------------------------------------

// -----------------------------------------------------------------
// per-pane viewport retention
// -----------------------------------------------------------------

// -----------------------------------------------------------------
// Links across panes
// -----------------------------------------------------------------

// -----------------------------------------------------------------
// Latest tracking
// -----------------------------------------------------------------

#[test]
fn latest_candidate_requires_completed_success_and_current_project_source_authority() {
    let plan_id = SimulationPlanId::new();
    let revision = ObjectRevision::INITIAL;
    let source = digest(0x52);
    let mut run = completed_prepared_run(plan_id, revision, source);

    assert!(run_matches_current_authority(
        &run,
        plan_id,
        revision,
        Some(source)
    ));
    assert!(!run_matches_current_authority(
        &run,
        plan_id,
        ObjectRevision::new(revision.get() + 1).expect("next revision"),
        Some(source)
    ));
    assert!(!run_matches_current_authority(
        &run,
        plan_id,
        revision,
        Some(digest(0x53))
    ));
    assert!(!run_matches_current_authority(
        &run, plan_id, revision, None
    ));

    run.success = false;
    assert!(!run_matches_current_authority(
        &run,
        plan_id,
        revision,
        Some(source)
    ));
    run.success = true;
    run.lifecycle = SimulationRunLifecycle::Running;
    assert!(!run_matches_current_authority(
        &run,
        plan_id,
        revision,
        Some(source)
    ));
}

#[test]
fn latest_authored_analysis_uses_the_final_expanded_execution_identity() {
    let authored = AnalysisInstanceId::new();
    let first_execution = AnalysisInstanceId::new();
    let final_execution = AnalysisInstanceId::new();
    let mut run = SimulationRun::new(1);
    for (label, execution) in [
        ("PVT point 1/2", first_execution),
        ("PVT point 2/2", final_execution),
    ] {
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, label).with_provenance(
                AnalysisResultProvenance::new_with_authored_source_domain(
                    AnalysisResultSourceDomain::SimulationPlan,
                    execution,
                    authored,
                    ObjectRevision::INITIAL,
                    digest(0x61),
                    Vec::new(),
                )
                .expect("expanded analysis provenance"),
            ),
        );
    }

    let selected = latest_successful_authored_analysis(&run, authored)
        .expect("the authored analysis has expanded results");
    assert_eq!(selected.label, "PVT point 2/2");
    assert_eq!(analysis_identity(&run, selected), final_execution);
}

#[test]
fn exact_renderer_mapping_exposes_only_implemented_catalog_viewers() {
    assert_eq!(
        ResultViewer::from_viewer_document_id("viewer-waveform"),
        Some(ResultViewer::Waves)
    );
    assert_eq!(
        ResultViewer::from_viewer_document_id("viewer-table"),
        Some(ResultViewer::Table)
    );
    assert_eq!(
        ResultViewer::from_viewer_document_id("viewer-phase-noise"),
        Some(ResultViewer::PhaseNoise)
    );
    assert_eq!(
        ResultViewer::from_viewer_document_id("viewer-manifest"),
        None
    );
    assert_eq!(ResultViewer::from_viewer_document_id("manifest"), None);
    assert_eq!(
        ResultViewer::from_viewer_document_id("field-viewer-3d"),
        None
    );
}

#[test]
fn every_release_target_has_an_exact_native_renderer_identity() {
    let release_targets = crate::results::viewer_catalog::VIEWER_DOCUMENTS
        .iter()
        .filter(|viewer| viewer.release == ViewerReleaseClass::ReleaseTarget)
        .collect::<Vec<_>>();
    assert_eq!(release_targets.len(), 20);
    for viewer in release_targets {
        let native = ResultViewer::from_viewer_document_id(viewer.id);
        assert!(
            native.is_some(),
            "release-target viewer {} has no native Results renderer",
            viewer.id
        );
        assert_eq!(
            native.map(ResultViewer::viewer_document_id),
            Some(viewer.id),
            "release-target viewer {} does not round-trip its canonical identity",
            viewer.id
        );
    }
}

#[test]
fn active_pane_identity_is_retained_only_when_it_belongs_to_the_page() {
    assert_eq!(resolved_active_pane_id(Some(7), [3_u64, 7, 11]), Some(7));
    assert_eq!(resolved_active_pane_id(Some(99), [3_u64, 7, 11]), Some(3));
    assert_eq!(resolved_active_pane_id(None, [3_u64, 7, 11]), Some(3));
    assert_eq!(resolved_active_pane_id(Some(7), []), None);
}

#[test]
fn inactive_panes_use_retained_viewers_and_never_the_global_viewer() {
    assert_eq!(
        pane_viewer(true, Some(ResultViewer::Eye), "viewer-waveform"),
        Some(ResultViewer::Eye)
    );
    assert_eq!(
        pane_viewer(false, Some(ResultViewer::Eye), "viewer-waveform"),
        Some(ResultViewer::Waves)
    );
    assert_eq!(
        pane_viewer(false, Some(ResultViewer::Eye), "viewer-manifest"),
        None
    );
}

#[test]
fn retained_frequency_document_restores_its_noise_projection() {
    let noise = AnalysisResult::new(3, AnalysisType::Noise, "noise").with_waveforms(vec![
        crate::state::RetainedTrace::new("inoise", vec![1.0, 10.0], vec![1.0e-9, 2.0e-9], "#fff"),
    ]);
    let mut state = ResultsTestHost::default();
    let mut run = SimulationRun::new(1);
    run.add_analysis(noise);
    state.model.simulation.retained.runs = vec![run].into();
    assert!(state.model.simulation.select_run(0));

    assert_eq!(
        bound_viewer_projection(state.results_reads(), ResultViewer::Bode),
        ResultViewer::NoiseContrib
    );
}

#[test]
fn interactive_result_viewers_keep_canonical_document_identity() {
    for viewer in [
        ResultViewer::Waves,
        ResultViewer::DcSweep,
        ResultViewer::Bode,
        ResultViewer::Fft,
        ResultViewer::HarmonicBalance,
        ResultViewer::PhaseNoise,
        ResultViewer::Eye,
        ResultViewer::Hist,
        ResultViewer::Op,
        ResultViewer::NoiseContrib,
        ResultViewer::Contribution,
        ResultViewer::TransferFunction,
        ResultViewer::Table,
        ResultViewer::Nyquist,
        ResultViewer::Smith,
        ResultViewer::PoleZero,
        ResultViewer::Events,
        ResultViewer::Optimization,
    ] {
        let document_id = viewer.viewer_document_id();
        assert!(
            viewer_document(document_id).is_some(),
            "{viewer:?} mapped to unknown canonical document {document_id}"
        );
    }
}

#[test]
fn persistent_renderer_contract_never_substitutes_a_broader_catalog_mode() {
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "tran").with_waveforms(vec![
        crate::state::RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#fff"),
    ]);
    let hb = AnalysisResult::new(2, AnalysisType::HarmonicBalance, "hb").with_waveforms(vec![
        crate::state::RetainedTrace::new("V(out)", vec![1.0, 2.0], vec![1.0, 0.5], "#fff"),
    ]);
    let noise = AnalysisResult::new(3, AnalysisType::Noise, "noise").with_waveforms(vec![
        crate::state::RetainedTrace::new("onoise", vec![1.0, 10.0], vec![1.0e-18, 1.0e-19], "#fff"),
    ]);
    let invalid_noise = AnalysisResult::new(4, AnalysisType::Noise, "invalid noise")
        .with_waveforms(vec![crate::state::RetainedTrace::new(
            "onoise",
            vec![1.0, 10.0],
            vec![1.0e-18, -1.0e-19],
            "#fff",
        )]);

    assert!(renderer_supports_analysis("viewer-spectrum", &transient));
    assert!(!renderer_supports_analysis("viewer-spectrum", &hb));
    assert!(renderer_supports_analysis("viewer-bode", &noise));
    assert!(!renderer_supports_analysis("viewer-bode", &invalid_noise));
    assert!(!renderer_supports_analysis("viewer-phase-noise", &noise));
}

/// A swept transfer function retains a curve per source, not the scalar
/// payload a DC one does. Its working view is drawn on Bode, whose axis is
/// frequency and opens logarithmic, never on the scalar sheet, whose axis
/// names the source and the output and would lay the band out linearly.
#[test]
fn a_swept_transfer_function_is_drawn_on_bode_not_the_scalar_sheet() {
    let swept = AnalysisResult::new(1, AnalysisType::Tf, "xf").with_waveforms(vec![
        crate::state::RetainedTrace::new("|VIN|", vec![10.0, 100.0], vec![1.0, 0.5], "#fff")
            .with_complex_components("VIN", vec![1.0, 0.5], vec![0.0, -0.1]),
    ]);

    assert!(!renderer_supports_analysis(
        "viewer-transfer-function",
        &swept
    ));
    assert_eq!(
        super::super::create_document::view_pane_viewer(&swept).map(|viewer| viewer.id),
        Some("viewer-bode")
    );
}

// -----------------------------------------------------------------
// event lanes
// -----------------------------------------------------------------

/// A net ticked after the lanes were drawn has no row yet. The document
/// lists it after the rows, or the view, which plots history-only nets as
/// the document lists them, takes it off before it is ever drawn.
#[test]
fn a_net_ticked_after_the_lanes_were_drawn_stays_on_the_plot() {
    use crate::results::visualization_document::{DocumentEdit, EventLaneRef};
    use rspice_results_ui::waves::lanes::{EventLaneLayout, LaneKey};

    let mut host = ResultsTestHost::default();
    host.model.simulation.start_run().add_analysis(
        crate::workbench::documents::result_document::test_fixtures::events_analysis(),
    );
    let run = host.model.simulation.active_run().expect("a run");
    let analysis = &run.analyses[0];
    let names = lanes::EventNames::of(analysis, None).expect("an event history");
    let source = crate::workbench::documents::result_document::create_document::source_reference(
        run,
        analysis,
        digest(0x52),
    )
    .expect("a source");
    let document = VisualizationDocument::new("Waves", vec![source]).expect("a document");
    let pane = document.panes()[0].id;
    let drawn = EventLaneLayout {
        order: vec![LaneKey::Signal("D(clk)".to_owned())],
        ..EventLaneLayout::default()
    };
    let edits = lanes::lane_edits(&document, pane, &names, &drawn, &["D(clk)", "D(addr[0])"]);
    let order = edits
        .iter()
        .find_map(|edit| match edit {
            DocumentEdit::SetEventLaneOrder(order) => Some(&order.lanes),
            _ => None,
        })
        .expect("the lanes' order is written");
    let net = |name: &str| EventLaneRef::Net {
        name: name.to_owned(),
    };
    assert_eq!(order, &vec![net("D(clk)"), net("D(addr[0])")]);
}

/// A declared bus opened and closed again keeps its members on the plot.
/// The document holds an opened bus as a user bus over its nets, and
/// closing it takes that bus away, which takes its row out of the order;
/// the order the edits write must put the row back, or the nets the bus
/// read are listed nowhere and leave the plot.
#[test]
fn closing_a_declared_bus_keeps_its_members_plotted() {
    use crate::results::visualization_document::EventLaneRef;
    use rspice_results_ui::waves::lanes::{BusView, EventLaneLayout, LaneKey};

    let mut host = ResultsTestHost::default();
    host.model.simulation.start_run().add_analysis(
        crate::workbench::documents::result_document::test_fixtures::events_analysis(),
    );
    let run = host.model.simulation.active_run().expect("a run");
    let analysis = &run.analyses[0];
    let names = lanes::EventNames::of(analysis, None).expect("an event history");
    let source = crate::workbench::documents::result_document::create_document::source_reference(
        run,
        analysis,
        digest(0x53),
    )
    .expect("a source");
    let mut document = VisualizationDocument::new("Waves", vec![source]).expect("a document");
    let pane = document.panes()[0].id;
    let plotted = ["D(clk)", "D(addr[1])", "D(addr[0])"];
    let drawn = |expanded: bool| EventLaneLayout {
        order: vec![
            LaneKey::Signal("D(clk)".to_owned()),
            LaneKey::Bus("addr[1:0]".to_owned()),
        ],
        buses: [(
            "addr[1:0]".to_owned(),
            BusView {
                expanded,
                ..BusView::default()
            },
        )]
        .into(),
        ..EventLaneLayout::default()
    };
    for expanded in [false, true, false] {
        let edits = lanes::lane_edits(&document, pane, &names, &drawn(expanded), &plotted);
        document
            .transact(document.revision(), edits)
            .expect("the lanes' edits apply");
    }
    assert!(
        document
            .event_lane_order(pane)
            .contains(&EventLaneRef::Bus {
                name: "addr[1:0]".to_owned()
            }),
        "the bus keeps its row: {:?}",
        document.event_lane_order(pane)
    );
    let listed =
        lanes::plotted_history_nets(&document, pane, &names).expect("the pane lists lanes");
    for member in ["D(addr[1])", "D(addr[0])"] {
        assert!(
            listed.contains(member),
            "{member} stays plotted: {listed:?}"
        );
    }
}

#[test]
fn unticking_a_bit_or_bus_survives_redrawing_the_saved_lanes() {
    use rspice_results_ui::waves::lanes::{BusView, EventLaneLayout, LaneKey, UserLaneBus};

    let mut host = ResultsTestHost::default();
    host.model.simulation.start_run().add_analysis(
        crate::workbench::documents::result_document::test_fixtures::events_analysis(),
    );
    let run = host.model.simulation.active_run().unwrap();
    let analysis = &run.analyses[0];
    let names = lanes::EventNames::of(analysis, None).unwrap();
    let source = crate::workbench::documents::result_document::create_document::source_reference(
        run,
        analysis,
        digest(0x54),
    )
    .unwrap();
    let both = ["D(addr[1])", "D(addr[0])"];
    for (label, expanded) in [("addr[1:0]", false), ("addr[1:0]", true), ("RX", true)] {
        let mut document = VisualizationDocument::new("Waves", vec![source.clone()]).unwrap();
        let pane = document.panes()[0].id;
        let mut layout = EventLaneLayout::default();
        layout.buses.insert(
            label.to_owned(),
            BusView {
                expanded,
                ..BusView::default()
            },
        );
        if label == "RX" {
            layout.user_buses.push(UserLaneBus {
                name: label.to_owned(),
                members: both.map(str::to_owned).to_vec(),
            });
        }
        for plotted in [&both[..], &both[..1], &both[..], &both[1..], &both[..], &[]] {
            // The tick arrives while the last frame still shows the whole bus.
            layout.order = vec![LaneKey::Bus(label.to_owned())];
            let edits = lanes::lane_edits(&document, pane, &names, &layout, plotted);
            document.transact(document.revision(), edits).unwrap();
            let listed = lanes::plotted_history_nets(&document, pane, &names).unwrap_or_default();
            assert_eq!(
                listed,
                plotted.iter().map(|net| (*net).to_owned()).collect()
            );
            layout = lanes::projected_layout(&document, pane, &names, None);
            assert_eq!(layout.bus_view(label).expanded, expanded);
            assert!(lanes::lane_edits(&document, pane, &names, &layout, plotted).is_empty());
        }
    }
}

#[test]
fn browser_ticks_between_saved_pane_frames_survive_projection() {
    use super::super::browser_plot::{
        BUS_ROW_PREFIX, EVENT_NET_ROW_PREFIX, result_quantity_ticked, set_result_quantity_ticked,
    };
    use rspice_results::result_presentation::{
        AnalysisPresentationKey, ResultArtifactPresentationKey,
    };
    use rspice_results_ui::selection::ResultBrowserSelectionKey;

    let mut host = ResultsTestHost::default();
    host.model.simulation.start_run().add_analysis(
        crate::workbench::documents::result_document::test_fixtures::events_analysis(),
    );
    host.model.simulation.view.active_analysis_idx = Some(0);
    let run = host.model.simulation.active_run().unwrap();
    let analysis = &run.analyses[0];
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let source = crate::workbench::documents::result_document::create_document::source_reference(
        run,
        analysis,
        digest(0x55),
    )
    .unwrap();
    let document = VisualizationDocument::new("Waves", vec![source]).unwrap();
    let id = host
        .model
        .workspace
        .content
        .insert_visualization_document(document)
        .unwrap();
    let pane = projection(host.results_reads(), id).unwrap().pages[0].panes[0].clone();
    let row = |prefix: &str, name: &str| {
        ResultBrowserSelectionKey::Artifact(ResultArtifactPresentationKey::new(
            key,
            format!("{prefix}{name}"),
        ))
    };
    let bus = row(BUS_ROW_PREFIX, "addr[1:0]");
    let high = row(EVENT_NET_ROW_PREFIX, "D(addr[1])");
    let low = row(EVENT_NET_ROW_PREFIX, "D(addr[0])");
    let clk = row(EVENT_NET_ROW_PREFIX, "D(clk)");
    let mut state = host.results_parts();
    project_pane_presentation(&mut state, &pane, ResultViewer::Waves).unwrap();
    set_result_quantity_ticked(&mut state, &clk, true);
    for (target, on, expected) in [
        (&bus, true, [true, true, true]),
        (&low, false, [false, true, false]),
        (&low, true, [true, true, true]),
        (&bus, false, [false, false, false]),
    ] {
        set_result_quantity_ticked(&mut state, target, on);
        project_pane_presentation(&mut state, &pane, ResultViewer::Waves).unwrap();
        assert_eq!(
            [&bus, &high, &low].map(|row| result_quantity_ticked(&state, row)),
            expected
        );
        assert!(result_quantity_ticked(&state, &clk));
    }
}
