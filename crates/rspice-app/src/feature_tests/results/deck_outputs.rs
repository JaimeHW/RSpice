//! What a manual deck's run plots: the outputs the deck names with `.probe`, `.save`, `.print`
//! or `.plot`, ticked in the data browser and drawn, and nothing else. A deck that names none
//! plots nothing: every signal waits unticked in the data browser, and the plot says how to
//! plot one. Either way the run's results show once it ends.

#![cfg(not(target_arch = "wasm32"))]

use rspice_ui_kit::raster::HeadlessContext as _;
use std::path::Path;
use std::time::{Duration, Instant};

use egui::accesskit::{Role, Toggled, TreeUpdate};
use egui::{Context, Pos2, Rect, vec2};

use super::sheet_print::{print_of, printed};
use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::documents::netlist_document::edit_deck_file;
use rspice_app_hardcopy::workbench::hardcopy::commands::HardcopyCommand;
use rspice_app_results::workbench::chrome::document_bar::results::show_run;
use rspice_app_results::workbench::docks::navigator::results_actions::select_result_analysis;
use rspice_app_results::workbench::documents::result_document::frame_work::{
    DatasetWalk, WorkCounts,
};
use rspice_app_results::workbench::documents::result_document::notes::edit_note;
use rspice_app_results::workbench::documents::result_document::{
    AnalysisPresentationKey, ExprTrace, MarkerKind, MarkerPlacement, ResultViewer,
    commit_marker_edit, place_marker, set_trace_color, waves::source_waveform_anchor, working_view,
};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::product::{DatasetId, RunId};
use rspice_app_state::results::visualization_document::TraceColor;
use rspice_app_state::state::{AnalysisResult, AnalysisType, SimulationRun};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::requests::ExportFigure;
use rspice_hardcopy::sources::{HardcopySemanticDocument, ResolvedHardcopyDocument};
use rspice_results::result_presentation::SourceWaveformPresentationKey;
use rspice_results::visualization_document::Abscissa;
use rspice_results_ui::session::{NoteAnchor, XyStrip};
use rspice_results_ui::waves::notes::NoteEdit;
use rspice_results_ui::waves::stack::{set_shared_x_view, shared_x_view};

const DECK: &str = "* outputs\nV1 a 0 SIN(0 1 1k)\nR1 a b 1k\nR2 b 0 1k\n.tran 10u 2m\n";

struct Window {
    ctx: Context,
    app: RSpiceApp,
    frame: eframe::Frame,
    time: f64,
}

impl Window {
    /// The app with `deck` open.
    fn over(deck: &Path) -> Self {
        let mut app = RSpiceApp::test_instance();
        assert!(
            app.state.open_deck_at(deck, true),
            "the deck opens: {:?}",
            app.state.prompt_text()
        );
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            app,
            frame: eframe::Frame::_new_kittest(),
            time: 0.0,
        }
    }

    /// Run the open deck from its own page, to its end.
    fn run(&mut self) {
        self.app.state.workbench.activate(Workspace::Netlist);
        self.frame();
        self.app.execute_command_key(SimulateCommand::Run.key());
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            self.frame();
            let execution = &self.app.state.model.simulation.execution;
            if !execution.has_active_execution() && !execution.trigger_simulation {
                return;
            }
            assert!(Instant::now() < deadline, "the deck's run ends");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Turn to Results, and what it shows.
    fn results(&mut self) -> TreeUpdate {
        self.app.state.workbench.activate(Workspace::Results);
        let mut tree = None;
        for _ in 0..3 {
            tree = self.frame().platform_output.accesskit_update.or(tree);
        }
        tree.expect("the frame publishes its tree")
    }

    /// Write the open deck again as `text`.
    fn edit(&mut self, text: &str) {
        self.app.state.workbench.activate(Workspace::Netlist);
        let state = &mut self.app.state;
        assert!(edit_deck_file(
            &mut state.model,
            &mut state.code.netlist,
            text.to_owned()
        ));
    }

    /// Pick the shown run's analysis of `kind` in the data browser.
    fn pick(&mut self, kind: AnalysisType) {
        let simulation = &self.app.state.model.simulation;
        let (run, _) = self.shown(kind);
        let at = |held: &SimulationRun| held.run_id == run.run_id;
        let index = simulation.retained.runs.iter().position(at);
        let analysis = run
            .analyses
            .iter()
            .position(|analysis| analysis.analysis_type == kind);
        let (index, analysis) = index.zip(analysis).expect("the run solved it");
        assert!(select_result_analysis(
            &mut self.app.state.results_parts(),
            index,
            analysis
        ));
    }

    /// The shown run, and its analysis of `kind`.
    fn shown(&self, kind: AnalysisType) -> (&SimulationRun, &AnalysisResult) {
        let run = self
            .app
            .state
            .model
            .simulation
            .active_run()
            .expect("a run is shown");
        let analysis = run
            .analyses
            .iter()
            .find(|analysis| analysis.analysis_type == kind)
            .expect("the run solved it");
        (run, analysis)
    }

    /// The sheet's page, once every curve on it is calculated: that is done away from the frame
    /// that asks for it, and until then the print is refused.
    fn printed_once_calculated(&mut self) -> ResolvedHardcopyDocument {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match print_of(&self.app.state) {
                Ok(page) => return page,
                Err(why) => assert!(why.contains("still being calculated"), "{why}"),
            }
            assert!(Instant::now() < deadline, "the curves are calculated");
            std::thread::sleep(Duration::from_millis(5));
            self.frame();
        }
    }

    /// Tick every signal of the shown run's analysis of `kind`.
    fn plot_all(&mut self, kind: AnalysisType) {
        let (run, analysis) = self.shown(kind);
        let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
        let signals: Vec<_> = analysis
            .waveforms
            .iter()
            .map(|trace| SourceWaveformPresentationKey::new(key, &trace.name))
            .collect();
        let session = &mut self.app.state.results.results.session;
        for signal in signals {
            session.waveform_visibility.insert(signal, true);
        }
        self.results();
    }

    fn frame(&mut self) -> egui::FullOutput {
        self.time += 0.1;
        let (app, frame) = (&mut self.app, &mut self.frame);
        self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0))),
                time: Some(self.time),
                focused: true,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, frame),
        )
    }
}

/// What Results shows once the deck with `card` has run to its end: each signal's tick in
/// the data browser, by the signal's name, and whether the plot says nothing is plotted.
fn results_after_running(card: &str) -> (Vec<(String, bool)>, bool) {
    let root = unique_temp_dir("deck-outputs");
    let deck = root.join("outputs.cir");
    std::fs::write(&deck, format!("{DECK}{card}.end\n")).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    let tree = window.results();
    let _ = std::fs::remove_dir_all(&root);
    read(&tree)
}

fn read(tree: &TreeUpdate) -> (Vec<(String, bool)>, bool) {
    let mut ticks = Vec::new();
    let mut nothing_plotted = false;
    for (_, node) in &tree.nodes {
        let label = node.label().unwrap_or_default();
        if node.role() == Role::CheckBox
            && let Some(name) = label.strip_prefix("Plot ")
        {
            ticks.push((name.to_owned(), node.toggled() == Some(Toggled::True)));
        }
        nothing_plotted |= label.starts_with("Nothing plotted")
            || node
                .value()
                .unwrap_or_default()
                .starts_with("Nothing plotted");
    }
    ticks.sort();
    (ticks, nothing_plotted)
}

/// A deck that names an output with `.probe` or `.save` plots that output and nothing else:
/// its tick is the only one in the data browser, and it is drawn. Its measurement keeps every
/// signal the run wrote, each offered unticked beside it.
#[test]
fn a_deck_plots_and_ticks_the_outputs_it_names_and_no_other() {
    for card in [".probe V(b)\n", ".save v(b)\n"] {
        let card = format!("{card}.meas tran peak max V(a)\n");
        let (ticks, nothing_plotted) = results_after_running(&card);
        let ticked = ticks
            .iter()
            .filter(|(_, ticked)| *ticked)
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ticked, ["B"], "{card:?}: the data browser ticks {ticks:?}");
        assert!(
            ticks.iter().any(|(name, _)| name == "A"),
            "{card:?}: the other signals are offered: {ticks:?}"
        );
        assert!(!nothing_plotted, "{card:?}: the named output is drawn");
    }
}

/// A deck that names no output plots nothing: every signal it wrote is in the data browser,
/// none ticked, and the plot says how to plot one.
#[test]
fn a_deck_that_names_no_output_plots_nothing_and_offers_every_signal() {
    let (ticks, nothing_plotted) = results_after_running("");
    let offered = ticks
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert!(
        ["A", "B", "I(V1)"]
            .iter()
            .all(|name| offered.contains(name)),
        "every signal is in the data browser: {ticks:?}"
    );
    assert!(
        ticks.iter().all(|(_, ticked)| !ticked),
        "nothing is ticked: {ticks:?}"
    );
    assert!(nothing_plotted, "the plot says nothing is plotted");
}

/// A run's results show once it ends, in Results open while it runs: the output the deck names
/// is drawn, nothing says the results failed validation, and neither the frame that keeps them
/// nor the frames after it validate or digest them again, which the run did as it converted
/// them.
#[test]
fn a_run_shows_its_results_once_it_ends_without_the_frame_validating_or_digesting_them() {
    let root = unique_temp_dir("deck-run-end");
    let deck = root.join("outputs.cir");
    std::fs::write(&deck, format!("{DECK}.probe V(b)\n.end\n")).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.app.state.workbench.activate(Workspace::Netlist);
    window.frame();
    window.app.execute_command_key(SimulateCommand::Run.key());
    window.app.state.workbench.activate(Workspace::Results);
    let deadline = Instant::now() + Duration::from_secs(120);
    // The frame the run ends on keeps its results; what that frame validates is counted.
    let ending = loop {
        let counted = WorkCounts::reset();
        window.frame();
        let execution = &window.app.state.model.simulation.execution;
        if !execution.has_active_execution() && !execution.trigger_simulation {
            break counted.since();
        }
        assert!(Instant::now() < deadline, "the deck's run ends");
        std::thread::sleep(Duration::from_millis(5));
    };
    let after = WorkCounts::reset();
    let mut tree = None;
    for _ in 0..3 {
        tree = window.frame().platform_output.accesskit_update.or(tree);
    }
    let after = after.since();
    let _ = std::fs::remove_dir_all(&root);
    let tree = tree.expect("the frame publishes its tree");
    let (ticks, nothing_plotted) = read(&tree);
    assert!(
        ticks.contains(&("B".to_owned(), true)),
        "the named output is ticked: {ticks:?}"
    );
    assert!(!nothing_plotted, "the named output is drawn");
    let failed = tree.nodes.iter().any(|(_, node)| {
        [node.label(), node.value()]
            .into_iter()
            .flatten()
            .any(|text| text.contains("failed validation"))
    });
    assert!(!failed, "nothing says the results failed validation");
    assert_eq!(
        (
            ending.get(DatasetWalk::EvidenceValidation),
            after.get(DatasetWalk::EvidenceValidation)
        ),
        (0, 0),
        "the run's frames validate its kept results again: {:?} then {:?}",
        ending.nonzero(),
        after.nonzero()
    );
    assert_eq!(
        (
            ending.get(DatasetWalk::DatasetDigest),
            after.get(DatasetWalk::DatasetDigest)
        ),
        (0, 0),
        "the run's frames digest its kept results again: {:?} then {:?}",
        ending.nonzero(),
        after.nonzero()
    );
}

/// The divider of [`DECK`] with `lower` below its output, a sweep of its
/// frequency response beside the transient.
fn divider(lower: &str, more: &str) -> String {
    format!(
        "* outputs\nV1 a 0 SIN(0 1 1k) AC 1\nR1 a b 1k\nR2 b 0 {lower}\n{more}\
         .ac dec 5 1 1k\n.tran 10u 2m\n.end\n"
    )
}

/// The largest value the shown run's transient has at `B`.
fn peak(window: &Window) -> f64 {
    let (_, tran) = window.shown(AnalysisType::Transient);
    let trace = tran
        .waveforms
        .iter()
        .find(|trace| trace.name == "B")
        .expect("the run holds B");
    trace.y.samples(..).fold(f64::MIN, f64::max)
}

/// 1 V across 1 kΩ and 1 kΩ peaks at 0.5 V, across 1 kΩ and 3 kΩ at 0.75 V.
/// The reader plots the output of the first, colours it, doubles it in an
/// expression, marks its peak and zooms to its first half millisecond, then
/// turns to the frequency response; the
/// deck edited, an operating point added before the rest, and run again, one
/// view shows the new run, on that response, with all of it made of the
/// transient.
/// An older run picked shows through that view, and another deck's run has a
/// view of its own that plots nothing yet.
#[test]
fn an_edited_deck_run_again_is_drawn_with_everything_made_of_its_last_run() {
    const ORANGE: TraceColor = TraceColor::from_rgb(0xff, 0x88, 0x00);
    const ZOOM: (f64, f64) = (0.0, 0.5e-3);
    let root = unique_temp_dir("deck-again");
    let deck = root.join("divider.cir");
    std::fs::write(&deck, divider("1k", "")).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.results();
    let (run, tran) = window.shown(AnalysisType::Transient);
    let first_run = run.dataset_id;
    let first = AnalysisPresentationKey::new(first_run, tran);
    let time = tran.waveforms[0].x.clone();
    assert!((peak(&window) - 0.5).abs() < 1e-3, "{}", peak(&window));

    window.pick(AnalysisType::Transient);
    let state = &mut window.app.state;
    state
        .results
        .results
        .session
        .waveform_visibility
        .insert(SourceWaveformPresentationKey::new(first, "B"), true);
    state
        .results
        .results
        .add_expression_trace(&state.model.simulation, first, "V(b)*2".to_owned())
        .expect("the expression plots");
    window.results();
    let state = &mut window.app.state;
    let (analysis, anchor) =
        source_waveform_anchor(&mut state.results_parts(), "B").expect("B is drawn");
    let marker = place_marker(
        &mut state.results_parts(),
        MarkerPlacement {
            analysis,
            anchor,
            trace_name: "B".to_owned(),
            x: 0.25e-3,
            samples: &time,
        },
    )
    .expect("the view keeps the marker");
    commit_marker_edit(
        &mut state.results_parts(),
        marker,
        "B",
        MarkerKind::Peak(Default::default()),
    )
    .expect("the marker marks the peak");
    set_trace_color(&mut state.results_parts(), first, "B", Some(ORANGE))
        .expect("the view keeps the colour");
    set_shared_x_view(&mut state.results.results.session, first, Some(ZOOM));
    window.results();
    let view = working_view::view_of_run(window.app.state.results_reads(), first_run)
        .expect("the deck's view");

    window.pick(AnalysisType::Ac);
    window.plot_all(AnalysisType::Ac);
    window.edit(&divider("3k", ".op\n"));
    window.run();
    window.results();
    let shown = window.app.state.model.simulation.active_analysis();
    assert_eq!(
        shown.map(|analysis| analysis.analysis_type),
        Some(AnalysisType::Ac),
        "the new run opens on the analysis the reader turned to"
    );
    window.pick(AnalysisType::Transient);
    let tree = window.results();
    assert!((peak(&window) - 0.75).abs() < 1e-3, "{}", peak(&window));
    let (run, tran) = window.shown(AnalysisType::Transient);
    let (second_run, second) = (
        run.dataset_id,
        AnalysisPresentationKey::new(run.dataset_id, tran),
    );
    assert_ne!(second_run, first_run);
    let state = &window.app.state;
    assert_eq!(
        working_view::view_of_run(state.results_reads(), second_run),
        Some(view),
        "one view shows every run of the deck"
    );
    let session = &state.results.results.session;
    let output = SourceWaveformPresentationKey::new(second, "B");
    assert_eq!(session.waveform_visibility.get(&output), Some(&true));
    assert_eq!(session.waveform_colors.get(&output), Some(&ORANGE));
    assert_eq!(
        session
            .analysis_exprs
            .get(&second)
            .map(|expressions| expressions.iter().map(|e| e.text.as_str()).collect()),
        Some(vec!["V(b)*2"])
    );
    assert_eq!(shared_x_view(session, second), Some(ZOOM));
    let markers: Vec<_> = session
        .document_markers
        .iter()
        .filter(|marker| marker.analysis == second)
        .map(|marker| &marker.kind)
        .collect();
    assert_eq!(markers, [&MarkerKind::Peak(Default::default())]);
    let document = state
        .model
        .workspace
        .content
        .visualization_document(view)
        .expect("the view");
    assert!(
        document
            .panes()
            .iter()
            .filter_map(|pane| pane.binding)
            .all(|binding| binding.dataset.dataset_id == second_run),
        "no pane is left on the last run: {:?}",
        document.panes()
    );
    let (ticks, nothing_plotted) = read(&tree);
    assert!(ticks.contains(&("B".to_owned(), true)), "{ticks:?}");
    assert!(!nothing_plotted);

    // Picked again, the older run shows through the view, with the same made
    // of it.
    show_run(&mut window.app.state.results_parts(), first_run).expect("the first run is kept");
    window.results();
    assert!((peak(&window) - 0.5).abs() < 1e-3, "{}", peak(&window));
    let session = &window.app.state.results.results.session;
    assert_eq!(
        session
            .waveform_colors
            .get(&SourceWaveformPresentationKey::new(first, "B")),
        Some(&ORANGE)
    );
    assert_eq!(shared_x_view(session, first), Some(ZOOM));

    let other = root.join("other.cir");
    std::fs::write(&other, divider("9k", "")).expect("the deck is written");
    assert!(window.app.state.open_deck_at(&other, true));
    window.run();
    let (ticks, nothing_plotted) = read(&window.results());
    let _ = std::fs::remove_dir_all(&root);
    assert!((peak(&window) - 0.9).abs() < 1e-3, "{}", peak(&window));
    let other_run = window.shown(AnalysisType::Transient).0.dataset_id;
    let other_view = working_view::view_of_run(window.app.state.results_reads(), other_run);
    assert!(other_view.is_some_and(|other| other != view));
    assert!(ticks.iter().all(|(_, ticked)| !ticked), "{ticks:?}");
    assert!(nothing_plotted);
}

/// A run that has ended before the plot under the deck draws any of it, as a
/// short one has, is shown there on the analysis the reader last turned to in
/// Results, as a run drawn while it was solved is, and not on its first.
#[test]
fn a_run_that_ended_undrawn_opens_on_the_analysis_turned_to() {
    let root = unique_temp_dir("deck-undrawn");
    let deck = root.join("divider.cir");
    std::fs::write(&deck, divider("1k", "")).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    let _ = std::fs::remove_dir_all(&root);
    window.plot_all(AnalysisType::Ac);
    window.plot_all(AnalysisType::Transient);
    let simulation = &window.app.state.model.simulation;
    let first = simulation.active_run().expect("a run is shown").clone();
    let turned_to = first.analyses.last().expect("two analyses").analysis_type;
    assert_ne!(first.analyses[0].analysis_type, turned_to);
    window.pick(turned_to);
    window.results();

    let mut second = first.clone();
    second.id += 1;
    second.run_id = RunId::new();
    second.dataset_id = DatasetId::new();
    let model = &mut window.app.state.model;
    model.simulation.retained.runs = vec![second.clone(), first].into();
    assert!(model.show_ended_run(second.id));
    window.app.state.workbench.activate(Workspace::Netlist);
    window.app.state.workbench.show_plot_page();
    window.frame();
    window.frame();
    let simulation = &window.app.state.model.simulation;
    assert_eq!(
        simulation.active_run().map(|run| run.run_id),
        Some(second.run_id)
    );
    assert_eq!(
        simulation
            .active_analysis()
            .map(|analysis| analysis.analysis_type),
        Some(turned_to)
    );
}

/// A 1 V clock drives 4 pF through 50 \u{3a9}, which settles within each 2 ns
/// half of it: the output swings 1 V, and the capacitor's current is some
/// milliamperes. The deck saves both under names that do not say what they
/// are, the current first. With the output plotted, the spectrum and the eye
/// are of the output; with the current alone plotted, of the current.
#[test]
fn a_decks_spectrum_and_eye_are_of_the_voltage_it_plots() {
    let root = unique_temp_dir("deck-eye");
    let deck = root.join("eye.cir");
    std::fs::write(
        &deck,
        "* eye\nV1 IN 0 PULSE(0 1 0 0.1n 0.1n 1.9n 4n)\nR1 IN OUT 50\nC1 OUT 0 4p\n\
         .tran 0.05n 80n\n.end\n",
    )
    .expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.results();
    let (run, tran) = window.shown(AnalysisType::Transient);
    let key = AnalysisPresentationKey::new(run.dataset_id, tran);
    // Plot `name` alone, then wait until the spectrum is of it in `unit` and
    // the eye swings by `swing`.
    let mut sheets_of = |name: &str, unit: &str, swing: std::ops::Range<f64>| {
        for signal in ["OUT", "I(C1)"] {
            window
                .app
                .state
                .results
                .results
                .session
                .waveform_visibility
                .insert(
                    SourceWaveformPresentationKey::new(key, signal),
                    signal == name,
                );
        }
        for viewer in [ResultViewer::Fft, ResultViewer::Eye] {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                window.app.state.results.results.session.viewer = viewer;
                window.results();
                let analysis = &window.app.state.results.analysis;
                let spectrum = analysis.fft_state.source_cache.as_ref();
                let of = spectrum.map(|source| (source.name.as_str(), source.unit.as_str()));
                let eye = &analysis.eye_diagram_state.data;
                let swings = eye.v_high - eye.v_low;
                let made = match viewer {
                    ResultViewer::Fft => of == Some((name, unit)),
                    _ => !eye.traces.is_empty() && swing.contains(&swings),
                };
                if made {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{viewer:?} with {name} plotted: the spectrum is of {of:?}, the eye swings {swings}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    sheets_of("OUT", "V", 0.95..1.05);
    sheets_of("I(C1)", "A", 0.001..0.05);
}

/// A deck that names no output plots nothing, so there is nothing to print,
/// copy or export, and a figure asked for says so. Its reader ticks one
/// signal: all three are offered, and the page holds that curve and no other.
#[test]
fn a_deck_prints_copies_and_exports_what_its_reader_plots() {
    let root = unique_temp_dir("deck-page");
    let deck = root.join("outputs.cir");
    std::fs::write(&deck, DECK).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.results();
    let offered = |window: &Window| {
        [
            HardcopyCommand::PrintHardcopy,
            HardcopyCommand::ExportActiveView,
            HardcopyCommand::CopyAsImage,
        ]
        .map(|command| {
            let availability = window.app.command_availability(command.key());
            availability.is_available()
        })
    };
    assert_eq!(offered(&window), [false; 3]);
    window.app.state.workbench.outbox.push(ExportFigure);
    window.frame();
    assert_eq!(
        window.app.state.prompt_text(),
        Some("Export is unavailable: no signal is plotted.")
    );

    let (run, tran) = window.shown(AnalysisType::Transient);
    let output =
        SourceWaveformPresentationKey::new(AnalysisPresentationKey::new(run.dataset_id, tran), "B");
    let session = &mut window.app.state.results.results.session;
    session.waveform_visibility.insert(output, true);
    window.results();
    assert_eq!(offered(&window), [true; 3]);
    let page = printed(&window.app.state);
    let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
        panic!("the strip prints as a plot")
    };
    let drawn: Vec<_> = plot
        .traces
        .iter()
        .map(|trace| trace.label.as_str())
        .collect();
    assert_eq!(drawn, ["B"]);
}

/// 5 V drives a diode through 500 \u{3a9} and a divider of two 1 k\u{3a9} beside it.
/// The card counts the resistors with the diode, 54.6 mW, names the 500 \u{3a9} as
/// the largest, and says the source delivers as much.
#[test]
fn an_operating_points_power_counts_its_resistors() {
    let root = unique_temp_dir("deck-power");
    let deck = root.join("power.cir");
    std::fs::write(
        &deck,
        "* power\nV1 IN 0 5\nR1 IN A 500\nD1 A 0 DX\nR2 IN B 1k\nR3 B 0 1k\n\
         .model DX D(IS=1e-14 RS=10)\n.op\n.end\n",
    )
    .expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.app.state.results.results.session.viewer = ResultViewer::Op;
    let tree = window.results();
    let _ = std::fs::remove_dir_all(&root);
    let said: Vec<&str> = tree
        .nodes
        .iter()
        .flat_map(|(_, node)| [node.label(), node.value()])
        .flatten()
        .collect();
    let times = |text: &str| said.iter().filter(|said| said.contains(text)).count();
    // The largest is one row; what is dissipated and what is delivered are two that read alike.
    let largest = times("R1 \u{b7} 35.38 mW");
    assert!(largest > 0, "{said:?}");
    assert_eq!(times("54.56 mW"), 2 * largest, "{said:?}");
    assert_eq!(times("not counted"), 0, "{said:?}");
}

/// A sweep of the temperature and one of a parameter are named by what they
/// swept, on the printed page and in the data browser as on the sheet, and a
/// parameter whose name starts with V is no voltage.
#[test]
fn a_deck_that_sweeps_no_source_says_what_it_swept() {
    for (deck, caption, listed) in [
        (
            "* drift\nV1 a 0 1\nR1 a b 1k tc1=1m\nR2 b 0 1k\n.dc TEMP -40 125 5\n.probe v(b)\n.end\n",
            "TEMP \u{b7} \u{b0}C",
            "TEMP \u{b7} \u{2212}40 \u{b0}C \u{2026} 125 \u{b0}C",
        ),
        (
            "* gain\n.param vscale=1\nV1 a 0 {vscale}\nR1 a b 1k\nR2 b 0 1k\n.dc vscale 0 2 0.5\n\
             .probe v(b)\n.end\n",
            "VSCALE",
            "VSCALE \u{b7} 0 \u{2026} 2",
        ),
    ] {
        let root = unique_temp_dir("swept-axis");
        let path = root.join("swept.cir");
        std::fs::write(&path, deck).expect("the deck is written");
        let mut window = Window::over(&path);
        window.run();
        window.results();
        window.pick(AnalysisType::DcSweep);
        let page = printed(&window.app.state);
        let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
            panic!("the sweep prints as a plot")
        };
        let captions: Vec<_> = plot
            .captions
            .iter()
            .map(|caption| caption.text.as_str())
            .collect();
        assert!(captions.contains(&caption), "{captions:?}");
        let tree = window.results();
        let read: Vec<_> = tree
            .nodes
            .iter()
            .flat_map(|(_, node)| [node.label(), node.value(), node.description()])
            .flatten()
            .filter(|text| text.contains('\u{2026}'))
            .collect();
        assert!(read.iter().any(|text| text.contains(listed)), "{read:?}");
    }
}

/// The page of a sheet is the sheet: the output, the same of an earlier run laid over it under
/// that run's name, the calculated curve and the note the reader pinned to the plot. Across
/// 1 k\u{3a9} and 3 k\u{3a9} the output swings 1.5 V, the earlier one across 1 k\u{3a9} and
/// 1 k\u{3a9} 1 V, and what the upper resistor takes 0.5 V.
#[test]
fn a_printed_sheet_holds_its_other_run_its_calculated_curve_and_its_note() {
    let root = unique_temp_dir("deck-strip");
    let deck = root.join("strip.cir");
    // The measurement has the run keep V(a), which the calculated curve reads.
    let outputs = ".probe v(b)\n.meas tran top max V(a)\n";
    std::fs::write(&deck, divider("1k", outputs)).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.results();
    let earlier = window.shown(AnalysisType::Transient).0;
    let (earlier, its_name) = (earlier.dataset_id, format!("B \u{b7} {}", earlier.label));
    window.edit(&divider("3k", outputs));
    window.run();
    window.results();
    let _ = std::fs::remove_dir_all(&root);

    // The run opens on its AC analysis, which plots V(b) too.
    window.pick(AnalysisType::Transient);
    let (run, tran) = window.shown(AnalysisType::Transient);
    let strip = AnalysisPresentationKey::new(run.dataset_id, tran);
    let state = &mut window.app.state;
    assert!(state.model.simulation.toggle_dataset_overlay(earlier));
    let expressions = &mut state.results.results.session.analysis_exprs;
    expressions.entry(strip).or_default().push(ExprTrace {
        text: "V(a)-V(b)".to_owned(),
        complex_policy: Default::default(),
        visible: true,
    });
    edit_note(
        &mut state.results_parts(),
        NoteEdit::Add {
            analysis: strip,
            anchor: NoteAnchor::Frame {
                unit: None,
                x: 0.5,
                y: 0.25,
            },
            text: "three quarters".to_owned(),
        },
    );
    window.app.state.results.results.session.viewer = ResultViewer::Waves;
    window.results();
    let page = window.printed_once_calculated();
    let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
        panic!("one strip is one page")
    };
    let keys: Vec<_> = plot.traces.iter().map(|trace| trace.key_label()).collect();
    assert_eq!(keys, ["B", &its_name, "V(a)-V(b)"]);
    let swings: Vec<f64> = plot
        .traces
        .iter()
        .map(|trace| {
            let heights = trace.paths.iter().flatten().map(|point| point.y_um);
            let (low, high) = (heights.clone().min(), heights.max());
            (high.expect("points") - low.expect("points")) as f64
        })
        .collect();
    for (swing, volts) in swings.iter().zip([1.5, 1.0, 0.5]) {
        let share = swing / swings[0] * 1.5;
        assert!((share - volts).abs() < 0.01, "{share} V for {volts} V");
    }
    let notes: Vec<_> = plot
        .annotations
        .iter()
        .map(|note| note.lines.join(" "))
        .collect();
    assert_eq!(notes, ["three quarters"]);
}

/// Eleven values of a resistor are eleven curves over each other on the sheet and on its one
/// page, each named by its value in the key.
#[test]
fn a_stepped_run_is_one_page_naming_each_point() {
    let root = unique_temp_dir("deck-steps");
    let deck = root.join("steps.cir");
    std::fs::write(
        &deck,
        "* steps\nV1 a 0 SIN(0 1 1k)\nR1 a b 1k\nR2 b 0 {RL}\n.param RL=1k\n\
         .step param RL 1k 11k 1k\n.probe v(b)\n.tran 10u 2m\n.end\n",
    )
    .expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.results();
    let _ = std::fs::remove_dir_all(&root);
    let page = printed(&window.app.state);
    let HardcopySemanticDocument::Plot(plot) = page.semantic_document() else {
        panic!("one page for the family")
    };
    let keys: std::collections::BTreeSet<_> =
        plot.traces.iter().map(|trace| trace.key_label()).collect();
    assert_eq!(keys.len(), 11, "{keys:?}");
    assert!(keys.iter().any(|key| key.contains("11k")), "{keys:?}");
}

/// Half of `A` drawn against `A` is a line of slope one half, and it is the second page of its
/// sheet: from corner to corner of its frame, rising with the input.
#[test]
fn a_strip_drawn_against_a_signal_is_the_page_after_its_analysis() {
    let root = unique_temp_dir("deck-against");
    let deck = root.join("against.cir");
    // The measurement has the run keep V(a).
    let outputs = ".probe v(b)\n.meas tran top max V(a)\n";
    std::fs::write(&deck, divider("1k", outputs)).expect("the deck is written");
    let mut window = Window::over(&deck);
    window.run();
    window.results();
    let _ = std::fs::remove_dir_all(&root);
    // The run opens on its AC analysis, which plots V(b) too.
    window.pick(AnalysisType::Transient);
    let (run, tran) = window.shown(AnalysisType::Transient);
    let strip = AnalysisPresentationKey::new(run.dataset_id, tran);
    let session = &mut window.app.state.results.results.session;
    session.viewer = ResultViewer::Waves;
    session.xy_strips.push(XyStrip::new(
        strip,
        "V",
        Abscissa::Signal {
            name: "A".to_owned(),
        },
    ));
    window.results();

    let page = window.printed_once_calculated();
    let HardcopySemanticDocument::Aggregate(pages) = page.semantic_document() else {
        panic!("a page for each strip")
    };
    let [_, against] = pages.children.as_slice() else {
        panic!("{} pages", pages.children.len())
    };
    let HardcopySemanticDocument::Plot(plot) = against.document.as_ref() else {
        panic!("the strip prints as a plot")
    };
    let [half] = plot.traces.as_slice() else {
        panic!("{} curves", plot.traces.len())
    };
    assert_eq!(half.key_label(), "B");
    let points: Vec<_> = half.paths.iter().flatten().collect();
    let left = points
        .iter()
        .min_by_key(|point| point.x_um)
        .expect("points");
    let right = points
        .iter()
        .max_by_key(|point| point.x_um)
        .expect("points");
    let frame = plot.frames[0];
    assert!(left.y_um > right.y_um, "it rises with the input");
    for point in &points {
        // The place on the line from the leftmost point to the rightmost.
        let along = (point.x_um - left.x_um) as f64 / (right.x_um - left.x_um) as f64;
        let line = left.y_um as f64 + along * (right.y_um - left.y_um) as f64;
        assert!(
            (point.y_um as f64 - line).abs() <= 2.0,
            "{point:?} off {line}"
        );
        assert!((frame.minimum.y_um..=frame.maximum.y_um).contains(&point.y_um));
    }
}
