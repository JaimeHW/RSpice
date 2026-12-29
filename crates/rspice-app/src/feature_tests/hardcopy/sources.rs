//! Hardcopy source resolution, in the cases that print a result: the
//! dataset, viewer and pane the Results workspace shows.

mod app_resolution;
mod quick_view;
mod whole_design;

use crate::feature_tests::hardcopy::{
    opening_plot, resolve_retained_hardcopy_source, source_reads,
};
use crate::feature_tests::results::sheet_print::printed_tables;
use crate::workbench::AppState;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::RetainedHardcopySourceAvailability;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::active_app_hardcopy_source_available;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::active_visualization_document_pane;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::enumerate_retained_hardcopy_sources;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::prepare_retained_hardcopy_resolution;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::quick_result_availability;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::*;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_state::product::ContentDigest;
use rspice_app_state::product::DatasetBinding;
use rspice_app_state::product::DatasetId;
use rspice_app_state::product::ObjectRevision;
use rspice_app_state::results::visualization_document::AxisScale;
use rspice_app_state::results::visualization_document::ColumnRole;
use rspice_app_state::results::visualization_document::DocumentEdit;
use rspice_app_state::results::visualization_document::EntityRef;
use rspice_app_state::results::visualization_document::SourceColumn;
use rspice_app_state::results::visualization_document::SourceDataset;
use rspice_app_state::results::visualization_document::SourceRow;
use rspice_app_state::results::visualization_document::TypedValue;
use rspice_app_state::results::visualization_document::ValueType;
use rspice_app_state::results::visualization_document::VisualizationDocument;
use rspice_app_state::state::AnalysisResult;
use rspice_app_state::state::AnalysisResultFamilyMetadata;
use rspice_app_state::state::AnalysisType;
use rspice_app_state::state::MonteCarloVariableMetadata;
use rspice_app_state::state::PeriodicNoiseOutputQuantity;
use rspice_app_state::state::Point;
use rspice_app_state::state::RetainedTrace;
use rspice_app_state::state::SheetDefinition;
use rspice_app_state::state::SimulationRun;
use rspice_app_state::state::SimulationRunLifecycle;
use rspice_app_state::state::Wire;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
use rspice_hardcopy::sources::HardcopySemanticDocument;
use rspice_hardcopy::sources::PLOT_INSET_UM;
use rspice_hardcopy::sources::PLOT_WIDTH_UM;
use rspice_hardcopy::sources::PreparedRetainedHardcopyResolution;
use rspice_hardcopy::sources::ResolvedHardcopyDocument;
use rspice_hardcopy::sources::SemanticAxisKind;
use rspice_hardcopy_contract::HardcopyDocumentId;
use rspice_hardcopy_contract::HardcopyScope;
use rspice_hardcopy_contract::PrintObjectKind;
use rspice_hardcopy_contract::sources::HardcopySourceError;
use rspice_results::renderability::ordinary_noise_spectrum_is_renderable;

fn phase_noise_metadata() -> AnalysisResultFamilyMetadata {
    AnalysisResultFamilyMetadata::PeriodicNoise {
        output_quantity: PeriodicNoiseOutputQuantity::PhaseNoiseDbcPerHz,
        carrier_frequency_hz: Some(2.4e9),
    }
}

fn quick_view_state(analysis: AnalysisResult, viewer: ResultViewer) -> AppState {
    let mut state = AppState::default();
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(analysis);
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state.results.results.session.viewer = viewer;
    state
}

/// The active run printed as File > Print takes it from the Results
/// workspace: its dataset open as the Results document, resolved through the
/// retained path the dialog's worker runs.
fn resolve_quick_view(state: &AppState) -> Result<ResolvedHardcopyDocument, HardcopySourceError> {
    let dataset_id = state
        .model
        .simulation
        .active_run()
        .ok_or_else(|| {
            HardcopySourceError::UnretainedResult("no active result dataset is selected".to_owned())
        })?
        .dataset_id;
    let mut shown = state.clone();
    shown.workbench.workspace = Workspace::Results;
    shown
        .workbench
        .documents
        .activate(WorkspaceDocumentId::ResultDataset(dataset_id));
    let source_key = format!(
        "project:{}:result-dataset:{dataset_id}",
        shown.model.workspace.content.project.id().as_uuid()
    );
    resolve_retained_hardcopy_source(&shown, &source_key, HardcopyScope::ActivePlotDocument)
}

#[test]
fn bode_hardcopy_exports_displayed_decibels_and_phase_for_periodic_response() {
    let analysis = AnalysisResult::new(1, AnalysisType::Pac, "PAC").with_waveforms(vec![
        RetainedTrace::new("|V(out)|", vec![1.0, 10.0], vec![10.0, 1.0], "#00aaff"),
        RetainedTrace::new(
            "phase(V(out))",
            vec![1.0, 10.0],
            vec![-90.0, -135.0],
            "#ffbd2e",
        ),
    ]);
    let state = quick_view_state(analysis, ResultViewer::Bode);

    let resolved = resolve_quick_view(&state).expect("PAC Bode semantic hardcopy");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic Bode plot")
    };
    assert_eq!(plot.viewer, ResultViewer::Bode);
    assert_eq!(plot.traces.len(), 2);
    assert_eq!(
        plot.traces[0]
            .source_samples
            .iter()
            .map(|(_, value)| f64::from_bits(*value))
            .collect::<Vec<_>>(),
        vec![20.0, 0.0]
    );
    assert_eq!(
        plot.traces[1]
            .source_samples
            .iter()
            .map(|(_, value)| f64::from_bits(*value))
            .collect::<Vec<_>>(),
        vec![-90.0, -135.0]
    );
}

#[test]
fn disto_hardcopy_preserves_retained_engineering_values() {
    let analysis = AnalysisResult::new(1, AnalysisType::Disto, "DISTO").with_waveforms(vec![
        RetainedTrace::new(
            "V(out) HD3(dBc)",
            vec![1.0e3, 1.0e4],
            vec![-80.0, -60.0],
            "#00aaff",
        )
        .with_unit("dBc"),
    ]);
    let state = quick_view_state(analysis, ResultViewer::Bode);

    let resolved = resolve_quick_view(&state).expect("DISTO semantic hardcopy");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic distortion plot")
    };
    assert_eq!(
        plot.traces[0]
            .source_samples
            .iter()
            .map(|(_, value)| f64::from_bits(*value))
            .collect::<Vec<_>>(),
        vec![-80.0, -60.0]
    );
}

#[test]
fn harmonic_balance_quick_view_exports_only_retained_complex_coefficients() {
    let spectrum = RetainedTrace::new(
        "|V(out)|",
        vec![0.0, 1.0e6, 2.0e6],
        vec![0.1, 1.0, 0.2],
        "#ffbd2e",
    )
    .with_complex_components("V(out)", vec![0.1, 1.0, 0.2], vec![0.0, 0.0, 0.0]);
    let state = quick_view_state(
        AnalysisResult::new(1, AnalysisType::HarmonicBalance, "HB").with_waveforms(vec![spectrum]),
        ResultViewer::HarmonicBalance,
    );

    let resolved = resolve_quick_view(&state).expect("HB semantic hardcopy");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic HB plot")
    };
    assert_eq!(plot.viewer, ResultViewer::HarmonicBalance);
    assert_eq!(plot.traces.len(), 1);
    assert_eq!(plot.traces[0].label, "V(out)");
}

#[test]
fn phase_noise_quick_view_never_exports_ordinary_periodic_noise_as_l_of_f() {
    let state = quick_view_state(
        AnalysisResult::new(1, AnalysisType::Pnoise, "PNOISE")
            .with_waveforms(vec![
                RetainedTrace::new(
                    "onoise",
                    vec![1.0, 1.0e3, 1.0e6],
                    vec![1.0e-18, 1.0e-19, 1.0e-20],
                    "#4ec9b0",
                ),
                RetainedTrace::new(
                    "phase_noise",
                    vec![1.0, 1.0e3, 1.0e6],
                    vec![-72.0, -103.0, -132.0],
                    "#ffbd2e",
                ),
            ])
            .with_family_metadata(phase_noise_metadata()),
        ResultViewer::PhaseNoise,
    );

    let resolved = resolve_quick_view(&state).expect("phase-noise semantic hardcopy");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic phase-noise plot")
    };
    assert_eq!(plot.viewer, ResultViewer::PhaseNoise);
    assert_eq!(plot.traces.len(), 1);
    assert_eq!(plot.traces[0].label, "phase_noise");
    assert!(
        plot.axis_ticks
            .iter()
            .any(|tick| tick.axis == SemanticAxisKind::Vertical && tick.label.ends_with("dBc/Hz")),
        "the ordinate reads in dBc/Hz"
    );
}

#[test]
fn waves_quick_view_selects_retained_transient_when_another_analysis_is_active() {
    let mut state = AppState::default();
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::DcSweep, "DC").with_waveforms(vec![
            RetainedTrace::new("V(dc)", vec![0.0, 1.0], vec![0.0, 2.0], "#ffbd2e"),
        ]),
    );
    run.analyses.push(
        AnalysisResult::new(2, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(time)", vec![0.0, 1.0], vec![0.0, 1.0], "#00aaff"),
        ]),
    );
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state.results.results.session.viewer = ResultViewer::Waves;

    let resolved = resolve_quick_view(&state).expect("transient Waves semantic hardcopy");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic Waves plot")
    };
    assert_eq!(plot.viewer, ResultViewer::Waves);
    assert_eq!(plot.traces.len(), 1);
    assert_eq!(plot.traces[0].label, "V(time)");
}

#[test]
fn a_page_of_the_open_dataset_is_never_made_of_another_run() {
    let mut state = AppState::default();
    let mut displayed = SimulationRun::new(1);
    displayed.lifecycle = SimulationRunLifecycle::Completed;
    displayed.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Displayed").with_waveforms(vec![
            RetainedTrace::new("V(displayed)", vec![0.0, 1.0], vec![0.25, 0.75], "#00aaff"),
        ]),
    );
    let displayed_dataset = displayed.dataset_id;

    let mut background = SimulationRun::new(2);
    background.lifecycle = SimulationRunLifecycle::Completed;
    background.analyses.push(
        AnalysisResult::new(2, AnalysisType::Transient, "Background").with_waveforms(vec![
            RetainedTrace::new(
                "V(background)",
                vec![0.0, 1.0],
                vec![100.0, 200.0],
                "#ff00aa",
            ),
        ]),
    );

    state.model.simulation.retained.runs = vec![displayed, background].into();
    state.model.simulation.place_shown_run(Some(1));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state.results.results.session.viewer = ResultViewer::Waves;
    state.workbench.workspace = Workspace::Results;
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::ResultDataset(displayed_dataset));

    let source_key = format!(
        "project:{}:result-dataset:{}",
        state.model.workspace.content.project.id().as_uuid(),
        displayed_dataset
    );
    let descriptors = enumerate_retained_hardcopy_sources(source_reads(&state));
    assert!(descriptors.iter().any(|descriptor| {
        descriptor.source_key == source_key && descriptor.availability.is_available()
    }));

    let prepare = |state: &AppState| {
        prepare_retained_hardcopy_resolution(
            source_reads(state),
            &source_key,
            HardcopyScope::ActivePlotDocument,
        )
    };
    assert!(matches!(
        prepare(&state),
        Err(HardcopySourceError::StaleActiveDocumentAuthority(_))
    ));
    state.model.simulation.place_shown_run(Some(0));
    let resolved = prepare(&state)
        .expect("displayed result prepares")
        .resolve_owned()
        .expect("displayed result resolves");
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected displayed semantic plot")
    };
    assert_eq!(plot.traces.len(), 1);
    assert_eq!(plot.traces[0].label, "V(displayed)");
    assert_eq!(
        plot.traces[0].source_samples,
        vec![
            (0.0f64.to_bits(), 0.25f64.to_bits()),
            (1.0f64.to_bits(), 0.75f64.to_bits()),
        ]
    );
}

#[test]
fn production_stacked_results_hardcopy_retains_every_displayed_analysis() {
    let mut state = AppState::default();
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    // Kept as the run history keeps a finished analysis: its samples in the
    // results store, which the owner names by reference.
    run.keep_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "First").with_waveforms(vec![
            RetainedTrace::new("V(first)", vec![0.0, 1.0], vec![0.0, 1.0], "#00aaff"),
        ]),
    );
    run.keep_analysis(
        AnalysisResult::new(2, AnalysisType::Transient, "Second").with_waveforms(vec![
            RetainedTrace::new("V(second)", vec![0.0, 2.0], vec![2.0, 3.0], "#ff00aa"),
        ]),
    );
    assert!(!run.holds_samples_in_memory());
    run.restore_provenance(rspice_app_state::state::SimulationRunProvenance::LegacyUnattributed)
        .expect("terminal fixture has explicit legacy provenance");
    let dataset_id = run.dataset_id;
    state.model.simulation.retained.runs = vec![run].into();
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state.results.results.session.viewer = ResultViewer::Waves;
    state.workbench.workspace = Workspace::Results;
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::ResultDataset(dataset_id));
    let source_key = format!(
        "project:{}:result-dataset:{}",
        state.model.workspace.content.project.id().as_uuid(),
        dataset_id
    );

    let worker_bytes = prepare_retained_hardcopy_resolution(
        source_reads(&state),
        &source_key,
        HardcopyScope::ActivePlotDocument,
    )
    .expect("stacked Results prepares")
    .into_worker_snapshot_json()
    .expect("stacked Results serializes");
    let encoded: serde_json::Value = serde_json::from_slice(&worker_bytes).unwrap();
    let run = &encoded["payload"]["simulation_results"]["runs"][0];
    assert_eq!(run["dataset_id"], serde_json::to_value(dataset_id).unwrap());
    assert_eq!(run["analyses"], serde_json::json!([]));
    let strips = encoded["payload"]["strips"].as_array().unwrap();
    assert_eq!(strips.len(), 2, "each strip carries its own samples");
    let resolved = PreparedRetainedHardcopyResolution::from_worker_snapshot_json(&worker_bytes)
        .expect("stacked Results restores")
        .resolve_owned()
        .expect("stacked Results resolves");
    assert_eq!(
        resolved.authority().scope(),
        &HardcopyScope::ActivePlotDocument
    );
    let HardcopySemanticDocument::Aggregate(aggregate) = resolved.semantic_document() else {
        panic!("expected stacked semantic aggregate")
    };
    assert_eq!(aggregate.children.len(), 2);
    let labels = aggregate
        .children
        .iter()
        .map(|child| match child.document.as_ref() {
            HardcopySemanticDocument::Plot(plot) => plot.traces[0].label.as_str(),
            _ => panic!("stack child is not a plot"),
        })
        .collect::<Vec<_>>();
    assert_eq!(labels, ["V(first)", "V(second)"]);
}

#[test]
fn quick_view_reads_exact_active_retained_waveform_without_report_reference() {
    let mut state = AppState::default();
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(7, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new(
                "V(out)",
                vec![0.0, 1.0, 2.0],
                vec![-0.25, 0.5, 1.25],
                "#00ffff",
            ),
        ]),
    );
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    state.model.simulation.view.data_version = 9;
    state.results.results.session.viewer = ResultViewer::Waves;

    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected semantic plot")
    };
    assert_eq!(plot.viewer, ResultViewer::Waves);
    assert_eq!(
        plot.traces[0].source_samples,
        vec![
            (0.0f64.to_bits(), (-0.25f64).to_bits()),
            (1.0f64.to_bits(), 0.5f64.to_bits()),
            (2.0f64.to_bits(), 1.25f64.to_bits()),
        ]
    );
    assert!(
        resolved
            .default_print_mapping()
            .entries()
            .iter()
            .any(|entry| {
                entry.object().kind() == PrintObjectKind::Trace
                    && entry.object().stable_id() == format!("trace:{}", plot.traces[0].trace_id)
            })
    );
    assert_eq!(resolved.authority().revision(), ObjectRevision::INITIAL);
}

#[test]
fn nyquist_and_smith_require_active_retained_complex_samples() {
    let real_only =
        AnalysisResult::new(10, AnalysisType::Ac, "AC").with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            vec![1.0; 16],
            vec![2.0; 16],
            "#00ffff",
        )]);
    let stale = quick_view_state(real_only, ResultViewer::Nyquist);
    assert!(matches!(
        resolve_quick_view(&stale),
        Err(HardcopySourceError::UnavailableRetainedSource { .. })
    ));

    let complex = AnalysisResult::new(10, AnalysisType::Ac, "AC").with_waveforms(vec![
        RetainedTrace::new(
            "S(1,1)",
            (0..16).map(|index| index as f64).collect::<Vec<_>>(),
            vec![0.0; 16],
            "#00ffff",
        )
        .with_complex_components(
            "S(1,1)",
            (0..16).map(|index| index as f64 / 16.0).collect::<Vec<_>>(),
            (0..16)
                .map(|index| -(index as f64) / 32.0)
                .collect::<Vec<_>>(),
        ),
    ]);
    let state = quick_view_state(complex.clone(), ResultViewer::Nyquist);
    let resolved = resolve_quick_view(&state).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected complex plot")
    };
    assert_eq!(plot.viewer, ResultViewer::Nyquist);
    assert_eq!(
        plot.traces[0].source_samples[1],
        ((1.0f64 / 16.0).to_bits(), (-1.0f64 / 32.0).to_bits())
    );

    let smith = quick_view_state(complex, ResultViewer::Smith);
    assert!(matches!(
        resolve_quick_view(&smith),
        Err(HardcopySourceError::UnavailableRetainedSource { .. })
    ));
}

#[test]
fn an_operating_point_of_devices_alone_prints_what_each_reports() {
    let analysis = AnalysisResult::new(1, AnalysisType::DcOp, "OP").with_device_op(
        rspice_core::circuit::DeviceOpReport {
            entries: vec![rspice_core::circuit::DeviceOpEntry {
                name: "M1".to_owned(),
                device_kind: "MOSFET",
                region: Some("saturation"),
                params: vec![("gm", 1.25e-3), ("vds", 0.8)],
                module: None,
            }],
        },
    );
    let state = quick_view_state(analysis, ResultViewer::Op);
    let resolved = resolve_quick_view(&state).expect("device-only OP resolves");
    let tables = printed_tables(resolved.semantic_document());
    // Each column names its unit, so a cell states the number and its prefix.
    let devices = &tables[0];
    let reading = |unit: &str| {
        let column = devices.columns.iter().position(|head| head.ends_with(unit));
        column.map(|column| devices.rows[0][column].as_str())
    };
    assert_eq!(devices.rows[0][..2], ["M1", "saturation"]);
    assert_eq!(reading("(V)"), Some("800.0 m"));
    assert_eq!(reading("(S)"), Some("1.250 m"));
}

#[test]
fn project_visualization_hardcopy_uses_the_selected_pane_not_the_first_pane() {
    let binding = DatasetBinding::new(DatasetId::new(), ContentDigest::from_bytes([0x7d; 32]));
    let dataset = SourceDataset::new(
        binding,
        vec![
            SourceColumn::new("x", "X", ValueType::Real, ColumnRole::Coordinate, None).unwrap(),
            SourceColumn::new("y", "Y", ValueType::Real, ColumnRole::Signal, None).unwrap(),
        ],
        vec![SourceRow::new(vec![
            TypedValue::Real(0.0),
            TypedValue::Real(1.0),
        ])],
    )
    .unwrap();
    let mut document = VisualizationDocument::new("Selected pane", vec![dataset]).unwrap();
    let page_id = document.pages()[0].id;
    let first_pane = document.panes()[0].id;
    let pane_binding = rspice_app_state::results::visualization_document::PaneDataBinding {
        analysis_id: rspice_app_state::product::AnalysisInstanceId::new(),
        dataset: binding,
    };
    document
        .transact(
            document.revision(),
            vec![DocumentEdit::SetPaneSource {
                pane_id: first_pane,
                viewer_id: "viewer-waveform".to_owned(),
                binding: Some(pane_binding),
            }],
        )
        .unwrap();
    let receipt = document
        .transact(
            document.revision(),
            vec![DocumentEdit::AddBoundPane(
                rspice_app_state::results::visualization_document::NewPane {
                    page_id,
                    title: "Selected second pane".to_owned(),
                    kind: rspice_app_state::results::visualization_document::PaneKind::Cartesian,
                    viewer_id: "viewer-waveform".to_owned(),
                    binding: Some(pane_binding),
                    placement:
                        rspice_app_state::results::visualization_document::PanePlacement::Below {
                            anchor_pane_id: first_pane,
                        },
                    plotted: Vec::new(),
                },
            )],
        )
        .unwrap();
    let second_pane = receipt
        .created
        .iter()
        .find_map(|entity| match entity {
            EntityRef::Pane(id) => Some(*id),
            _ => None,
        })
        .unwrap();
    let document_id = document.id();
    let mut state = AppState::default();
    let project = &mut state.model.workspace.content;
    project.visualization_documents.push(document);
    state
        .results
        .results
        .session
        .select_persistent_document_pane(document_id, second_pane);

    let (_, _, selected) =
        active_visualization_document_pane(&state.model, &*state.results, document_id).unwrap();
    assert_eq!(selected.id, second_pane);
    assert_eq!(selected.title, "Selected second pane");
}

#[test]
fn qpnoise_result_noise_figure_export_preserves_signed_output_frequencies() {
    let result = rspice_app_runs::simulation::results::qpnoise_retained_test_fixture();
    // Two cross spectra are nothing throughout, which a logarithmic ordinate has no place for.
    let expected = result.waveforms.len() - 2;
    let state = quick_view_state(result, ResultViewer::NoiseContrib);
    let resolved = resolve_quick_view(&state).unwrap();
    // Seven units, each on a pane of its own, take two pages, and the totals
    // follow them.
    let HardcopySemanticDocument::Aggregate(pages) = resolved.semantic_document() else {
        panic!("the panes and the totals are pages of their own")
    };
    let plots: Vec<_> = pages
        .children
        .iter()
        .filter_map(|page| match page.document.as_ref() {
            HardcopySemanticDocument::Plot(plot) => Some(plot),
            _ => None,
        })
        .collect();
    assert!(
        plots
            .iter()
            .all(|plot| plot.viewer == ResultViewer::NoiseContrib)
    );
    let traces = plots.iter().flat_map(|plot| &plot.traces);
    assert_eq!(traces.clone().count(), expected);
    assert!(
        traces
            .flat_map(|t| &t.source_samples)
            .any(|p| f64::from_bits(p.0) < 0.0)
    );
}

fn sheet_definition(name: &str) -> SheetDefinition {
    SheetDefinition {
        name: name.to_owned(),
    }
}
