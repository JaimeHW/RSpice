//! A retained run as the reader handles it in Results: picked in the data
//! browser and shown under the strip's first tab, beside the tabs of the
//! saved documents, stepped through, and kept across a save and reopen.

use super::{browser_rows, strip_tabs};
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::commands::vocabulary::ShellCommand;
use egui::accesskit::{Action, ActionRequest, Node, NodeId, Role, TreeId};
use rspice_app_results::workbench::chrome::document_bar::results::{show_run, shown_document};
use rspice_app_results::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultViewer, working_view,
};
use rspice_app_results::workbench::results::commands::ResultsCommand;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_runs::simulation::controller::test_execution::{
    run_generated_batches, state_with_current_clean_drc,
};
use rspice_app_state::product::{DatasetId, ResultDocumentId};
use rspice_app_state::state::{
    AnalysisResult, AnalysisType, RetainedTrace, SimulationRunLifecycle,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::document_bar::activate_document;
use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
use rspice_results_ui::document_dialogs::ResultDocumentDialog;
use rspice_ui_kit::raster::HeadlessContext as _;

const TIME: [f64; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];

/// Run the session's active plan once, its transient answering `out` over
/// `time`, and finish the run, its samples held in memory.
fn run_plan_over(state: &mut AppState, time: [f64; 5], out: [f64; 5]) {
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(state)
        .expect("clean plan preflight");
    state.model.simulation.execution.request_simulate_run_set();
    controller.start_simulation(state);
    let provenance = controller
        .current_provenance
        .clone()
        .expect("the plan's prepared task");
    state.model.simulation.retained.runs[0].add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
            .with_provenance(provenance)
            .with_waveforms(vec![
                RetainedTrace::new("V(in)", time.to_vec(), vec![1.0; 5], "#ffffff"),
                RetainedTrace::new("V(out)", time.to_vec(), out.to_vec(), "#ffffff"),
            ]),
    );
    controller.abort();
    state.model.simulation.retained.runs[0]
        .finish_lifecycle(SimulationRunLifecycle::Completed)
        .expect("the run finishes");
}

/// Run the session's active plan once over the first second.
fn run_plan(state: &mut AppState, out: [f64; 5]) {
    run_plan_over(state, TIME, out);
}

/// A session with one finished run of its plan, Results in front.
fn session_with_a_run() -> AppState {
    let host = state_with_current_clean_drc();
    let mut state = AppState::default();
    state.model = host.model;
    state.runs = host.runs;
    state.workbench.activate(Workspace::Results);
    run_plan(&mut state, [0.0, 0.4, 1.0, 0.4, 0.0]);
    state
}

/// The datasets of the retained runs, newest first.
fn newest_first(state: &AppState) -> Vec<DatasetId> {
    let mut runs: Vec<_> = state.model.simulation.retained.runs.iter().collect();
    runs.sort_by_key(|run| std::cmp::Reverse(run.id));
    runs.into_iter().map(|run| run.dataset_id).collect()
}

/// Save `state`'s project to a scratch folder and open it again in a new
/// session. The reopened runs read their samples from the results folder
/// beside the project file, so the folder stays while the test holds it.
fn save_and_reopen(mut state: AppState) -> (AppState, ScratchFolder) {
    let root = std::env::temp_dir().join(format!("rspice-runs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("a scratch folder");
    let path = root.join("runs.rspiceproj");
    assert!(state.save_project_to_path(&path), "the project saves");
    drop(state);
    let mut state = AppState::default();
    let reopened = state.load_project_from_path(&path);
    assert!(reopened, "the project reopens");
    (state, ScratchFolder(root))
}

/// A scratch folder removed when the test lets go of it.
struct ScratchFolder(std::path::PathBuf);

impl Drop for ScratchFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_saved_from_memory_reopens_with_the_digest_it_had() {
    let state = session_with_a_run();
    let run = &state.model.simulation.retained.runs[0];
    let (dataset, before) = (run.dataset_id, run.dataset_content_digest());

    let (state, _folder) = save_and_reopen(state);
    let run = state
        .model
        .simulation
        .retained
        .run_by_dataset_id(dataset)
        .expect("the run reopens");
    assert_eq!(
        run.dataset_content_digest(),
        before,
        "the same samples have the same digest wherever they are held"
    );
}

/// A run's name and note are the reader's, kept with the project as
/// Assembler's History keeps a run's name and comment; neither is result
/// content, so neither moves the digest.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_renamed_and_annotated_run_reopens_as_the_reader_left_it() {
    let mut state = session_with_a_run();
    let run = state
        .model
        .simulation
        .retained
        .runs
        .first_mut()
        .expect("the run");
    let (dataset, digest) = (run.dataset_id, run.dataset_content_digest());
    let stamp = run.start_stamp().expect("the run's start");
    run.rename("Bias at 1.8 V");
    run.note = "Supply ripple fixed".to_owned();
    assert_eq!(run.label, format!("Bias at 1.8 V ({stamp})"));
    assert_eq!(
        run.dataset_content_digest(),
        digest,
        "a name is not content"
    );

    let (state, _folder) = save_and_reopen(state);
    let run = state
        .model
        .simulation
        .retained
        .run_by_dataset_id(dataset)
        .expect("the run reopens");
    assert_eq!(run.name(), "Bias at 1.8 V");
    assert_eq!(run.note, "Supply ripple fixed");
    assert_eq!(run.dataset_content_digest(), digest);
}

/// A run the engine solved keeps its samples in the store from the start,
/// and the save copies its segments beside the project file.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_solved_run_reopens_with_the_digest_it_had() {
    let host = run_generated_batches(state_with_current_clean_drc(), 1);
    let mut state = AppState::default();
    state.model = host.model;
    state.runs = host.runs;
    let run = &state.model.simulation.retained.runs[0];
    assert!(
        !run.holds_samples_in_memory(),
        "a solved run is in the store"
    );
    let (dataset, before) = (run.dataset_id, run.dataset_content_digest());

    let (state, _folder) = save_and_reopen(state);
    let run = state
        .model
        .simulation
        .retained
        .run_by_dataset_id(dataset)
        .expect("the run reopens");
    assert_eq!(
        run.dataset_content_digest(),
        before,
        "the same samples have the same digest wherever they are held"
    );
}

/// The application on a session, drawn whole, frame after frame.
struct Desk {
    ctx: egui::Context,
    app: RSpiceApp,
    time: f64,
}

impl Desk {
    fn new(state: AppState) -> Self {
        let ctx = egui::Context::default();
        // The keys pressed are those of Windows and Linux.
        ctx.set_os(egui::os::OperatingSystem::Nix);
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state = state;
        app.state.workbench.activate(Workspace::Results);
        let mut desk = Self {
            ctx,
            app,
            time: 0.0,
        };
        desk.settle();
        desk
    }

    /// Draw one frame of the whole application with `events`.
    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 0.02;
        let app = &mut self.app;
        self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 900.0),
                )),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        )
    }

    fn settle(&mut self) -> egui::FullOutput {
        self.frame(Vec::new());
        self.frame(Vec::new());
        self.frame(Vec::new())
    }

    /// Press `key` and draw the frames it takes.
    fn press(&mut self, key: egui::Key) {
        self.chord(key, egui::Modifiers::NONE);
    }

    /// Press `key` with `modifiers` held and draw the frames it takes.
    fn chord(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        self.frame(vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.settle();
    }

    /// Pick the run of `dataset` in the data browser, as clicking its row
    /// does, and draw the frames it takes.
    fn pick(&mut self, dataset: DatasetId) {
        show_run(&mut self.app.state.results_parts(), dataset).expect("the run shows");
        self.settle();
    }

    /// The accessibility tree of a settled frame.
    fn nodes(&mut self) -> Vec<(NodeId, Node)> {
        let output = self.settle();
        output
            .platform_output
            .accesskit_update
            .expect("accessibility tree")
            .nodes
    }

    /// Click `node`, as AccessKit's default action does, and draw the
    /// frames it takes.
    fn click(&mut self, node: NodeId) {
        self.frame(vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: node,
            data: None,
        })]);
        self.settle();
    }

    /// Give `node` the keyboard, as AccessKit's focus action does, and draw
    /// the frames it takes.
    fn focus(&mut self, node: NodeId) {
        self.frame(vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: node,
            data: None,
        })]);
        self.settle();
    }

    /// Where the open menu's item labelled `label` stands.
    fn menu_item(&mut self, label: &str) -> egui::Rect {
        let nodes = self.nodes();
        let bounds = nodes
            .iter()
            .filter(|(_, node)| node.role() == Role::MenuItem && node.label() == Some(label))
            .find_map(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("the menu offers {label}"));
        egui::Rect::from_min_max(
            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
        )
    }

    /// Choose the strip's tab labelled `label`, as a click on it does.
    fn click_tab(&mut self, label: &str) {
        let tab = strip_tabs::tab(&self.nodes(), label);
        self.click(tab.id);
    }

    /// Right-click at `at` with the mouse and draw the frames it takes.
    fn right_click(&mut self, at: egui::Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(at)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
        self.settle();
    }

    /// Choose the button labelled `label`: a menu's item or a form's.
    fn choose(&mut self, label: &str) {
        let nodes = self.nodes();
        let (button, _) = nodes
            .iter()
            .find(|(_, node)| pressable(node) && node.label() == Some(label))
            .unwrap_or_else(|| panic!("{label} is offered"));
        self.click(*button);
    }

    /// Choose the button labelled `label` nearest below `top`: the item of
    /// the menu opened there, or the form's button under its list.
    fn choose_below(&mut self, label: &str, top: f32) {
        let nodes = self.nodes();
        let (button, _) = nodes
            .iter()
            .filter(|(_, node)| pressable(node) && node.label() == Some(label))
            .filter_map(|(id, node)| Some((*id, node.bounds()?.y0)))
            .filter(|(_, y)| *y >= f64::from(top))
            .min_by(|(_, above), (_, below)| above.total_cmp(below))
            .unwrap_or_else(|| panic!("{label} is offered below {top}"));
        self.click(button);
    }

    /// The rows Open result document lists, top to bottom, by the name of
    /// the document each leads with, among `names`. A grid's row reads each
    /// cell after its column's head.
    fn listed(&mut self, names: &[&str]) -> Vec<(NodeId, String, f32)> {
        let nodes = self.nodes();
        let mut rows = nodes
            .iter()
            .filter(|(_, node)| node.role() == Role::Row)
            .filter_map(|(id, node)| {
                let label = node.label()?;
                let name = names
                    .iter()
                    .find(|name| label.starts_with(&format!("Name: {name}, ")))?;
                Some((*id, (*name).to_owned(), node.bounds()?.y1 as f32))
            })
            .collect::<Vec<_>>();
        rows.sort_by(|above, below| above.2.total_cmp(&below.2));
        rows
    }

    /// Open the document named `name` from Open result document: its row,
    /// then the form's Open.
    fn open_listed(&mut self, name: &str) {
        let (row, _, bottom) = self
            .listed(&[name])
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("the form lists {name}"));
        self.click(row);
        self.choose_below("Open", bottom);
    }

    /// Run the command `key`, as its menu row does, and draw the frames it
    /// takes.
    fn run(&mut self, key: rspice_app_state::state::command_catalog::CommandKey) {
        self.app.execute_command_key(key);
        self.settle();
    }

    /// The run Results draws.
    fn shown(&self) -> Option<DatasetId> {
        let simulation = &self.app.state.model.simulation;
        simulation.active_run().map(|run| run.dataset_id)
    }

    /// The saved document Results shows, if one is.
    fn shown_document(&self) -> Option<ResultDocumentId> {
        shown_document(self.app.state.results_reads())
    }

    /// The label the data browser gives the run of `dataset`.
    fn label_of(&self, dataset: DatasetId) -> String {
        let simulation = &self.app.state.model.simulation;
        let run = simulation.retained.run_by_dataset_id(dataset);
        run.expect("a retained run").label.clone()
    }

    fn name_of(&self, dataset: DatasetId) -> String {
        let simulation = &self.app.state.model.simulation;
        let run = simulation.retained.run_by_dataset_id(dataset);
        run.expect("a retained run").name().to_owned()
    }
}

/// A second test, copied from the first as Duplicate does, and opened.
fn clone_plan(state: &mut AppState, name: &str) {
    let model = &mut state.model;
    let source = model
        .sim_setup
        .stable_analysis_plan()
        .expect("a test is open")
        .id();
    model
        .duplicate_test(source, name)
        .expect("the test duplicates");
}

/// Two runs of the first plan, the newer over two seconds; a run of a
/// second plan; and the first plan's view saved as a document. The browser
/// shows the first plan's newer run.
struct Bench {
    desk: Desk,
    /// The first plan's runs, older first.
    first: [DatasetId; 2],
    /// The second plan's run.
    other: DatasetId,
    saved: ResultDocumentId,
}

fn bench() -> Bench {
    let mut state = session_with_a_run();
    run_plan_over(
        &mut state,
        [0.0, 0.5, 1.0, 1.5, 2.0],
        [0.0, 0.2, 0.4, 1.0, 0.1],
    );
    let [newer, older] = newest_first(&state)[..] else {
        panic!("two runs");
    };
    let mut desk = Desk::new(state);
    assert_eq!(desk.shown(), Some(newer));
    let view =
        working_view::view_of_run(desk.app.state.results_reads(), newer).expect("the plan's view");
    let saved = working_view::save_as_document(&mut desk.app.state.results_parts(), view, "Bias")
        .expect("the view saves as a document");
    clone_plan(&mut desk.app.state, "Corner");
    run_plan(&mut desk.app.state, [0.0, 0.1, 0.2, 0.3, 0.4]);
    desk.settle();
    let other = newest_first(&desk.app.state)[0];
    desk.pick(newer);
    Bench {
        desk,
        first: [older, newer],
        other,
        saved,
    }
}

/// Stepping to the plan's other run keeps the sheet, the view's panes and
/// the X range, and each cursor the other run's X still reaches.
#[test]
fn stepping_through_a_plans_runs_keeps_the_panes_the_x_range_and_the_cursors() {
    let Bench {
        mut desk, first, ..
    } = bench();
    let [older, newer] = first;
    let analysis = |desk: &Desk| {
        let run = desk.app.state.model.simulation.active_run().expect("a run");
        AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0])
    };
    let panes = |desk: &Desk| {
        let reads = desk.app.state.results_reads();
        let view = working_view::view_of_run(reads, desk.shown().expect("a run"))
            .expect("the plan's view");
        let content = &desk.app.state.model.workspace.content;
        let document = content.visualization_document(view);
        let panes = document.expect("the view").panes();
        (view, panes.iter().map(|pane| pane.id).collect::<Vec<_>>())
    };
    let x_range = |desk: &Desk| {
        let session = &desk.app.state.results.results.session;
        session
            .analysis_plot_view_pane(ResultViewer::Waves, analysis(desk), 0)
            .x
    };
    let cursors = |desk: &Desk| {
        let session = &desk.app.state.results.results.session;
        (session.cursors.a, session.cursors.b)
    };
    assert_eq!(desk.shown(), Some(newer));
    let key = analysis(&desk);
    let session = &mut desk.app.state.results.results.session;
    session.viewer = ResultViewer::Waves;
    session
        .analysis_plot_view_pane_mut(ResultViewer::Waves, key, 0)
        .x = Some((0.25, 0.75));
    session.cursors.a = Some(0.5);
    session.cursors.b = Some(1.5);
    session.cursor_strip = Some(0);
    desk.settle();
    let kept = panes(&desk);

    desk.press(egui::Key::PageDown);
    assert_eq!(
        desk.shown(),
        Some(older),
        "Page Down steps to the older run"
    );
    assert_eq!(
        desk.app.state.results.results.session.viewer,
        ResultViewer::Waves
    );
    assert_eq!(panes(&desk), kept);
    assert_eq!(x_range(&desk), Some((0.25, 0.75)));
    assert_eq!(
        cursors(&desk),
        (Some(0.5), None),
        "B at 1.5 s is past the older run's first second"
    );

    desk.press(egui::Key::PageUp);
    assert_eq!(desk.shown(), Some(newer), "Page Up steps back");
    assert_eq!(panes(&desk), kept);
    assert_eq!(x_range(&desk), Some((0.25, 0.75)));
    assert_eq!(cursors(&desk), (Some(0.5), None));
}

/// The strip's first tab is the run the browser picked, and it never
/// closes; each saved document's tab follows it. The commands that step
/// through and close tabs work on the strip: Next and Previous move between
/// the run and the document, and Close others and Close all close a
/// document's tab, keep the document, and leave the run's tab.
#[test]
fn the_run_tab_leads_and_the_tab_commands_work_on_the_strip() {
    let Bench {
        mut desk,
        first,
        saved,
        ..
    } = bench();
    let run = desk.name_of(first[1]);
    let nodes = desk.nodes();
    let tabs = strip_tabs::tabs(&nodes);
    assert_eq!(strip_tabs::labels(&nodes), [run.as_str(), "Bias"]);
    assert!(tabs[0].selected, "the run's tab is not in front");
    assert!(!tabs[0].closable, "the run's tab offers a close");
    assert!(tabs[1].closable, "the document's tab offers no close");
    for command in [
        ShellCommand::PreviousDocument,
        ShellCommand::NextDocument,
        ShellCommand::CloseOtherDocuments,
        ShellCommand::CloseAllDocuments,
    ] {
        assert_eq!(
            command.availability(&desk.app),
            CommandAvailability::Available,
            "{command:?}"
        );
    }

    desk.run(ShellCommand::NextDocument.key());
    assert_eq!(
        desk.shown_document(),
        Some(saved),
        "Next shows the document"
    );
    assert!(strip_tabs::tab(&desk.nodes(), "Bias").selected);
    desk.run(ShellCommand::PreviousDocument.key());
    assert_eq!(desk.shown_document(), None, "Previous shows the run");
    assert_eq!(desk.shown(), Some(first[1]));

    let kept = |desk: &Desk| {
        let content = &desk.app.state.model.workspace.content;
        content.visualization_document(saved).is_some()
    };
    let document = WorkspaceDocumentId::VisualizationDocument(saved);
    for close in [
        ShellCommand::CloseOtherDocuments,
        ShellCommand::CloseAllDocuments,
    ] {
        assert!(activate_document(&mut desk.app.state, &document));
        desk.settle();
        if close == ShellCommand::CloseOtherDocuments {
            desk.click_tab(&run);
        }
        assert_eq!(
            close.availability(&desk.app),
            CommandAvailability::Available,
            "{close:?}"
        );
        desk.run(close.key());
        assert_eq!(
            strip_tabs::labels(&desk.nodes()),
            [run.clone()],
            "{close:?} leaves the document's tab"
        );
        assert!(kept(&desk), "{close:?} deleted the document");
        assert_eq!(desk.shown_document(), None);
        assert_eq!(desk.shown(), Some(first[1]));
    }
}

/// Whether `node` is something a reader presses: a button, or a menu's
/// item.
fn pressable(node: &Node) -> bool {
    matches!(node.role(), Role::Button | Role::MenuItem)
}

/// File ▸ Close and Ctrl+W close the document tab in front, as every
/// tabbed tool does, and keep the document; on the run's tab, which never
/// closes, Close is off and says why.
#[test]
fn close_shuts_the_document_tab_in_front_and_is_off_on_the_runs_tab() {
    let Bench {
        mut desk,
        first,
        saved,
        ..
    } = bench();
    let run = desk.name_of(first[1]);
    assert_eq!(desk.shown_document(), None);
    assert_eq!(
        ShellCommand::CloseActiveDocument.availability(&desk.app),
        CommandAvailability::Disabled("the run's tab never closes")
    );

    desk.click_tab("Bias");
    assert_eq!(desk.shown_document(), Some(saved));
    assert_eq!(
        ShellCommand::CloseActiveDocument.availability(&desk.app),
        CommandAvailability::Available
    );
    desk.chord(
        egui::Key::W,
        egui::Modifiers {
            ctrl: true,
            command: true,
            ..egui::Modifiers::NONE
        },
    );
    assert_eq!(strip_tabs::labels(&desk.nodes()), [run.clone()]);
    let content = &desk.app.state.model.workspace.content;
    assert!(
        content.visualization_document(saved).is_some(),
        "closing the tab deleted the document"
    );
    assert_eq!(
        desk.shown(),
        Some(first[1]),
        "the run's tab is not in front"
    );

    let document = WorkspaceDocumentId::VisualizationDocument(saved);
    assert!(activate_document(&mut desk.app.state, &document));
    assert_eq!(strip_tabs::labels(&desk.nodes()), [run.as_str(), "Bias"]);
    desk.run(ShellCommand::CloseActiveDocument.key());
    assert_eq!(strip_tabs::labels(&desk.nodes()), [run]);
    assert_eq!(desk.shown_document(), None);
}

/// The data browser lists data only: runs, their analyses and signals, on
/// either of its tabs, and no saved document, whose tab shows it instead.
#[test]
fn the_browser_lists_no_saved_document() {
    let Bench { mut desk, .. } = bench();
    let documents = |nodes: &[(NodeId, Node)]| {
        nodes
            .iter()
            .filter(|(_, node)| node.role() != Role::Tab)
            .filter(|(_, node)| {
                node.label().is_some_and(|label| {
                    label.starts_with("Bias") || label.starts_with("Documents")
                }) || node
                    .description()
                    .is_some_and(|description| description.starts_with("Saved result document"))
            })
            .map(|(_, node)| node.label().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    let nodes = desk.nodes();
    assert_eq!(
        documents(&nodes),
        Vec::<String>::new(),
        "on the Signals tab"
    );
    let (datasets, _) = nodes
        .iter()
        .find(|(_, node)| {
            node.label()
                .is_some_and(|label| label.starts_with("Datasets,"))
        })
        .expect("the Datasets tab");
    desk.click(*datasets);
    assert_eq!(
        documents(&desk.nodes()),
        Vec::<String>::new(),
        "on the Datasets tab"
    );
}

/// A document's tab shows the document, and no run's head reads as shown
/// under it. Picking a run's analysis in the browser brings the run's tab
/// forward on that run and keeps the document's tab; so does picking a run's
/// row on the Datasets tab.
#[test]
fn a_browser_pick_over_a_document_brings_the_run_tab_forward() {
    let Bench {
        mut desk,
        first,
        saved,
        other,
    } = bench();
    desk.click_tab("Bias");
    assert_eq!(desk.shown_document(), Some(saved));
    assert_eq!(
        browser_rows::shown(&desk.nodes()),
        Vec::<String>::new(),
        "a run's head reads as shown under the document"
    );

    // The other plan's run is folded: open it, then pick its analysis.
    let label = desk.label_of(other);
    let head = browser_rows::run_head(&desk.nodes(), &label);
    desk.click(head.id);
    let analysis = browser_rows::analysis_under(&desk.nodes(), &label);
    desk.click(analysis.id);
    assert_eq!(desk.shown_document(), None);
    assert_eq!(desk.shown(), Some(other));
    let nodes = desk.nodes();
    let tabs = strip_tabs::tabs(&nodes);
    assert_eq!(
        strip_tabs::labels(&nodes),
        [desk.name_of(other).as_str(), "Bias"]
    );
    assert!(tabs[0].selected && !tabs[1].selected);
    assert!(browser_rows::run_head(&nodes, &label).shown);

    desk.click_tab("Bias");
    assert_eq!(desk.shown_document(), Some(saved));
    desk.pick(first[0]);
    assert_eq!(desk.shown_document(), None);
    assert_eq!(desk.shown(), Some(first[0]));
    let nodes = desk.nodes();
    assert_eq!(strip_tabs::tabs(&nodes)[0].label, desk.name_of(first[0]));
    assert!(strip_tabs::tabs(&nodes)[0].selected);
}

/// A run made while a saved document is in front leaves the document there,
/// which moves to it, and is the one the run's tab names and shows.
#[test]
fn a_run_made_behind_a_document_is_the_one_its_run_tab_shows() {
    let mut desk = Desk::new(session_with_a_run());
    let first = desk.shown().expect("the first run");
    let view =
        working_view::view_of_run(desk.app.state.results_reads(), first).expect("the plan's view");
    let saved = working_view::save_as_document(&mut desk.app.state.results_parts(), view, "Bias")
        .expect("the view saves as a document");
    desk.settle();
    desk.click_tab("Bias");
    assert_eq!(desk.shown_document(), Some(saved));

    run_plan(&mut desk.app.state, [0.0, 0.2, 0.4, 1.0, 0.1]);
    desk.settle();
    let second = newest_first(&desk.app.state)[0];
    assert_ne!(second, first);
    assert_eq!(desk.shown_document(), Some(saved));
    assert_eq!(desk.shown(), Some(second), "the document follows its test");
    let name = desk.name_of(second);
    assert_eq!(strip_tabs::labels(&desk.nodes()), [name.as_str(), "Bias"]);

    desk.click_tab(&name);
    assert_eq!(desk.shown_document(), None);
    assert_eq!(desk.shown(), Some(second));
}

/// Open result document lists every saved document, the newest first.
/// Opening a document whose tab was closed adds its tab and brings it
/// forward; opening one whose tab is open brings that tab forward and adds
/// no second.
#[test]
fn open_result_document_adds_a_tab_or_brings_its_tab_forward() {
    let Bench {
        mut desk,
        first,
        saved,
        ..
    } = bench();
    let view = working_view::view_of_run(desk.app.state.results_reads(), first[1])
        .expect("the plan's view");
    working_view::save_as_document(&mut desk.app.state.results_parts(), view, "Settling")
        .expect("the view saves as a document");
    let run = desk.name_of(first[1]);
    assert_eq!(
        strip_tabs::labels(&desk.nodes()),
        [run.as_str(), "Bias", "Settling"]
    );
    desk.run(ShellCommand::CloseAllDocuments.key());
    assert_eq!(strip_tabs::labels(&desk.nodes()), [run.clone()]);

    desk.run(ResultsCommand::OpenResultDocument.key());
    assert!(
        matches!(
            desk.app.state.results.result_document_dialog,
            Some(ResultDocumentDialog::Open(_))
        ),
        "the form opens"
    );
    let listed = desk
        .listed(&["Bias", "Settling"])
        .into_iter()
        .map(|(_, name, _)| name)
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        ["Settling", "Bias"],
        "the newest is not listed first"
    );
    desk.open_listed("Bias");
    assert!(
        desk.app.state.results.result_document_dialog.is_none(),
        "the form stays open"
    );
    let nodes = desk.nodes();
    assert_eq!(strip_tabs::labels(&nodes), [run.as_str(), "Bias"]);
    assert!(strip_tabs::tab(&nodes, "Bias").selected);
    assert_eq!(desk.shown_document(), Some(saved));

    desk.click_tab(&run);
    assert_eq!(desk.shown_document(), None);
    desk.run(ResultsCommand::OpenResultDocument.key());
    desk.open_listed("Bias");
    let nodes = desk.nodes();
    assert_eq!(
        strip_tabs::labels(&nodes),
        [run.as_str(), "Bias"],
        "the document took a second tab"
    );
    assert!(strip_tabs::tab(&nodes, "Bias").selected);
    assert_eq!(desk.shown_document(), Some(saved));
}

/// A document's tab menu renames the document, closes its tab and deletes
/// it. It hangs below the tab, whether a right-click or the keyboard opens
/// it. Closing keeps the document; deleting asks nothing, since Undo puts
/// the document back as it was, changed when it was, and the run's tab
/// comes forward.
#[test]
fn a_document_tabs_menu_renames_closes_and_deletes_it() {
    let Bench {
        mut desk,
        first,
        saved,
        ..
    } = bench();
    let run = desk.name_of(first[1]);
    let bias = strip_tabs::tab(&desk.nodes(), "Bias");
    desk.right_click(bias.centre);
    // From the tab's bottom-left corner, as a menu of the menu bar hangs
    // from its name, never over the tab's name.
    let hangs_below = |item: egui::Rect, tab: egui::Rect| {
        item.top() >= tab.bottom() && (0.0..=12.0).contains(&(item.left() - tab.left()))
    };
    let item = desk.menu_item("Rename\u{2026}");
    assert!(
        hangs_below(item, bias.rect),
        "{item:?} under {:?}",
        bias.rect
    );
    desk.choose_below("Rename\u{2026}", bias.centre.y);
    let Some(ResultDocumentDialog::Rename(mut draft)) =
        desk.app.state.results.result_document_dialog.clone()
    else {
        panic!("Rename opens its form");
    };
    assert_eq!(draft.from, "Bias");
    draft.title = "Bias sweep".to_owned();
    desk.app.state.results.result_document_dialog = Some(ResultDocumentDialog::Rename(draft));
    desk.choose("Rename");
    let nodes = desk.nodes();
    assert_eq!(strip_tabs::labels(&nodes), [run.as_str(), "Bias sweep"]);
    let tab = strip_tabs::tab(&nodes, "Bias sweep");
    assert!(tab.selected, "the renamed document is not in front");

    // Shift+F10 on the tab with the keyboard hangs the same menu there.
    desk.focus(tab.id);
    desk.chord(egui::Key::F10, egui::Modifiers::SHIFT);
    let item = desk.menu_item("Rename\u{2026}");
    assert!(hangs_below(item, tab.rect), "{item:?} under {:?}", tab.rect);
    desk.press(egui::Key::Escape);

    desk.right_click(tab.centre);
    desk.choose_below("Close", tab.centre.y);
    assert_eq!(strip_tabs::labels(&desk.nodes()), [run.clone()]);
    let content = &desk.app.state.model.workspace.content;
    assert!(
        content.visualization_document(saved).is_some(),
        "closing the tab deleted the document"
    );
    assert_eq!(desk.shown(), Some(first[1]));

    let document = WorkspaceDocumentId::VisualizationDocument(saved);
    assert!(activate_document(&mut desk.app.state, &document));
    let tab = strip_tabs::tab(&desk.nodes(), "Bias sweep");
    let changed = desk
        .app
        .state
        .model
        .workspace
        .content
        .visualization_document_changed_at(saved)
        .expect("the renamed document has a time");
    desk.right_click(tab.centre);
    desk.choose_below("Delete", tab.centre.y);
    let content = &desk.app.state.model.workspace.content;
    assert!(content.visualization_document(saved).is_none());
    assert_eq!(strip_tabs::labels(&desk.nodes()), [run.clone()]);
    assert_eq!(desk.shown_document(), None);
    assert_eq!(
        desk.shown(),
        Some(first[1]),
        "the browser's run shows again"
    );
    assert_eq!(
        desk.app.state.prompt_text(),
        Some("Deleted Bias sweep. Undo puts it back.")
    );

    desk.app.execute_command_key(ids::UNDO);
    assert_eq!(
        strip_tabs::labels(&desk.nodes()),
        [run.as_str(), "Bias sweep"]
    );
    assert_eq!(
        desk.app
            .state
            .model
            .workspace
            .content
            .visualization_document_changed_at(saved),
        Some(changed),
        "the document put back took a new time"
    );
}

/// A signal's menu makes a new result document over the signal's own run
/// and analysis, not over the run Results showed, with that signal ticked and
/// no other, and Results then shows the signal's run.
#[test]
fn a_signals_new_result_document_opens_on_its_run_and_analysis_with_it_ticked() {
    let Bench {
        mut desk,
        first,
        other,
        ..
    } = bench();
    let [_, newer] = first;
    desk.pick(other);
    assert_eq!(desk.shown(), Some(other));
    // A query opens every run, so the newer run's signals are listed under
    // its head while the other plan's run is shown.
    desk.app.state.workbench.set_navigator_filter("out");
    let nodes = desk.nodes();
    let head = browser_rows::run_head(&nodes, &desk.label_of(newer));
    let mut signals = nodes
        .iter()
        .filter(|(_, node)| {
            node.label()
                .is_some_and(|label| label.starts_with("V(out), "))
        })
        .filter_map(|(_, node)| node.bounds())
        .filter(|bounds| bounds.y0 > head.top)
        .collect::<Vec<_>>();
    signals.sort_by(|above, below| above.y0.total_cmp(&below.y0));
    let signal = signals.first().expect("the newer run lists V(out)");
    desk.right_click(egui::pos2(
        ((signal.x0 + signal.x1) * 0.5) as f32,
        ((signal.y0 + signal.y1) * 0.5) as f32,
    ));
    // The sheet bar offers the same words; the menu's entry is the one in
    // the column of the menu's own Send to calculator, wherever the window
    // let the menu open.
    let nodes = desk.nodes();
    let button = |label: &str| {
        let label = label.to_owned();
        nodes.iter().filter(move |(_, node)| {
            node.role() == Role::Button && node.label() == Some(label.as_str())
        })
    };
    let menu = button("Send to calculator")
        .find_map(|(_, node)| node.bounds())
        .expect("the signal's menu opens");
    let (entry, _) = button("New result document…")
        .find(|(_, node)| {
            node.bounds()
                .is_some_and(|bounds| (bounds.x0 - menu.x0).abs() < 0.5)
        })
        .expect("the signal's menu offers New result document…");
    desk.click(*entry);

    let draft = &desk.app.state.results.create_result_document;
    assert!(draft.open, "the form opens");
    assert_eq!(draft.dataset_id, Some(newer), "on the signal's run");
    assert_eq!(draft.analysis, Some(0), "and on its analysis");
    assert_eq!(draft.signals, ["V(out)"], "with the signal ticked");
    assert_eq!(desk.shown(), Some(newer), "the signal's run shows");
    assert_eq!(desk.shown_document(), None);
}

/// The Datasets tab draws the rows in view and no others: of a hundred and
/// twenty runs, the newest's row is drawn and the oldest's is not.
#[test]
fn the_datasets_tab_draws_only_the_rows_in_view() {
    const RUNS: usize = 120;
    let mut state = session_with_a_run();
    state.model.simulation.retained.retained_dataset_limit = Some(RUNS);
    for _ in 1..RUNS {
        run_plan(&mut state, [0.0, 0.2, 0.4, 1.0, 0.1]);
    }
    let runs = newest_first(&state);
    assert_eq!(runs.len(), RUNS);
    let mut desk = Desk::new(state);
    let nodes = desk.nodes();
    let (tab, _) = nodes
        .iter()
        .find(|(_, node)| {
            node.label()
                .is_some_and(|label| label.starts_with("Datasets,"))
        })
        .expect("the Datasets tab");
    desk.click(*tab);
    // A run's row answers to its run's id, whatever its place.
    let drawn = |desk: &Desk, dataset: DatasetId| {
        desk.ctx
            .read_response(egui::Id::new(("workbench.results.run-row", dataset)))
            .is_some()
    };
    assert!(drawn(&desk, runs[0]), "the newest run's row is not drawn");
    assert!(
        !drawn(&desk, runs[RUNS - 1]),
        "the oldest run's row is drawn out of view"
    );
}

/// A finished run of the plan shown shows, unless the reader picked an
/// older run of it.
#[test]
fn a_new_run_of_the_plan_shown_shows_unless_an_older_run_was_picked() {
    let mut desk = Desk::new(session_with_a_run());
    let first = desk.shown().expect("the first run");
    run_plan(&mut desk.app.state, [0.0, 0.2, 0.4, 1.0, 0.1]);
    desk.settle();
    let second = newest_first(&desk.app.state)[0];
    assert_eq!(desk.shown(), Some(second), "the new run shows");

    desk.pick(first);
    run_plan(&mut desk.app.state, [0.0, 0.1, 0.2, 0.3, 0.4]);
    desk.settle();
    let third = newest_first(&desk.app.state)[0];
    assert_ne!(third, second);
    assert_eq!(desk.shown(), Some(first), "the run picked stays");

    desk.pick(third);
    run_plan(&mut desk.app.state, [0.0, 0.3, 0.6, 0.9, 1.0]);
    desk.settle();
    let fourth = newest_first(&desk.app.state)[0];
    assert_eq!(
        desk.shown(),
        Some(fourth),
        "the newest run picked, the plan's next run shows"
    );
}

/// A saved document that moves to each new run of its test keeps the run it
/// shows in view from that run's menu in the data browser, and moves on again
/// the same way. No other run offers it. A right-click on the mark a run's
/// row carries opens the menu as one beside it does.
#[test]
fn a_documents_run_is_kept_in_view_from_its_menu() {
    use rspice_app_state::results::visualization_document::ResultDocumentTrackingMode;

    let Bench {
        mut desk,
        first: [older, newer],
        saved,
        ..
    } = bench();
    desk.click_tab("Bias");
    assert_eq!(desk.shown_document(), Some(saved));
    let mode = |desk: &Desk| {
        let content = &desk.app.state.model.workspace.content;
        let document = content.visualization_document(saved);
        document.expect("the saved document").tracking().mode
    };
    let open_menu = |desk: &mut Desk, dataset| {
        let label = desk.label_of(dataset);
        let nodes = desk.nodes();
        let head = browser_rows::run_head(&nodes, &label).id;
        let mut bounds = nodes.iter().filter(|(id, _)| *id == head);
        let bounds = bounds.find_map(|(_, node)| node.bounds()).expect("a row");
        let middle = egui::pos2(
            (bounds.x0 + bounds.x1) as f32 * 0.5,
            (bounds.y0 + bounds.y1) as f32 * 0.5,
        );
        desk.right_click(middle);
        let offered = desk.nodes();
        let show = |node: &Node| pressable(node) && node.label() == Some("Show");
        assert!(offered.iter().any(|(_, node)| show(node)), "the menu opens");
    };
    assert_eq!(mode(&desk), ResultDocumentTrackingMode::Latest);

    open_menu(&mut desk, older);
    let offered = desk.nodes();
    assert!(
        offered
            .iter()
            .all(|(_, node)| node.label() != Some("Keep in view")),
        "the document does not show this run"
    );
    desk.press(egui::Key::Escape);

    open_menu(&mut desk, newer);
    desk.choose("Keep in view");
    assert_eq!(mode(&desk), ResultDocumentTrackingMode::Pinned);
    open_menu(&mut desk, newer);
    desk.choose("Follow new runs");
    assert_eq!(mode(&desk), ResultDocumentTrackingMode::Latest);
}

/// A run's pin stands on its own row on the data browser's Datasets tab:
/// pressing it pins the run, so retention keeps it as a baseline, and
/// pressing it again releases it. Nothing else on the row flips it.
#[test]
fn a_runs_pin_on_its_row_pins_and_releases_it() {
    use egui::accesskit::Toggled;

    let mut desk = Desk::new(session_with_a_run());
    let (datasets, _) = desk
        .nodes()
        .into_iter()
        .find(|(_, node)| {
            node.label()
                .is_some_and(|label| label.starts_with("Datasets,"))
        })
        .expect("the Datasets tab");
    desk.click(datasets);
    let pin = |desk: &mut Desk| {
        desk.nodes()
            .into_iter()
            .find(|(_, node)| {
                node.role() == Role::Button
                    && node
                        .label()
                        .is_some_and(|label| label.starts_with("Pin Run "))
            })
            .map(|(id, node)| (id, node.toggled()))
            .expect("the run's row offers its pin")
    };
    let pinned = |desk: &Desk| {
        desk.app.state.model.simulation.retained.runs[0]
            .retention()
            .is_pinned()
    };

    let (button, toggled) = pin(&mut desk);
    assert_eq!(toggled, Some(Toggled::False));
    assert!(!pinned(&desk));
    desk.click(button);
    assert!(pinned(&desk), "the pin keeps the run");
    let (button, toggled) = pin(&mut desk);
    assert_eq!(toggled, Some(Toggled::True));
    desk.click(button);
    assert!(!pinned(&desk), "pressed again, the pin lets the run go");
}
