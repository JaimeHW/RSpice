//! Creating a result document through a whole application: what the New
//! result document form opens on and offers, and a commit the project owns.

use super::strip_tabs;
use crate::workbench::RSpiceApp;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_results::workbench::documents::result_document::create_document::*;
use rspice_app_state::results::visualization_document::ResultDocumentTracking;
use rspice_app_state::state::AnalysisResult;
use rspice_app_state::state::AnalysisResultFamilyMetadata;
use rspice_app_state::state::AnalysisResultPayload;
use rspice_app_state::state::AnalysisType;
use rspice_app_state::state::DigitalEventPointEvidence;
use rspice_app_state::state::DigitalEventTraceEvidence;
use rspice_app_state::state::RetainedTrace;
use rspice_app_state::state::SimulationRun;
use rspice_app_state::state::SimulationRunLifecycle;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
use rspice_results::document_creation::ResultDocumentLayout;
use rspice_results_ui::create_document::CreateResultDocumentDialogState;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

fn retained_run_with(analysis_type: AnalysisType) -> SimulationRun {
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses
        .push(analysis_of(11, analysis_type, "analysis"));
    run
}

/// An analysis of `analysis_type` holding V(in) and V(out) over three
/// points, labelled `label`.
fn analysis_of(id: u64, analysis_type: AnalysisType, label: &str) -> AnalysisResult {
    let (names, x) = if analysis_type.is_bode_response() {
        (["|V(in)|", "|V(out)|"], vec![1.0, 2.0, 3.0])
    } else if analysis_type.is_raw_frequency_curve() {
        (["V(in)", "V(out)"], vec![1.0, 2.0, 3.0])
    } else {
        (["V(in)", "V(out)"], vec![0.0, 0.5, 1.0])
    };
    AnalysisResult::new(id, analysis_type, label).with_waveforms(
        names
            .iter()
            .map(|name| RetainedTrace::new(*name, x.clone(), vec![0.0, 1.0, 0.0], "#55aaff"))
            .collect(),
    )
}

/// The form over the analysis at `analysis` of `run`, drawn on `viewer` in
/// `layout`, plotting `signals`, under a name the reader typed.
fn draft(
    name: &str,
    run: &SimulationRun,
    analysis: usize,
    viewer: &str,
    layout: ResultDocumentLayout,
    signals: &[&str],
) -> CreateResultDocumentDialogState {
    CreateResultDocumentDialogState {
        open: true,
        name: name.to_owned(),
        name_touched: true,
        dataset_id: Some(run.dataset_id),
        analysis: Some(analysis),
        viewer_id: viewer.to_owned(),
        layout,
        signals: signals.iter().map(|signal| (*signal).to_owned()).collect(),
        validation_error: None,
    }
}

/// A finished run holding a transient and, second, an AC analysis.
fn transient_and_ac_run() -> SimulationRun {
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses
        .push(analysis_of(11, AnalysisType::Transient, "Step response"));
    run.analyses
        .push(analysis_of(12, AnalysisType::Ac, "Loop gain"));
    run
}

#[test]
fn the_sheets_offered_are_the_ones_that_draw_the_chosen_analysis() {
    let mut app = RSpiceApp::test_instance();
    let run = transient_and_ac_run();
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    let sheets = |analysis: usize| -> Vec<&'static str> {
        let form = draft(
            "x",
            &run,
            analysis,
            "",
            ResultDocumentLayout::SinglePane,
            &[],
        );
        choices(app.state.results_reads(), &form)
            .viewers
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    };

    let transient = sheets(0);
    assert!(transient.contains(&"viewer-waveform"), "{transient:?}");
    assert!(!transient.contains(&"viewer-bode"), "{transient:?}");
    let ac = sheets(1);
    assert!(ac.contains(&"viewer-bode"), "{ac:?}");
    assert!(!ac.contains(&"viewer-waveform"), "{ac:?}");
}

/// A PRBS-7 bit stream of `bits` bits, a nanosecond each, whose edges take
/// the first fifth of a bit, sampled twenty times a bit.
fn bit_stream(bits: usize) -> (Vec<f64>, Vec<f64>) {
    const BIT: f64 = 1e-9;
    const SAMPLES: usize = 20;
    let mut register: u8 = 0x7f;
    let levels: Vec<f64> = (0..bits)
        .map(|_| {
            let bit = ((register >> 6) ^ (register >> 5)) & 1;
            register = ((register << 1) | bit) & 0x7f;
            f64::from(bit)
        })
        .collect();
    let mut time = Vec::with_capacity(bits * SAMPLES);
    let mut value = Vec::with_capacity(bits * SAMPLES);
    for (index, &level) in levels.iter().enumerate() {
        let from = levels[index.saturating_sub(1)];
        for sample in 0..SAMPLES {
            let along = sample as f64 / SAMPLES as f64;
            time.push((index as f64 + along) * BIT);
            value.push(from + (level - from) * (along / 0.2).min(1.0));
        }
    }
    (time, value)
}

/// The eye is offered only for a transient it folds, as its sheet folds one
/// before it draws: a bit stream, never a step response, whose eye would
/// only say it has no usable source; and the eye chosen is the sheet made.
#[test]
fn the_eye_is_offered_only_for_a_transient_it_folds() {
    let mut app = RSpiceApp::test_instance();
    let (time, data) = bit_stream(300);
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(11, AnalysisType::Transient, "Link").with_waveforms(vec![
            RetainedTrace::new("V(data)", time, data, String::new()),
        ]),
    );
    run.analyses
        .push(analysis_of(12, AnalysisType::Transient, "Step response"));
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    let eye = |analysis: usize| {
        draft(
            "Eye review",
            &run,
            analysis,
            "eye-viewer",
            ResultDocumentLayout::SinglePane,
            &[],
        )
    };
    let offered = |analysis: usize| {
        choices(app.state.results_reads(), &eye(analysis))
            .viewers
            .iter()
            .any(|(id, _)| *id == "eye-viewer")
    };

    assert!(offered(0), "the bit stream's eye is offered");
    assert!(!offered(1), "the step response's eye is not");
    let bit_stream_eye = eye(0);
    let resolved = resolve_draft(app.state.results_reads(), &bit_stream_eye)
        .expect("the bit stream's eye resolves");
    assert_eq!(resolved.viewer.id, "eye-viewer");
    assert!(
        resolve_draft(app.state.results_reads(), &eye(1)).is_err(),
        "the step response's eye is refused"
    );
}

/// The form opens on what Results shows: the run, the analysis the data
/// browser picked (not the run's first), the sheet on the canvas, and the
/// signals plotted, named for the run and the analysis.
#[test]
fn the_form_opens_on_the_run_analysis_and_sheet_results_shows() {
    let mut app = RSpiceApp::test_instance();
    let older = retained_run_with(AnalysisType::Transient);
    let shown = transient_and_ac_run();
    app.state.model.simulation.retained.runs = vec![older, shown.clone()].into();
    assert!(app.state.model.simulation.select_run_analysis(1, 1));
    app.state.results.results.session.viewer = ResultViewer::Nyquist;

    open(&mut app.state.results_parts());

    let form = &app.state.results.create_result_document;
    assert!(form.open);
    assert_eq!(form.dataset_id, Some(shown.dataset_id));
    assert_eq!(form.analysis, Some(1));
    assert_eq!(form.viewer_id, "viewer-bode");
    assert_eq!(form.signals, ["|V(in)|", "|V(out)|"]);
    assert_eq!(form.name, format!("{} \u{2014} Loop gain", shown.name()));
    assert!(!form.name_touched);
}

/// A second document over the same analysis is offered the same name with
/// the first free number after it, never a bare counter.
#[test]
fn the_default_name_says_what_it_shows_and_is_never_taken() {
    let mut app = RSpiceApp::test_instance();
    let run = transient_and_ac_run();
    let base = format!("{} \u{2014} Step response", run.name());
    app.state.model.simulation.retained.runs = vec![run].into();
    assert!(app.state.model.simulation.select_run_analysis(0, 0));

    open(&mut app.state.results_parts());
    assert_eq!(app.state.results.create_result_document.name, base);
    commit(&mut app.state.results_parts()).expect("the first document commits");
    open(&mut app.state.results_parts());

    assert_eq!(
        app.state.results.create_result_document.name,
        format!("{base} 2")
    );
    commit(&mut app.state.results_parts()).expect("the offered name is free");
}

/// Choosing another analysis moves the sheet to one that draws it, ticks
/// its plotted signals, and renames an untouched name; a typed name stays.
#[test]
fn choosing_another_analysis_follows_with_sheet_signals_and_an_untouched_name() {
    let mut app = RSpiceApp::test_instance();
    let run = transient_and_ac_run();
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    assert!(app.state.model.simulation.select_run_analysis(0, 0));
    open(&mut app.state.results_parts());
    let before = app.state.results.create_result_document.clone();
    assert_eq!(before.viewer_id, "viewer-waveform");

    let mut form = before.clone();
    form.analysis = Some(1);
    reconcile(app.state.results_reads(), &before, &mut form);
    assert_eq!(form.viewer_id, "viewer-bode");
    assert_eq!(form.signals, ["|V(in)|", "|V(out)|"]);
    assert_eq!(form.name, format!("{} \u{2014} Loop gain", run.name()));

    let mut typed = before.clone();
    typed.name = "Loop gain review".to_owned();
    typed.name_touched = true;
    let held = typed.clone();
    typed.analysis = Some(1);
    reconcile(app.state.results_reads(), &held, &mut typed);
    assert_eq!(typed.name, "Loop gain review");
}

/// The document's panes plot the signals ticked in the form and no other;
/// with none ticked the pane plots nothing until the reader adds a signal.
#[test]
fn the_document_plots_the_signals_ticked_in_the_form() {
    let mut app = RSpiceApp::test_instance();
    let run = transient_and_ac_run();
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    let plotted = |app: &mut RSpiceApp, name: &str, ticked: &[&str]| {
        app.state.results.create_result_document = draft(
            name,
            &run,
            0,
            "viewer-waveform",
            ResultDocumentLayout::SinglePane,
            ticked,
        );
        let document_id = commit(&mut app.state.results_parts()).expect("document commits");
        app.state
            .model
            .workspace
            .content
            .visualization_document(document_id)
            .expect("the project owns it")
            .traces()
            .iter()
            .map(|trace| trace.label.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(plotted(&mut app, "Inputs", &["V(in)"]), ["V(in)"]);
    assert_eq!(plotted(&mut app, "Empty", &[]), Vec::<String>::new());
}

/// Several panes spread the ticked signals by unit, as a run opens with a
/// strip per unit: the voltages fill the first pane and the currents the
/// next, in the order the page lays them out, and in four panes the two
/// past the units start empty: top left, top right, then the bottom row.
#[test]
fn panes_spread_the_ticked_signals_by_unit() {
    let mut app = RSpiceApp::test_instance();
    let signals = ["V(in)", "I(R1)", "V(out)", "I(C1)"];
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(11, AnalysisType::Transient, "Step response").with_waveforms(
            signals
                .iter()
                .map(|name| {
                    RetainedTrace::new(
                        *name,
                        vec![0.0, 0.5, 1.0],
                        vec![0.0, 1.0, 0.0],
                        String::new(),
                    )
                })
                .collect(),
        ),
    );
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    let mut panes = |layout: ResultDocumentLayout| {
        app.state.results.create_result_document =
            draft(layout.label(), &run, 0, "viewer-waveform", layout, &signals);
        let document_id = commit(&mut app.state.results_parts()).expect("document commits");
        let document = app
            .state
            .model
            .workspace
            .content
            .visualization_document(document_id)
            .expect("the project owns it");
        let mut ordered = document.panes().iter().collect::<Vec<_>>();
        ordered.sort_by_key(|pane| pane.order);
        ordered
            .into_iter()
            .map(|pane| {
                document
                    .traces()
                    .iter()
                    .filter(|trace| trace.pane_id == pane.id)
                    .map(|trace| trace.label.clone())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(
        panes(ResultDocumentLayout::TwoLinkedPanes),
        [vec!["V(in)", "V(out)"], vec!["I(R1)", "I(C1)"]]
    );
    assert_eq!(
        panes(ResultDocumentLayout::EngineeringGrid),
        [
            vec!["V(in)", "V(out)"],
            vec!["I(R1)", "I(C1)"],
            Vec::new(),
            Vec::new()
        ]
    );
}

#[test]
fn commit_is_project_owned_dirty_and_stably_selected() {
    let mut app = RSpiceApp::test_instance();
    let run = retained_run_with(AnalysisType::Transient);
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    app.state.results.create_result_document = draft(
        "Transient review",
        &run,
        0,
        "viewer-waveform",
        ResultDocumentLayout::TwoLinkedPanes,
        &["V(out)"],
    );

    let document_id = commit(&mut app.state.results_parts()).expect("document commits");

    assert!(
        app.state
            .model
            .workspace
            .content
            .visualization_documents_dirty
    );
    let document = app
        .state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .expect("project owns created document");
    assert_eq!(document.title(), "Transient review");
    assert_eq!(document.panes().len(), 2);
    assert_eq!(document.axes().len(), 4);
    // One unit ticked: the first pane plots it and the second starts empty.
    assert_eq!(document.traces().len(), 1);
    assert!(document.traces().iter().all(|trace| {
        trace.pane_id == document.panes()[0].id
            && trace.label == "V(out)"
            && &*trace.coordinate_key == "x"
            && &*trace.signal_key == "y"
            && trace.row_predicates.len() == 3
    }));
    assert_eq!(document.tracking(), ResultDocumentTracking::pinned());
    assert_eq!(
        app.state.workbench.documents.active(Workspace::Results),
        Some(&WorkspaceDocumentId::VisualizationDocument(document_id))
    );
    assert_eq!(
        app.state.workbench.current_route().surface_id(),
        rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::Results
    );
    assert_eq!(
        app.state.results.results.session.viewer,
        ResultViewer::Waves
    );
}

#[test]
fn release_target_table_commits_from_typed_operating_point_without_waveforms() {
    let mut app = RSpiceApp::test_instance();
    let mut analysis = AnalysisResult::new(11, AnalysisType::DcOp, "Operating point");
    analysis.dc_op = Some(rspice_app_state::state::DcOpResult {
        node_voltages: vec![rspice_app_state::state::OperatingPointValue {
            name: "V(out)".to_owned(),
            value: 1.234_567_890_123_456,
            unit: "V".to_owned(),
        }],
        branch_currents: Vec::new(),
        power_dissipation: Vec::new(),
        power: None,
    });
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(analysis);
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    app.state.results.create_result_document = draft(
        "Typed OP datasheet",
        &run,
        0,
        "viewer-table",
        ResultDocumentLayout::SinglePane,
        &[],
    );

    let document_id = commit(&mut app.state.results_parts()).expect("typed OP table commits");
    let document = app
        .state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .expect("workspace owns typed table");
    assert_eq!(document.panes()[0].viewer_id, "viewer-table");
    assert_eq!(document.axes().len(), 2);
    assert!(document.traces().is_empty());
    assert!(
        app.state.model.simulation.retained.runs[0].analyses[0]
            .waveforms
            .is_empty()
    );
}

#[test]
fn typed_release_target_campaign_viewers_commit_with_embedded_source_evidence() {
    let events = AnalysisResult::new(21, AnalysisType::Transient, "TRAN events")
        .with_result_payload(AnalysisResultPayload::TransientEvents {
            voltage_impulses: None,
            current_impulses: None,
            digital_traces: vec![DigitalEventTraceEvidence {
                node_name: "clk".to_owned(),
                points: vec![
                    DigitalEventPointEvidence {
                        time_s: 0.0,
                        value_code: 0,
                    },
                    DigitalEventPointEvidence {
                        time_s: 1.0e-9,
                        value_code: 1,
                    },
                ]
                .into(),
            }],
            real_traces: Vec::new(),
            digital_buses: Vec::new(),
            hdl_sources: Vec::new(),
        });
    let optimization = AnalysisResult::new(23, AnalysisType::Optimization, "Optimization")
        .with_family_metadata(AnalysisResultFamilyMetadata::Optimization {
            best_objectives: Vec::new(),
            best_constraints: Vec::new(),
            iterations: vec![0.0, 1.0],
            best_cost: 0.25,
            best_variables: [("w".to_owned(), 1.5e-6)].into_iter().collect(),
            converged: true,
        })
        .with_waveforms(vec![
            RetainedTrace::new("OPT_COST", vec![0.0, 1.0], vec![1.0, 0.25], "#ffbd2e"),
            RetainedTrace::new("OPT_w", vec![0.0, 1.0], vec![1.0e-6, 1.5e-6], "#00aaff"),
        ]);
    // A `.STEP` held in one analysis: one value per point.
    let sweep = AnalysisResult::new(24, AnalysisType::Parametric, "STEP")
        .with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            vec![1e3, 2e3, 4e3],
            vec![0.5, 1.0 / 3.0, 0.2],
            "#00aaff",
        )])
        .with_family_metadata(AnalysisResultFamilyMetadata::Parametric {
            target: "PARAM r".to_owned(),
            sweep_values: vec![1e3, 2e3, 4e3],
            failed_points: Vec::new(),
            member_measurements: Vec::new(),
        });

    for (analysis, viewer_id) in [
        (events, "viewer-digital-events"),
        (optimization, "viewer-optimization"),
        (sweep, "viewer-sweep"),
    ] {
        let mut app = RSpiceApp::test_instance();
        let mut run = SimulationRun::new(31);
        run.lifecycle = SimulationRunLifecycle::Completed;
        run.analyses.push(analysis);
        let dataset_id = run.dataset_id;
        app.state.model.simulation.retained.runs = vec![run.clone()].into();
        app.state.results.create_result_document = draft(
            &format!("{viewer_id} review"),
            &run,
            0,
            viewer_id,
            ResultDocumentLayout::SinglePane,
            &[],
        );

        let document_id =
            commit(&mut app.state.results_parts()).expect("typed release-target viewer commits");
        let document = app
            .state
            .model
            .workspace
            .content
            .visualization_document(document_id)
            .expect("workspace owns typed document");
        assert_eq!(document.panes()[0].viewer_id, viewer_id);
        // The document reads the run it was made from; it holds no copy.
        let source = &document.datasets()[0];
        assert_eq!(source.binding().dataset_id, dataset_id);
        assert!(source.rows().is_empty());
        assert!(
            source
                .run_source()
                .is_some_and(|run| run.analyses().len() == 1)
        );
    }
}

#[test]
fn duplicate_name_revalidation_leaves_project_unchanged() {
    let mut app = RSpiceApp::test_instance();
    let run = retained_run_with(AnalysisType::Transient);
    app.state.model.simulation.retained.runs = vec![run.clone()].into();
    let draft = draft(
        "Transient review",
        &run,
        0,
        "viewer-waveform",
        ResultDocumentLayout::SinglePane,
        &["V(out)"],
    );
    app.state.results.create_result_document = draft.clone();
    commit(&mut app.state.results_parts()).expect("first document commits");
    app.state.results.create_result_document = draft;
    let before = app
        .state
        .model
        .workspace
        .content
        .visualization_documents
        .len();

    assert!(commit(&mut app.state.results_parts()).is_err());
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .visualization_documents
            .len(),
        before
    );
}

/// The Results workspace of a whole application, drawn frame by frame with
/// AccessKit on, over one retained transient run and an open project.
#[cfg(not(target_arch = "wasm32"))]
struct ResultsWindow {
    ctx: egui::Context,
    app: RSpiceApp,
    frame: eframe::Frame,
    time: f64,
    dataset_id: rspice_app_state::product::DatasetId,
}

#[cfg(not(target_arch = "wasm32"))]
impl ResultsWindow {
    fn new() -> Self {
        Self::over(retained_run_with(AnalysisType::Transient))
    }

    /// The window over `run`.
    fn over(mut run: SimulationRun) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        // A project saves a run only once its provenance is classified.
        run.restore_provenance(
            rspice_app_state::state::SimulationRunProvenance::LegacyUnattributed,
        )
        .expect("the fixture run is explicitly legacy");
        let dataset_id = run.dataset_id;
        app.state.model.simulation.retained.runs = vec![run].into();
        assert!(app.state.model.simulation.select_run(0));
        app.state.workbench.activate(Workspace::Results);
        Self {
            ctx,
            app,
            frame: eframe::Frame::_new_kittest(),
            time: 0.0,
            dataset_id,
        }
    }

    /// One frame carrying `events`.
    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 0.1;
        let (app, frame) = (&mut self.app, &mut self.frame);
        self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(1440.0, 900.0),
                )),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, frame),
        )
    }

    /// Three frames, the first carrying `events`; the last one's nodes.
    fn frames(
        &mut self,
        mut events: Vec<egui::Event>,
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        let mut nodes = Vec::new();
        for _ in 0..3 {
            nodes = self
                .frame(std::mem::take(&mut events))
                .platform_output
                .accesskit_update
                .map(|update| update.nodes)
                .unwrap_or_default();
        }
        nodes
    }

    /// What egui wrote, over the last of three frames, of a widget id two
    /// widgets used.
    fn id_clashes(&mut self) -> Vec<String> {
        let mut clashes = Vec::new();
        for _ in 0..3 {
            let output = self.frame(Vec::new());
            let mut texts = Vec::new();
            for clipped in &output.shapes {
                painted_texts(&clipped.shape, &mut texts);
            }
            clashes = texts
                .into_iter()
                .filter(|text| text.contains("use of widget ID"))
                .collect();
        }
        clashes
    }

    /// Frames until no pane is still preparing what it derives from the
    /// transient, which the spectrum and the eye work out off the frame; the
    /// last one's nodes.
    fn settled_frames(&mut self) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        let preparing = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| {
            nodes.iter().any(|(_, node)| {
                node.label()
                    .is_some_and(|label| label.starts_with("Preparing derived data"))
            })
        };
        let mut nodes = self.frames(Vec::new());
        for _ in 0..1_000 {
            if !preparing(&nodes) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            nodes = self.frames(Vec::new());
        }
        nodes
    }

    /// Create a two-pane waveform document named `name` over the run, the
    /// way the New result document form commits it.
    fn create(
        &mut self,
        name: &str,
    ) -> Result<rspice_app_state::product::ResultDocumentId, CreateResultDocumentError> {
        self.create_in(name, ResultDocumentLayout::TwoLinkedPanes, &["V(out)"])
    }

    /// Create a waveform document named `name` over the run in `layout`,
    /// plotting `signals`, the way the New result document form commits it.
    fn create_in(
        &mut self,
        name: &str,
        layout: ResultDocumentLayout,
        signals: &[&str],
    ) -> Result<rspice_app_state::product::ResultDocumentId, CreateResultDocumentError> {
        self.app.state.results.create_result_document = CreateResultDocumentDialogState {
            open: true,
            name: name.to_owned(),
            name_touched: true,
            dataset_id: Some(self.dataset_id),
            analysis: Some(0),
            viewer_id: "viewer-waveform".to_owned(),
            layout,
            signals: signals.iter().map(|signal| (*signal).to_owned()).collect(),
            validation_error: None,
        };
        commit(&mut self.app.state.results_parts())
    }

    /// What the last of a few frames paints in words.
    fn painted(&mut self) -> Vec<String> {
        let mut output = self.frame(Vec::new());
        for _ in 0..2 {
            output = self.frame(Vec::new());
        }
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            painted_texts(&clipped.shape, &mut texts);
        }
        texts
    }

    /// Save the project to a fresh file. Each save
    /// takes a folder of its own: tests that start together can read the
    /// same clock, and two saves into one folder find each other's lease.
    fn save(&mut self) {
        use rspice_app_services::workbench::lifecycle::project_lifecycle::{
            DestinationAuthority, SaveScope, save_native,
        };
        let folder = std::env::temp_dir().join(format!(
            "rspice-result-document-marks-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&folder).expect("create the test folder");
        save_native(
            &mut self.app.state,
            SaveScope::AllDocuments,
            &folder.join("marks.rspiceproj"),
            DestinationAuthority::UserSelected,
        )
        .expect("save the project");
        let _ = std::fs::remove_dir_all(&folder);
    }

    fn project_unsaved(&self) -> bool {
        rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes(
            &self.app.state,
        )
    }

    /// Whether the result history, with the documents that view it, waits
    /// for its own write.
    #[cfg(not(target_arch = "wasm32"))]
    fn results_unsaved(&self) -> bool {
        rspice_app_services::workbench::lifecycle::project_lifecycle::results_unsaved(
            &self.app.state,
        )
    }

    /// Click `node`, as AccessKit's default action does; the last frame's
    /// nodes.
    fn click(
        &mut self,
        node: egui::accesskit::NodeId,
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        self.frames(vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: node,
                data: None,
            },
        )]);
        self.frames(Vec::new())
    }

    /// Press and release `button` at `at`, as a mouse does.
    fn press(&mut self, at: egui::Pos2, button: egui::PointerButton) {
        let event = |pressed| egui::Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frames(vec![egui::Event::PointerMoved(at), event(true)]);
        self.frames(vec![event(false)]);
    }

    /// Choose the button labelled `label`: a menu's item.
    fn choose(&mut self, label: &str) {
        let nodes = self.frames(Vec::new());
        let (button, _) = nodes
            .iter()
            .find(|(_, node)| {
                node.role() == egui::accesskit::Role::Button && node.label() == Some(label)
            })
            .unwrap_or_else(|| panic!("{label} is offered"));
        self.click(*button);
    }

    /// The name the strip's first tab gives the window's run.
    fn run_name(&self) -> String {
        self.app.state.model.simulation.retained.runs[0]
            .name()
            .to_owned()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn drawn(
    nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)],
    role: egui::accesskit::Role,
    label: &str,
) -> bool {
    nodes
        .iter()
        .any(|(_, node)| node.role() == role && node.label() == Some(label))
}

/// Whether a label of `nodes` reads `words`, as AccessKit gives a label's
/// words: as its value.
fn stated(nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)], words: &str) -> bool {
    nodes
        .iter()
        .any(|(_, node)| node.role() == egui::accesskit::Role::Label && node.value() == Some(words))
}

/// What the Results workspace draws, through whole frames of the
/// application, once a result document is created: the stage draws the
/// document, the strip gives it a tab after the run's and brings it forward,
/// and the document's bar names its state in the same frame. The run's tab,
/// chosen again, keeps the saved document and puts the run's own viewer
/// back, and the state goes with the document's bar; a middle click closes
/// the document's tab and keeps the document.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_created_document_is_drawn_under_a_tab_of_its_own() {
    use egui::accesskit::Role;

    // What only a document draws: the stage's bar offers to add a pane over
    // it. No test made this run, so the bar claims nothing of a newer run or
    // a changed design. The strip offers a new document over either.
    const CREATE: &str = "New result document\u{2026}";
    const DOCUMENT_STAGE: &str = "Add a pane to this result document";
    let mut window = ResultsWindow::new();
    let run = window.run_name();
    let document_states = ["Historical"];
    let nodes = window.frames(Vec::new());
    assert!(
        drawn(&nodes, Role::Button, CREATE),
        "the strip offers no new document"
    );
    assert!(!drawn(&nodes, Role::Button, DOCUMENT_STAGE));
    assert_eq!(
        strip_tabs::labels(&nodes),
        [run.clone()],
        "the run's tab stands alone"
    );

    let document_id = window.create("Transient review").expect("document commits");
    let nodes = window.frames(Vec::new());
    assert!(
        drawn(&nodes, Role::Button, DOCUMENT_STAGE),
        "the stage draws the created document"
    );
    for state in document_states {
        assert!(
            !stated(&nodes, state) && !drawn(&nodes, Role::Button, state),
            "the document's bar claims {state} of a run no test made"
        );
    }
    let tabs = strip_tabs::tabs(&nodes);
    assert_eq!(
        strip_tabs::labels(&nodes),
        [run.as_str(), "Transient review"]
    );
    assert!(
        tabs[1].selected && !tabs[0].selected,
        "the document's tab is not the one in front"
    );

    let nodes = window.click(tabs[0].id);
    let kept = |window: &ResultsWindow| {
        let content = &window.app.state.model.workspace.content;
        content.visualization_document(document_id).is_some()
    };
    assert!(
        kept(&window),
        "choosing the run's tab deleted the saved document"
    );
    assert!(
        !drawn(&nodes, Role::Button, DOCUMENT_STAGE),
        "the stage keeps the document over the run"
    );
    let tabs = strip_tabs::tabs(&nodes);
    assert!(tabs[0].selected && !tabs[1].selected);

    window.press(tabs[1].centre, egui::PointerButton::Middle);
    assert!(kept(&window), "closing the tab deleted the saved document");
    assert_eq!(
        strip_tabs::labels(&window.frames(Vec::new())),
        [run],
        "the closed document still has a tab"
    );
}

/// The analysis tags the frame writes, top to bottom and left to right, each
/// with whether it reports itself selected: one for each strip a waveform
/// document's panes draw, at the start of its top pane's legend row, or of
/// a row of its own where it has no pane.
#[cfg(not(target_arch = "wasm32"))]
fn analysis_tags(
    nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)],
) -> Vec<(egui::Rect, bool)> {
    let mut tags = nodes
        .iter()
        .filter(|(_, node)| {
            node.role() == egui::accesskit::Role::Label
                && (node.value() == Some("TR") || node.label() == Some("TR"))
        })
        .filter_map(|(_, node)| Some((node_rect(node)?, node.is_selected() == Some(true))))
        .collect::<Vec<_>>();
    tags.sort_by(|a, b| {
        a.0.top()
            .total_cmp(&b.0.top())
            .then(a.0.left().total_cmp(&b.0.left()))
    });
    tags
}

/// Where each analysis tag of [`analysis_tags`] stands.
#[cfg(not(target_arch = "wasm32"))]
fn analysis_rows(window: &mut ResultsWindow) -> Vec<egui::Pos2> {
    analysis_tags(&window.frames(Vec::new()))
        .into_iter()
        .map(|(tag, _)| tag.center())
        .collect()
}

/// A press in a document's inactive pane makes it the active pane, and the
/// menu of a pane's legend row, opened on its analysis tag, moves the pane
/// and removes it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_press_activates_a_pane_and_its_analysis_row_moves_and_removes_it() {
    use egui::PointerButton;
    use rspice_app_results::workbench::documents::result_document::persistent_document::ordered_page_panes;

    let mut window = ResultsWindow::new();
    let document_id = window.create("Transient review").expect("document commits");
    let panes = |window: &ResultsWindow| {
        let content = &window.app.state.model.workspace.content;
        let document = content
            .visualization_document(document_id)
            .expect("the saved document");
        ordered_page_panes(document.panes(), &document.pages()[0])
            .into_iter()
            .map(|pane| pane.id)
            .collect::<Vec<_>>()
    };
    let active = |window: &ResultsWindow| {
        let session = &window.app.state.results.results.session;
        session.persistent_document_pane(document_id)
    };
    let [first, second] = panes(&window)[..] else {
        panic!("the document has two panes");
    };
    assert_eq!(active(&window), Some(first));

    let rows = analysis_rows(&mut window);
    assert_eq!(rows.len(), 2, "each pane writes its analysis tag");
    window.press(rows[1], PointerButton::Primary);
    assert_eq!(
        active(&window),
        Some(second),
        "a press in the second pane did not make it active"
    );

    let rows = analysis_rows(&mut window);
    window.press(rows[1], PointerButton::Secondary);
    window.choose("Move pane earlier");
    assert_eq!(panes(&window), [second, first]);

    let rows = analysis_rows(&mut window);
    window.press(rows[0], PointerButton::Secondary);
    window.choose("Remove pane");
    assert_eq!(panes(&window), [first]);
}

/// A document pane's analysis tag as one frame draws it.
#[cfg(not(target_arch = "wasm32"))]
struct AnalysisRowMark {
    /// Where it stands.
    at: egui::Pos2,
    /// It reports itself selected.
    selected: bool,
    /// Something is filled in the accent's selected-row wash under it.
    filled: bool,
    /// It reads in full text, not dim.
    full: bool,
}

/// The analysis tags the frame writes, top to bottom and left to right,
/// with the texts the frame paints.
#[cfg(not(target_arch = "wasm32"))]
fn analysis_row_marks(window: &mut ResultsWindow) -> (Vec<AnalysisRowMark>, Vec<String>) {
    fn fills(shape: &egui::Shape, color: egui::Color32, rects: &mut Vec<egui::Rect>) {
        match shape {
            egui::Shape::Rect(rect) if rect.fill == color => rects.push(rect.rect),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    fills(shape, color, rects);
                }
            }
            _ => {}
        }
    }
    /// Where each painted "TR" stands, and its ink.
    fn tags(shape: &egui::Shape, found: &mut Vec<(egui::Rect, egui::Color32)>) {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == "TR" => {
                let ink = text
                    .galley
                    .job
                    .sections
                    .first()
                    .map_or(text.fallback_color, |section| section.format.color);
                found.push((text.visual_bounding_rect(), ink));
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    tags(shape, found);
                }
            }
            _ => {}
        }
    }
    let mut output = window.frame(Vec::new());
    for _ in 0..2 {
        output = window.frame(Vec::new());
    }
    let tokens = rspice_ui_kit::tokens::Tokens::get(&window.ctx);
    let (mut filled, mut texts, mut inks) = (Vec::new(), Vec::new(), Vec::new());
    for clipped in &output.shapes {
        fills(&clipped.shape, tokens.color.accent_dim, &mut filled);
        painted_texts(&clipped.shape, &mut texts);
        tags(&clipped.shape, &mut inks);
    }
    let nodes = output
        .platform_output
        .accesskit_update
        .map(|update| update.nodes)
        .unwrap_or_default();
    let rows = analysis_tags(&nodes)
        .into_iter()
        .map(|(tag, selected)| AnalysisRowMark {
            at: tag.center(),
            selected,
            filled: filled.iter().any(|fill| fill.contains(tag.center())),
            full: inks
                .iter()
                .find(|(at, _)| tag.expand(1.0).contains(at.center()))
                .is_some_and(|(_, ink)| *ink == tokens.color.text),
        })
        .collect::<Vec<_>>();
    (rows, texts)
}

/// The pane a reader works in, on a page of two, is the one whose analysis
/// tag reads in full text, the other's dim, with nothing filled under
/// either, and the inspector names it by its place: a press in the other
/// pane moves both.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_press_in_another_pane_moves_the_full_tag_and_the_inspectors_pane() {
    let marks = |rows: &[AnalysisRowMark]| {
        rows.iter()
            .map(|row| (row.selected, row.filled, row.full))
            .collect::<Vec<_>>()
    };
    let mut window = ResultsWindow::new();
    window.create("Transient review").expect("document commits");

    let (rows, texts) = analysis_row_marks(&mut window);
    assert_eq!(
        marks(&rows),
        [(true, false, true), (false, false, false)],
        "the first pane is the one worked in"
    );
    assert!(
        texts.iter().any(|text| text == "Top \u{b7} analysis"),
        "the inspector names the top pane: {texts:?}"
    );

    window.press(rows[1].at, egui::PointerButton::Primary);
    let (rows, texts) = analysis_row_marks(&mut window);
    assert_eq!(
        marks(&rows),
        [(false, false, false), (true, false, true)],
        "the full tag follows the press into the second pane"
    );
    assert!(
        texts.iter().any(|text| text == "Bottom \u{b7} analysis"),
        "the inspector names the bottom pane: {texts:?}"
    );
    assert!(!texts.iter().any(|text| text == "Top \u{b7} analysis"));
}

/// The bar's control labelled `label`, other than a label's words: where it
/// stands and whether it reads lit.
#[cfg(not(target_arch = "wasm32"))]
fn bar_tool(
    nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)],
    label: &str,
) -> Option<(egui::accesskit::NodeId, egui::Rect, bool)> {
    nodes
        .iter()
        .filter(|(_, node)| node.role() != egui::accesskit::Role::Label)
        .filter(|(_, node)| node.label() == Some(label))
        .find_map(|(id, node)| {
            Some((
                *id,
                node_rect(node)?,
                node.toggled() == Some(egui::accesskit::Toggled::True),
            ))
        })
}

/// The active strip's tools, + Trace and log X, stand on the document's bar,
/// each once and centred on the band above the bar's rule.
/// No row of the strip's own stands over its panes: nothing but the bar
/// offers them, and no control row names the analysis.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_strips_tools_stand_on_the_bar_and_no_control_row_is_drawn() {
    use egui::accesskit::Role;
    let mut window = ResultsWindow::new();
    window.create("Transient review").expect("document commits");
    let nodes = window.settled_frames();
    let (_, bar) =
        labelled(&nodes, Role::Toolbar, "Plot instrument controls").expect("the document's bar");
    for tool in ["+ Trace", "Logarithmic X axis"] {
        let offered: Vec<egui::Rect> = nodes
            .iter()
            .filter(|(_, node)| node.role() != Role::Label && node.label() == Some(tool))
            .filter_map(|(_, node)| node_rect(node))
            .collect();
        assert_eq!(offered.len(), 1, "{tool} is offered once: {offered:?}");
        let control = offered[0];
        assert!(
            bar.contains_rect(control),
            "{tool} stands on the bar: {control:?} on {bar:?}"
        );
        let above = control.top() - bar.top();
        let below = (bar.bottom() - 1.0) - control.bottom();
        assert!(
            (above - below).abs() <= 0.5,
            "{tool} stands {above} below the bar's top and {below} above its rule"
        );
    }
    assert!(
        !nodes
            .iter()
            .any(|(_, node)| node.label() == Some("TR") && node.role() != Role::Label),
        "no control row names the analysis"
    );
    assert_eq!(
        analysis_rows(&mut window).len(),
        2,
        "each pane's legend row starts with its analysis tag"
    );
}

/// The bar's strip tools act on the document's active pane: log X turns its
/// X axis to decades, which the document keeps, and reads lit; + Trace opens
/// the expression editor on the strip.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_bars_strip_tools_act_on_the_documents_active_pane() {
    use rspice_app_state::results::visualization_document::{AxisOrientation, AxisScale};
    let logarithmic = |window: &ResultsWindow, document| {
        window
            .app
            .state
            .model
            .workspace
            .content
            .visualization_document(document)
            .expect("the project owns it")
            .axes()
            .iter()
            .any(|axis| {
                axis.orientation == AxisOrientation::Horizontal
                    && axis.scale == AxisScale::Logarithmic
            })
    };
    let mut window = ResultsWindow::new();
    let document = window.create("Transient review").expect("document commits");
    let nodes = window.settled_frames();
    let (log_x, _, lit) = bar_tool(&nodes, "Logarithmic X axis").expect("the bar offers log X");
    assert!(
        !lit && !logarithmic(&window, document),
        "a new document's time axis is linear"
    );
    window.click(log_x);
    let nodes = window.settled_frames();
    assert!(
        logarithmic(&window, document),
        "log X turns the active pane's time axis to decades, and the document keeps it"
    );
    assert!(
        bar_tool(&nodes, "Logarithmic X axis").is_some_and(|(_, _, lit)| lit),
        "log X reads lit"
    );

    let (expression, _, _) = bar_tool(&nodes, "+ Trace").expect("the bar offers + Trace");
    window.click(expression);
    assert!(
        window
            .app
            .state
            .results
            .results
            .session
            .expr_editor
            .is_some(),
        "+ Trace opens the expression editor"
    );
}

/// The details panel's Active pane section speaks for the strip drawn
/// against a signal the reader works in: its curves against V(in), its unit,
/// both its scales and the window it draws, which its X and Y range fields
/// move and their fit buttons fit. Back on the strip drawn against time, it
/// speaks for that strip again.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_active_pane_section_speaks_for_the_strip_drawn_against_a_signal() {
    use egui::accesskit::{NodeId, Role};
    use rspice_results::result_presentation::{AnalysisPresentationKey, WavePanePresentationKey};
    use rspice_results::visualization_document::Abscissa;
    const FIT: &str = "Fit this axis to the retained data";
    // V(in) ramps 0 to 1.8 V over 1 ms and V(out) falls as it rises.
    let time: Vec<f64> = (0..=100).map(|index| f64::from(index) * 1.0e-5).collect();
    let input: Vec<f64> = time.iter().map(|t| 1.8 * t / 1.0e-3).collect();
    let output: Vec<f64> = input.iter().map(|v| 1.8 - v).collect();
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(11, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(in)", time.clone(), input, "#55aaff").with_unit("V"),
            RetainedTrace::new("V(out)", time, output, "#ffaa55").with_unit("V"),
        ]),
    );
    let mut window = ResultsWindow::over(run);
    // The sheet settles on the run before a strip joins it.
    window.settled_frames();
    let analysis = {
        let run = window
            .app
            .state
            .model
            .simulation
            .active_run()
            .expect("the run");
        AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0])
    };
    window.app.state.results.results.session.xy_strips.push(
        rspice_results_ui::session::XyStrip::new(
            analysis,
            "V",
            Abscissa::Signal {
                name: "V(in)".to_owned(),
            },
        ),
    );
    window.settled_frames();
    // The strip against V(in) is the one worked in, as a press on it makes
    // it.
    window.app.state.results.results.session.activate_xy_strip(
        0,
        WavePanePresentationKey {
            analysis,
            unit: "V".to_owned(),
        },
    );
    let nodes = window.settled_frames();
    type Nodes = [(NodeId, egui::accesskit::Node)];
    let row = |nodes: &Nodes, label: &str| {
        nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label) && node.value().is_some())
            .and_then(|(_, node)| Some((node.value()?.to_owned(), node_rect(node)?)))
    };
    let value = |nodes: &Nodes, label: &str| row(nodes, label).map(|(value, _)| value);
    assert_eq!(
        value(&nodes, "Pane").as_deref(),
        Some("TRAN \u{b7} V(out) vs V(in)"),
        "the section names the strip drawn against V(in)"
    );
    assert_eq!(value(&nodes, "Unit").as_deref(), Some("V"));
    assert_eq!(value(&nodes, "X scale").as_deref(), Some("linear"));
    assert_eq!(value(&nodes, "Y scale").as_deref(), Some("linear"));
    assert_eq!(
        value(&nodes, "Limit mask"),
        None,
        "a strip drawn against a signal draws no specification limit"
    );
    assert_eq!(
        value(&nodes, "X range").as_deref(),
        Some("0 \u{2026} 1.8 V"),
        "its X range reads V(in), not time"
    );

    // Typing an interval into a range field holds the strip's window to it.
    let typed = |window: &mut ResultsWindow, label: &str, text: &str| {
        let nodes = window.frames(Vec::new());
        let (_, field) = row(&nodes, label).unwrap_or_else(|| panic!("no {label:?} field"));
        window.press(field.center(), egui::PointerButton::Primary);
        window.frames(vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: Some(egui::Key::A),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Text(text.to_owned()),
        ]);
        window.frames(
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .to_vec(),
        )
    };
    typed(&mut window, "X range", "0.5 \u{2026} 1.5");
    typed(&mut window, "Y range", "0 \u{2026} 1");
    let strip =
        |window: &ResultsWindow| window.app.state.results.results.session.xy_strips[0].clone();
    assert_eq!(
        strip(&window).x_view,
        Some((0.5, 1.5)),
        "X holds 0.5 to 1.5 V of V(in)"
    );
    assert_eq!(strip(&window).y_view, Some((0.0, 1.0)), "Y holds 0 to 1 V");
    // An interval that cannot be used stays in the field, with the reason
    // under it, until it is mended.
    typed(&mut window, "Y range", "1 \u{2026} 0");
    let nodes = window.settled_frames();
    assert_eq!(value(&nodes, "Y range").as_deref(), Some("1 \u{2026} 0"));
    let reason = "The range has to start below its end.";
    let said = |nodes: &Nodes| {
        nodes
            .iter()
            .any(|(_, node)| node.label() == Some(reason) || node.value() == Some(reason))
    };
    assert!(said(&nodes));
    assert_eq!(strip(&window).y_view, Some((0.0, 1.0)));
    typed(&mut window, "Y range", "0 \u{2026} 1");
    assert!(!said(&window.settled_frames()));
    assert_eq!(
        rspice_results_ui::waves::stack::shared_x_view(
            &window.app.state.results.results.session,
            analysis
        ),
        None,
        "the strip drawn against time keeps its whole record"
    );

    // The fit beside X range lets X go back to the curves, and Y stays held.
    let nodes = window.frames(Vec::new());
    let (_, x_field) = row(&nodes, "X range").expect("the X range field");
    let fit = nodes
        .iter()
        .filter(|(_, node)| node.label() == Some(FIT) && node.role() != Role::Label)
        .find(|(_, node)| {
            node_rect(node).is_some_and(|rect| (rect.center().y - x_field.center().y).abs() < 4.0)
        })
        .map(|(id, _)| *id)
        .expect("a fit button beside X range");
    window.click(fit);
    assert_eq!(strip(&window).x_view, None, "X fits the curves again");
    assert_eq!(strip(&window).y_view, Some((0.0, 1.0)), "Y stays held");

    // A press on the strip drawn against time makes it the one worked in.
    let time_plot = nodes
        .iter()
        .filter(|(_, node)| {
            node.label()
                .is_some_and(|label| label.starts_with("Waveform plot"))
        })
        .filter_map(|(_, node)| node_rect(node))
        .min_by(|a, b| a.top().total_cmp(&b.top()))
        .expect("the strip drawn against time");
    window.press(time_plot.center(), egui::PointerButton::Primary);
    let nodes = window.settled_frames();
    assert_eq!(
        window.app.state.results.results.session.active_xy_strip(),
        None,
        "the strip drawn against time is the one worked in"
    );
    assert_eq!(value(&nodes, "Pane").as_deref(), Some("TRAN"));
    assert_eq!(value(&nodes, "Scale").as_deref(), Some("linear"));
    assert!(value(&nodes, "Limit mask").is_some());
    assert_eq!(value(&nodes, "X scale"), None);
    assert_eq!(value(&nodes, "X range").as_deref(), Some("0 \u{2026} 1 ms"));
}

/// The bar offers maximize only where a strip could stand alone: not on the
/// run's sheet of one strip, nor on a document of one pane, and on the
/// run's sheet once a strip drawn against a signal stands after its strip.
/// A strip standing alone offers to restore the rest.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_bar_offers_maximize_only_where_a_strip_could_stand_alone() {
    use rspice_results::result_presentation::AnalysisPresentationKey;
    use rspice_results::visualization_document::Abscissa;
    const MAXIMIZE: &str = "Maximize strip";
    const LOG_X: &str = "Logarithmic X axis";
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    let x = vec![0.0, 0.5, 1.0];
    run.analyses.push(
        AnalysisResult::new(11, AnalysisType::Transient, "analysis").with_waveforms(vec![
            RetainedTrace::new("V(in)", x.clone(), vec![0.0, 1.0, 0.0], "#55aaff").with_unit("V"),
            RetainedTrace::new("V(out)", x, vec![1.0, 0.0, 1.0], "#ffaa55").with_unit("V"),
        ]),
    );
    let mut window = ResultsWindow::over(run);
    let nodes = window.settled_frames();
    assert!(
        bar_tool(&nodes, LOG_X).is_some(),
        "the bar carries the strip's tools"
    );
    assert!(
        bar_tool(&nodes, MAXIMIZE).is_none(),
        "a sheet of one strip offers no maximize"
    );

    let analysis = {
        let run = window
            .app
            .state
            .model
            .simulation
            .active_run()
            .expect("the run");
        AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0])
    };
    let session = &mut window.app.state.results.results.session;
    session
        .xy_strips
        .push(rspice_results_ui::session::XyStrip::new(
            analysis,
            "V",
            Abscissa::Signal {
                name: "V(in)".to_owned(),
            },
        ));
    let nodes = window.settled_frames();
    let (maximize, _, _) =
        bar_tool(&nodes, MAXIMIZE).expect("two strips offer maximize: one could stand alone");
    let nodes = window.click(maximize);
    let (restore, _, _) =
        bar_tool(&nodes, "Restore strips").expect("a maximized strip offers to restore the rest");
    let nodes = window.click(restore);
    assert!(
        bar_tool(&nodes, MAXIMIZE).is_some(),
        "restored, maximize again"
    );

    window.app.state.results.results.session.xy_strips.clear();
    window
        .create_in(
            "One pane",
            ResultDocumentLayout::SinglePane,
            &["V(in)", "V(out)"],
        )
        .expect("document commits");
    let nodes = window.settled_frames();
    assert!(
        bar_tool(&nodes, LOG_X).is_some(),
        "the document's bar carries its strip's tools"
    );
    assert!(
        bar_tool(&nodes, MAXIMIZE).is_none(),
        "a document of one pane offers no maximize"
    );
}

/// A run of one transient whose V(out) and I(R1) stand in panes of their
/// own on its one time axis, each with values to draw on decades.
#[cfg(not(target_arch = "wasm32"))]
fn volts_and_amps_run() -> SimulationRun {
    let mut run = SimulationRun::new(7);
    run.lifecycle = SimulationRunLifecycle::Completed;
    let x = vec![0.0, 0.5, 1.0];
    run.analyses.push(
        AnalysisResult::new(11, AnalysisType::Transient, "analysis").with_waveforms(vec![
            RetainedTrace::new("V(out)", x.clone(), vec![0.5, 1.0, 0.5], "#55aaff"),
            RetainedTrace::new("I(R1)", x, vec![1.0e-3, 2.0e-3, 1.0e-3], "#ffaa55"),
        ]),
    );
    run
}

/// A node's bounds as a rectangle.
#[cfg(not(target_arch = "wasm32"))]
fn node_rect(node: &egui::accesskit::Node) -> Option<egui::Rect> {
    node.bounds().map(|bounds| {
        egui::Rect::from_min_max(
            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
        )
    })
}

/// Where the node labelled `label` stands, the first of its role.
#[cfg(not(target_arch = "wasm32"))]
fn labelled(
    nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)],
    role: egui::accesskit::Role,
    label: &str,
) -> Option<(egui::accesskit::NodeId, egui::Rect)> {
    nodes
        .iter()
        .filter(|(_, node)| node.role() == role && node.label() == Some(label))
        .find_map(|(id, node)| Some((*id, node_rect(node)?)))
}

/// Two panes on one time axis each name their curves on a legend row of
/// their own over their plot, the full width. The top pane's row starts
/// with the strip's analysis tag, its entries after it; the other's start
/// where the tag does. No row carries a Y scale button: a pane's log Y is
/// on its plot's menu.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn panes_on_one_time_axis_each_have_a_legend_row_the_top_one_starting_with_the_tag() {
    use egui::accesskit::Role;
    let mut window = ResultsWindow::over(volts_and_amps_run());
    window
        .create_in(
            "Supply review",
            ResultDocumentLayout::SinglePane,
            &["V(out)", "I(R1)"],
        )
        .expect("document commits");
    let nodes = window.settled_frames();
    let (_, volts) = labelled(&nodes, Role::Button, "V pane").expect("the volts pane's row");
    let (_, amps) = labelled(&nodes, Role::Button, "A pane").expect("the amps pane's row");
    let tags = analysis_tags(&nodes);
    assert_eq!(tags.len(), 1, "the strip writes its tag once: {tags:?}");
    let (tag, _) = tags[0];
    assert!(
        volts.contains_rect(tag),
        "the tag starts the top pane's legend row: {tag:?} on {volts:?}"
    );
    assert!(
        amps.top() > volts.bottom(),
        "the amps pane stands under the volts pane"
    );
    assert!(
        (volts.left() - amps.left()).abs() <= 0.5 && (volts.right() - amps.right()).abs() <= 0.5,
        "both legend rows span the pane: {volts:?} {amps:?}"
    );
    let chip = |curve: &str| {
        labelled(&nodes, Role::Button, &format!("Toggle {curve} visibility"))
            .map(|(_, chip)| chip)
            .unwrap_or_else(|| panic!("{curve} is named on a legend row"))
    };
    let (volt_chip, amp_chip) = (chip("V(out)"), chip("I(R1)"));
    assert!(
        volts.contains_rect(volt_chip) && amps.contains_rect(amp_chip),
        "each curve stands on its own pane's row"
    );
    assert!(
        volt_chip.left() >= tag.right(),
        "V(out)'s entry comes after the tag: {volt_chip:?} {tag:?}"
    );
    assert!(
        (amp_chip.left() - tag.left()).abs() <= 0.5,
        "I(R1)'s entry starts where the tag does: {amp_chip:?} {tag:?}"
    );
    assert!(
        !nodes.iter().any(|(_, node)| node.label() == Some("log Y")),
        "no row carries a Y scale button"
    );
}

/// A pane's plot menu, opened on its plot or on its Y axis, turns that
/// pane's Y axis logarithmic and back with a checked item, and the axis then
/// says so on its unit; the other pane on the time axis stays linear.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_panes_plot_menu_turns_its_own_y_axis_logarithmic_and_its_unit_says_so() {
    use egui::PointerButton;
    use egui::accesskit::{Role, Toggled};
    let mut window = ResultsWindow::over(volts_and_amps_run());
    window
        .create_in(
            "Supply review",
            ResultDocumentLayout::SinglePane,
            &["V(out)", "I(R1)"],
        )
        .expect("document commits");
    let plots = |window: &mut ResultsWindow| {
        let mut plots: Vec<egui::Rect> = window
            .settled_frames()
            .iter()
            .filter(|(_, node)| {
                node.role() == Role::GraphicsDocument
                    && node
                        .label()
                        .is_some_and(|label| label.starts_with("Waveform plot"))
            })
            .filter_map(|(_, node)| node_rect(node))
            .collect();
        plots.sort_by(|a, b| a.top().total_cmp(&b.top()));
        plots
    };
    // The item the menu opened at `at` offers, and whether it is checked.
    let log_item = |window: &mut ResultsWindow, at: egui::Pos2| {
        window.press(at, PointerButton::Secondary);
        let nodes = window.frames(Vec::new());
        nodes
            .iter()
            .find(|(_, node)| node.role() == Role::CheckBox && node.label() == Some("Log Y axis"))
            .map(|(id, node)| (*id, node.toggled() == Some(Toggled::True)))
            .expect("the plot's menu offers Log Y axis")
    };
    let closed = |window: &mut ResultsWindow| {
        window.frames(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
    };
    let logged = |texts: &[String], unit: &str| {
        texts
            .iter()
            .any(|text| text.ends_with(&format!("{unit} \u{b7} log")))
    };

    let [volts, amps] = plots(&mut window)[..] else {
        panic!("the document draws a plot for each pane");
    };
    let (item, checked) = log_item(&mut window, amps.center());
    assert!(!checked, "the amps pane starts linear");
    window.click(item);
    let texts = window.painted();
    assert!(
        logged(&texts, "A"),
        "the amps axis says it is logarithmic: {texts:?}"
    );
    assert!(
        !logged(&texts, "V"),
        "the volts axis stays linear: {texts:?}"
    );

    let (_, checked) = log_item(&mut window, volts.center());
    assert!(!checked, "the volts pane's own item is not checked");
    closed(&mut window);

    // On the Y axis, left of the plot, the same menu turns it back.
    let [_, amps] = plots(&mut window)[..] else {
        panic!("the document draws a plot for each pane");
    };
    let (item, checked) = log_item(&mut window, egui::pos2(amps.left() + 6.0, amps.center().y));
    assert!(checked, "the amps pane's item reads checked on its Y axis");
    window.click(item);
    let texts = window.painted();
    assert!(
        !logged(&texts, "A"),
        "the amps axis is linear again: {texts:?}"
    );
}

/// The bar's Zoom in magnifies a document pane's strip, as a pinch on its
/// plot does: the document keeps the X window it narrowed to through the
/// frames after it, and the bar's Fit lets the window go again.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_bars_zoom_in_magnifies_a_document_pane_and_its_fit_lets_go() {
    use egui::accesskit::Role;
    use rspice_app_state::results::visualization_document::AxisOrientation;
    let bar_control =
        |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)], starts: &str, ends: &str| {
            nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::Button
                        && node
                            .label()
                            .is_some_and(|label| label.starts_with(starts) && label.ends_with(ends))
                })
                .map(|(id, _)| *id)
        };
    // The X window the document keeps for its panes, when it keeps one.
    let window_kept = |window: &ResultsWindow, document| {
        window
            .app
            .state
            .model
            .workspace
            .content
            .visualization_document(document)
            .expect("the project owns it")
            .axes()
            .iter()
            .any(|axis| axis.orientation == AxisOrientation::Horizontal && axis.range.is_some())
    };
    let mut window = ResultsWindow::new();
    let document = window.create("Transient review").expect("document commits");
    let nodes = window.settled_frames();
    assert!(!window_kept(&window, document), "a new document is fitted");
    let zoom = bar_control(&nodes, "Zoom ", " in 2x").expect("the bar offers Zoom in");
    window.click(zoom);
    let nodes = window.settled_frames();
    assert!(
        window_kept(&window, document),
        "the bar's Zoom in narrows the document pane's X window, and it holds"
    );
    let fit = bar_control(&nodes, "Fit ", "").expect("the bar offers Fit");
    window.click(fit);
    window.settled_frames();
    assert!(
        !window_kept(&window, document),
        "the bar's Fit lets the window go"
    );
}

/// An edit to one of two saved documents is written with the results they
/// view, as a run is: it marks no tab and leaves the project saved.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_edit_to_a_saved_document_marks_no_tab_and_leaves_the_project_saved() {
    let mut window = ResultsWindow::new();
    let first = window.create("Review A").expect("A commits");
    window.create("Review B").expect("B commits");
    window.save();
    let run = window.run_name();
    assert_eq!(
        strip_tabs::marks(&window.frames(Vec::new())),
        [
            (run.clone(), false),
            ("Review A".to_owned(), false),
            ("Review B".to_owned(), false),
        ]
    );

    let content = &mut window.app.state.model.workspace.content;
    let document = content.visualization_document(first).expect("A is saved");
    let (revision, page) = (document.revision(), document.pages()[0].id);
    content
        .transact_visualization_document(
            first,
            revision,
            vec![
                rspice_app_state::results::visualization_document::DocumentEdit::Rename {
                    entity: rspice_app_state::results::visualization_document::EntityRef::Page(
                        page,
                    ),
                    value: "Settling".to_owned(),
                },
            ],
        )
        .expect("A takes the edit");
    assert!(
        window.results_unsaved(),
        "the edit waits for the results' write"
    );
    assert!(!window.project_unsaved());
    assert_eq!(
        strip_tabs::marks(&window.frames(Vec::new())),
        [
            (run, false),
            ("Review A".to_owned(), false),
            ("Review B".to_owned(), false),
        ],
        "an edit to a saved document marked a tab"
    );
}

/// Press the calculator's Plot on `expression`.
#[cfg(not(target_arch = "wasm32"))]
fn plot(state: &mut crate::workbench::app_state::AppState, expression: &str) {
    state.results.calculator_panel.expression = expression.to_owned();
    let mut panel = std::mem::take(&mut state.results.calculator_panel);
    rspice_app_results::workbench::results::calculator::plot_expression(
        &mut panel,
        &mut state.results_parts(),
        rspice_app_results::workbench::results::calculator::PlotInto::Pane,
    );
    state.results.calculator_panel = panel;
}

/// An expression the calculator plots is kept by the view in front: on the
/// run's tab the run's working view keeps it, on a saved document's tab that
/// document. Either way it waits for the results' own write, and no tab is
/// marked.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_plotted_expression_is_kept_by_the_view_in_front() {
    let mut window = ResultsWindow::new();
    let document_id = window.create("Review A").expect("A commits");
    let run = window.run_name();
    let tabs = strip_tabs::tabs(&window.frames(Vec::new()));
    window.click(tabs[0].id);
    assert!(
        window
            .app
            .state
            .results
            .results
            .session
            .persistent_pane_context
            .is_none(),
        "the run's tab shows the run's own view"
    );
    window.save();
    assert!(!window.project_unsaved());

    plot(&mut window.app.state, "V(out)*2");
    assert_eq!(window.app.state.prompt_text(), Some("Plotted V(out)*2"));
    assert!(window.results_unsaved(), "the plotted trace is not kept");
    assert!(!window.project_unsaved());
    assert_eq!(
        strip_tabs::marks(&window.frames(Vec::new())),
        [(run.clone(), false), ("Review A".to_owned(), false)],
        "an expression on the run's own view marked a document's tab"
    );

    window.save();
    let tabs = strip_tabs::tabs(&window.frames(Vec::new()));
    window.click(tabs[1].id);
    window.save();
    window
        .app
        .state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::VisualizationDocument(document_id));
    window.frames(Vec::new());
    plot(&mut window.app.state, "V(out)*3");
    assert_eq!(window.app.state.prompt_text(), Some("Plotted V(out)*3"));
    assert!(
        window
            .app
            .state
            .model
            .workspace
            .content
            .visualization_document(document_id)
            .expect("the saved document")
            .expression_traces()
            .iter()
            .any(|trace| trace.text == "V(out)*3"),
        "the document in front keeps the expression"
    );
    assert_eq!(
        strip_tabs::marks(&window.frames(Vec::new())),
        [(run, false), ("Review A".to_owned(), false)],
        "an expression on a saved document marked its tab"
    );
}

/// A create refused after it reached the catalog is rolled back whole: the
/// document is gone and no tab carries a mark for it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_rolled_back_create_leaves_no_mark() {
    let mut window = ResultsWindow::new();
    window.create("Review A").expect("A commits");
    window.save();

    // The Results route with another workspace showing: the new document
    // reaches the catalog and is then refused when it cannot be shown.
    window.app.state.workbench.workspace = Workspace::Design;
    assert!(window.create("Review B").is_err());
    let content = &window.app.state.model.workspace.content;
    assert_eq!(content.visualization_documents.len(), 1);
    assert!(content.visualization_documents_modified.is_empty());
    assert!(!content.visualization_documents_dirty);

    window.app.state.workbench.activate(Workspace::Results);
    let run = window.run_name();
    assert_eq!(
        strip_tabs::marks(&window.frames(Vec::new())),
        [(run, false), ("Review A".to_owned(), false)]
    );
}

/// An RC low-pass whose resistor runs 1 % per kelvin from 1 kΩ at 27 °C,
/// over five temperatures: its corner sits at 1 kHz at 27 °C and moves with
/// R(T) = 1k·(1 + 0.01·(T − 27)).
const TEMPERATURE_DECK: &str = "* rc low-pass over temperature\nV1 in 0 AC 1\n\
R1 in out 1k TC1=0.01\nC1 out 0 159.155n\n.step temp list -40 0 27 85 125\n\
.ac dec 10 10 100k\n.end\n";

/// The curves a frame's legend lists, by the name each chip toggles.
#[cfg(not(target_arch = "wasm32"))]
fn legend_curves(
    nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)],
) -> std::collections::BTreeSet<String> {
    nodes
        .iter()
        .filter_map(|(_, node)| {
            node.label()?
                .strip_prefix("Toggle ")?
                .strip_suffix(" visibility")
                .map(str::to_owned)
        })
        .collect()
}

/// The traces a frame's plots draw, as each plot's own label counts them.
#[cfg(not(target_arch = "wasm32"))]
fn drawn_traces(nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]) -> usize {
    nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::GraphicsDocument)
        .filter_map(|(_, node)| {
            let (head, _) = node.label()?.split_once(" visible trace")?;
            head.rsplit(' ').next()?.parse::<usize>().ok()
        })
        .sum()
}

/// A Bode document made from a five-temperature AC run draws the five
/// curves the Bode sheet draws, under the same member labels, as ViVA's
/// Plot Across Corners draws every corner: the document reads the run's
/// family through the sheet's own projection. Each member's curve is the
/// netlist's own low-pass at that temperature.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_bode_document_of_a_temperature_run_draws_every_member() {
    use rspice_app_runs::simulation::controller::test_execution::run_manual_batch;
    let mut run = run_manual_batch(TEMPERATURE_DECK);
    // Only the output's magnitude is shown, so the legend lists each of
    // its members as a chip of its own.
    for analysis in &mut run.analyses {
        for trace in &mut analysis.waveforms {
            trace.visible = trace.data.name == "|V(OUT)|";
        }
    }
    let temperatures = [-40.0, 0.0, 27.0, 85.0, 125.0];
    assert_eq!(run.analyses.len(), temperatures.len());
    for (analysis, temperature) in run.analyses.iter().zip(temperatures) {
        let resistance = 1e3 * (1.0 + 0.01 * (temperature - 27.0));
        let magnitude = analysis
            .waveforms
            .iter()
            .map(|waveform| -> &rspice_results::waveform::RetainedWaveform { waveform.as_ref() })
            .find(|waveform| waveform.name == "|V(OUT)|")
            .expect("each member keeps its output's magnitude");
        for sample in 0..magnitude.y.len() {
            let frequency = magnitude.x.sample(sample).expect("a frequency");
            let gain = magnitude.y.sample(sample).expect("a gain");
            let pole = std::f64::consts::TAU * frequency * resistance * 159.155e-9;
            let expected = 1.0 / (1.0 + pole * pole).sqrt();
            assert!(
                (gain - expected).abs() < 1e-6,
                "{temperature} °C at {frequency} Hz: {gain} against {expected}"
            );
        }
    }
    let dataset_id = run.dataset_id;

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.simulation.retained.runs = vec![run].into();
    assert!(app.state.model.simulation.select_run(0));
    app.state.workbench.activate(Workspace::Results);
    app.state.results.results.session.viewer =
        rspice_app_results::workbench::documents::result_document::ResultViewer::Bode;
    let mut window = ResultsWindow {
        ctx,
        app,
        frame: eframe::Frame::_new_kittest(),
        time: 0.0,
        dataset_id,
    };
    let output_curves = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| {
        legend_curves(nodes)
            .into_iter()
            .filter(|name| name.starts_with("|V(OUT)|"))
            .collect::<Vec<_>>()
    };
    let nodes = window.frames(Vec::new());
    assert_eq!(
        drawn_traces(&nodes),
        temperatures.len(),
        "the Bode sheet draws every temperature"
    );
    // The legend lists as many members as its row holds and folds the rest
    // into a count; each chip it lists names one member.
    let sheet = output_curves(&nodes);
    let members: Vec<String> = ["−40", "0", "27", "85", "125"]
        .iter()
        .map(|temperature| format!("|V(OUT)| · temp={temperature} °C"))
        .collect();
    assert!(
        !sheet.is_empty() && sheet.iter().all(|chip| members.contains(chip)),
        "the Bode sheet labels each curve by its member: {sheet:?}"
    );

    window.app.state.results.create_result_document = CreateResultDocumentDialogState {
        open: true,
        name: "Bode over temperature".to_owned(),
        name_touched: true,
        dataset_id: Some(dataset_id),
        analysis: Some(0),
        viewer_id: "viewer-bode".to_owned(),
        layout: ResultDocumentLayout::SinglePane,
        signals: vec!["|V(OUT)|".to_owned()],
        validation_error: None,
    };
    commit(&mut window.app.state.results_parts()).expect("the document commits");
    let nodes = window.frames(Vec::new());
    assert!(
        drawn(
            &nodes,
            egui::accesskit::Role::Button,
            "Add a pane to this result document"
        ),
        "the stage draws the created document"
    );
    assert_eq!(
        drawn_traces(&nodes),
        temperatures.len(),
        "the document draws every temperature"
    );
    // The document's legend has a row of its own, the pane's whole width,
    // so it lists at least the members the sheet's row has room for, each
    // chip naming one member.
    let document = output_curves(&nodes);
    assert!(
        document.len() >= sheet.len() && document.iter().all(|chip| members.contains(chip)),
        "the document lists the members by name, as many as the sheet: {document:?} of {sheet:?}"
    );
}

/// A name another document has is refused in the form's footer, and Create
/// is disabled: Enter makes nothing and the form stays open.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_taken_name_is_refused_in_the_footer_and_create_is_disabled() {
    use egui::accesskit::Role;
    use egui::{Event, Key, Modifiers};

    let mut window = ResultsWindow::new();
    window
        .create("Transient review")
        .expect("the first document commits");
    open(&mut window.app.state.results_parts());
    {
        let form = &mut window.app.state.results.create_result_document;
        form.name = "transient review".to_owned();
        form.name_touched = true;
    }
    let nodes = window.frames(Vec::new());

    let refusal = "A document named \u{201c}transient review\u{201d} already exists.";
    assert!(
        nodes.iter().any(|(_, node)| {
            [node.label(), node.description(), node.value()].contains(&Some(refusal))
        }),
        "the form states why it refuses"
    );
    let create = nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Button && node.label() == Some("Create"))
        .expect("the form draws Create");
    assert!(create.1.is_disabled(), "Create is disabled");

    let documents = |window: &ResultsWindow| {
        window
            .app
            .state
            .model
            .workspace
            .content
            .visualization_documents
            .len()
    };
    let before = documents(&window);
    window.frames(vec![Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    assert_eq!(documents(&window), before, "Enter makes nothing");
    assert!(window.app.state.results.create_result_document.open);
}

/// A transient and an AC analysis of one RC low-pass, every signal plotted.
const LOW_PASS_DECK: &str = "* rc low-pass\nV1 in 0 PULSE(0 1 0 1u 1u 50u 100u) AC 1\n\
R1 in out 1k\nC1 out 0 10n\n.tran 1u 200u\n.ac dec 10 10 1meg\n.end\n";
/// An operating point of a divider.
const DIVIDER_DECK: &str = "* divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n";
/// A DC sweep of the same divider.
const SWEPT_DIVIDER_DECK: &str =
    "* swept divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.dc V1 0 1 0.1\n.end\n";

/// What one pane-full of a document shows once it is drawn: its plots'
/// traces for a sheet of signals, else its table's rows. The inspector's
/// measurement rows are not the document's.
#[cfg(not(target_arch = "wasm32"))]
fn shown_items(nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]) -> usize {
    drawn_traces(nodes)
        + nodes
            .iter()
            .filter(|(_, node)| {
                node.role() == egui::accesskit::Role::Row
                    && !node
                        .label()
                        .is_some_and(|label| label.starts_with("Measurement: "))
            })
            .count()
}

/// That a document in `panes` panes, plotting `plotted`, drew the run's
/// data: an item at least in every pane it plots into. Signals spread by
/// unit leave the panes past the units empty; a sheet that plots no
/// signals of its own fills every pane.
#[cfg(not(target_arch = "wasm32"))]
fn assert_drawn(
    nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)],
    panes: usize,
    plotted: &[(usize, String, bool)],
    combination: &str,
) {
    let mut filled: Vec<usize> = plotted
        .iter()
        .filter(|(_, _, visible)| *visible)
        .map(|(pane, _, _)| *pane)
        .collect();
    filled.dedup();
    let filled = if filled.is_empty() {
        panes
    } else {
        filled.len()
    };
    let shown = shown_items(nodes);
    assert!(
        shown >= filled,
        "{combination}: {shown} items drawn over {filled} of {panes} panes"
    );
}

/// The words `shape` paints, into `texts`.
#[cfg(not(target_arch = "wasm32"))]
fn painted_texts(shape: &egui::Shape, texts: &mut Vec<String>) {
    match shape {
        egui::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
        egui::Shape::Vec(shapes) => {
            for shape in shapes {
                painted_texts(shape, texts);
            }
        }
        _ => {}
    }
}

/// Two panes of one page that each draw the same analysis in two strips
/// keep their strips' widgets apart: egui finds no widget id used twice.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn two_panes_drawing_one_analysis_in_two_strips_each_use_no_widget_id_twice() {
    use rspice_app_state::results::visualization_document::DocumentEdit;
    let mut window = ResultsWindow::new();
    let signals = ["V(in)", "I(R1)", "V(out)", "I(C1)"];
    let mut run = SimulationRun::new(8);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(11, AnalysisType::Transient, "Step response").with_waveforms(
            signals
                .iter()
                .map(|name| {
                    RetainedTrace::new(
                        *name,
                        vec![0.0, 0.5, 1.0],
                        vec![0.0, 1.0, 0.0],
                        String::new(),
                    )
                })
                .collect(),
        ),
    );
    window.dataset_id = run.dataset_id;
    window.app.state.model.simulation.retained.runs = vec![run.clone()].into();
    assert!(window.app.state.model.simulation.select_run(0));
    window.app.state.results.create_result_document = draft(
        "Both units twice",
        &run,
        0,
        "viewer-waveform",
        ResultDocumentLayout::TwoLinkedPanes,
        &signals,
    );
    let document_id = commit(&mut window.app.state.results_parts()).expect("the document commits");
    // The spread gives each pane one unit; each pane takes the other's too.
    let content = &mut window.app.state.model.workspace.content;
    let document = content
        .visualization_document(document_id)
        .expect("the project owns it");
    let mut panes = document.panes().iter().collect::<Vec<_>>();
    panes.sort_by_key(|pane| pane.order);
    let edits = vec![
        DocumentEdit::SetSignalsPlotted {
            pane_id: panes[0].id,
            signals: vec!["I(R1)".to_owned(), "I(C1)".to_owned()],
            plotted: true,
        },
        DocumentEdit::SetSignalsPlotted {
            pane_id: panes[1].id,
            signals: vec!["V(in)".to_owned(), "V(out)".to_owned()],
            plotted: true,
        },
    ];
    let revision = document.revision();
    content
        .transact_visualization_document(document_id, revision, edits)
        .expect("each pane plots both units");

    let clashes = window.id_clashes();
    assert!(clashes.is_empty(), "{clashes:?}");
}

/// A signal ticked in the data browser while a document is shown is plotted
/// in the document's active pane, though the pane did not list it, and
/// unticked comes off it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_signal_ticked_in_the_browser_is_plotted_in_the_documents_active_pane() {
    use rspice_app_results::workbench::docks::navigator::results_actions::set_result_quantities_ticked;
    use rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey;
    use rspice_results::result_presentation::SourceWaveformPresentationKey;
    use rspice_results_ui::selection::ResultBrowserSelectionKey;
    let mut window = ResultsWindow::new();
    let run = window.app.state.model.simulation.retained.runs[0].clone();
    window.app.state.results.create_result_document = draft(
        "Inputs",
        &run,
        0,
        "viewer-waveform",
        ResultDocumentLayout::SinglePane,
        &["V(in)"],
    );
    let document_id = commit(&mut window.app.state.results_parts()).expect("the document commits");
    window.frames(Vec::new());
    let output = ResultBrowserSelectionKey::Waveform(SourceWaveformPresentationKey::new(
        AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]),
        "V(out)",
    ));
    let plotted = |window: &ResultsWindow| {
        plotted_traces(&window.app.state, document_id)
            .into_iter()
            .filter(|(_, _, visible)| *visible)
            .map(|(_, label, _)| label)
            .collect::<Vec<_>>()
    };

    set_result_quantities_ticked(&mut window.app.state.results_parts(), [&output], true);
    window.frames(Vec::new());
    assert_eq!(
        plotted(&window),
        ["V(in)", "V(out)"],
        "ticked, it is plotted"
    );
    set_result_quantities_ticked(&mut window.app.state.results_parts(), [&output], false);
    window.frames(Vec::new());
    assert_eq!(plotted(&window), ["V(in)"], "unticked, it comes off");
}

/// The traces each pane of `document_id` plots, by pane and label.
#[cfg(not(target_arch = "wasm32"))]
fn plotted_traces(
    state: &crate::workbench::app_state::AppState,
    document_id: rspice_app_state::product::ResultDocumentId,
) -> Vec<(usize, String, bool)> {
    let document = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .expect("the project owns the document");
    document
        .traces()
        .iter()
        .map(|trace| {
            let pane = document
                .panes()
                .iter()
                .position(|pane| pane.id == trace.pane_id)
                .expect("a trace sits in a pane of its document");
            (pane, trace.label.clone(), trace.visible)
        })
        .collect()
}

/// Every sheet the form offers for every analysis of a solved run, in every
/// layout, makes a document Results draws with the run's data in each pane,
/// and the project brings each one back, drawn, after a save and a reopen.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_offered_combination_makes_a_drawn_document_that_a_reopen_brings_back() {
    use rspice_app_runs::simulation::controller::test_execution::{
        plot_every_signal, run_manual_batch,
    };
    for deck in [LOW_PASS_DECK, DIVIDER_DECK, SWEPT_DIVIDER_DECK] {
        let mut run = plot_every_signal(run_manual_batch(deck));
        // A project saves a run only once its provenance is classified; a
        // run the deck classified already keeps its own.
        let _ = run.restore_provenance(
            rspice_app_state::state::SimulationRunProvenance::LegacyUnattributed,
        );
        let dataset_id = run.dataset_id;
        let mut window = ResultsWindow::new();
        window.dataset_id = dataset_id;
        window.app.state.model.simulation.retained.runs = vec![run.clone()].into();
        assert!(window.app.state.model.simulation.select_run(0));
        window.frames(Vec::new());

        let mut made = Vec::new();
        for (index, analysis) in run.analyses.iter().enumerate() {
            assert!(
                window
                    .app
                    .state
                    .model
                    .simulation
                    .select_run_analysis(0, index)
            );
            open(&mut window.app.state.results_parts());
            let opened = window.app.state.results.create_result_document.clone();
            let sheets = choices(window.app.state.results_reads(), &opened).viewers;
            assert!(
                !sheets.is_empty(),
                "{deck}: a sheet draws {}",
                analysis.label
            );
            for (sheet, _) in sheets {
                for layout in ResultDocumentLayout::ALL {
                    let mut form = opened.clone();
                    form.viewer_id = sheet.to_owned();
                    reconcile(window.app.state.results_reads(), &opened, &mut form);
                    form.layout = layout;
                    form.name = format!("{} {sheet} {}", analysis.label, layout.label());
                    form.name_touched = true;
                    let combination = form.name.clone();
                    window.app.state.results.create_result_document = form;
                    let document_id = commit(&mut window.app.state.results_parts())
                        .unwrap_or_else(|error| panic!("{combination}: {error}"));
                    let nodes = window.settled_frames();
                    let plotted = plotted_traces(&window.app.state, document_id);
                    assert_drawn(&nodes, layout.pane_count(), &plotted, &combination);
                    made.push((document_id, combination, layout.pane_count(), plotted));
                }
            }
        }

        let root = std::env::temp_dir().join(format!(
            "rspice-new-result-document-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("a scratch folder");
        let path = root.join("documents.rspiceproj");
        assert!(
            window.app.state.save_project_to_path(&path),
            "the project saves"
        );
        // The app that made them closes first, so the reopen reads the
        // project as its own and not read-only beside an open copy.
        drop(window);
        let mut reopened = ResultsWindow::new();
        reopened.app.state.model.simulation.retained.runs = Vec::new().into();
        assert!(
            reopened.app.state.load_project_from_path(&path),
            "the project reopens"
        );
        reopened.app.state.workbench.activate(Workspace::Results);
        for (document_id, combination, panes, plotted) in made {
            let document = reopened
                .app
                .state
                .model
                .workspace
                .content
                .visualization_document(document_id)
                .unwrap_or_else(|| panic!("{combination}: the reopened project keeps it"));
            assert_eq!(document.title(), combination);
            assert_eq!(document.panes().len(), panes, "{combination}");
            // Shown as choosing its row in the data browser shows it.
            assert!(
                rspice_app_workbench::workbench::chrome::document_bar::activate_document_by_id(
                    &mut reopened.app.state,
                    &WorkspaceDocumentId::VisualizationDocument(document_id),
                ),
                "{combination}: the reopened document shows"
            );
            assert_eq!(
                plotted_traces(&reopened.app.state, document_id),
                plotted,
                "{combination}: the reopened document plots what it plotted"
            );
            let nodes = reopened.settled_frames();
            assert_drawn(&nodes, panes, &plotted, &combination);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
