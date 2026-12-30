//! Two windows in one live session: what the host draws the guest sees, what
//! the guest draws the host has, and nothing that anyone drew is lost without
//! a word.

use std::time::{Duration, Instant};

use rspice_app_cloud::services::live_sessions::Choices;
use rspice_app_cloud::workbench::live_session::together::Together;
use rspice_app_design::schematic::view::part_on_canvas;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::HardcopyWorkflow;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::publish::{
    active_retained_source_selection, apply_open_resolved, current_metadata, current_plan,
};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::ResolvedHardcopyDocument;
use rspice_app_project::workbench::workflows::project_workflow::NewProjectParams;
use rspice_app_runs::workbench::preflight;
use rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination;
use rspice_app_state::state::{
    AnalysisResult, AnalysisType, ComponentType, Point, RetainedTrace, SimulationRun,
    SimulationRunLifecycle, SimulationRunProvenance,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::feature::CloudSessionPort;
use rspice_app_workbench::workbench::framework::requests::LiveSheetAction;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
#[cfg(not(target_arch = "wasm32"))]
use rspice_hardcopy::render::HardcopyRenderer;
#[cfg(not(target_arch = "wasm32"))]
use rspice_hardcopy_contract::OutputFormat;
use rspice_simulation_contract::run_setup::TestSetup;

#[cfg(not(target_arch = "wasm32"))]
use crate::feature_tests::hardcopy::{hardcopy_parts, resolve_retained_hardcopy_source};
use crate::workbench::RSpiceApp;

const LOOK: Choices = Choices {
    host_lets_in: false,
    guests_edit: false,
    guests_keep_copy: false,
};
const EDIT: Choices = Choices {
    guests_edit: true,
    ..LOOK
};

/// The windows of Ada, who hosts, and of Max.
struct Room {
    ada: RSpiceApp,
    max: RSpiceApp,
    together: Together,
}

fn parts(app: &RSpiceApp) -> Vec<ComponentType> {
    let mut parts: Vec<_> = (app.state.model.schematic.document().components.iter())
        .map(|part| (part.id, part.kind))
        .collect();
    parts.sort_by_key(|(id, _)| *id);
    parts.into_iter().map(|(_, kind)| kind).collect()
}

fn draw(app: &mut RSpiceApp, kind: ComponentType, x: i32) {
    let model = &mut app.state.model;
    model.schematic.begin_operation("place a part");
    model.schematic.add_component(kind, Point::new(x, 4));
    model.schematic.end_operation();
    app.state.sync_active_schematic_to_workspace();
}

fn sheet(app: &RSpiceApp) -> String {
    let content = &app.state.model.workspace.content;
    content.active_schematic_reference().key()
}

fn new_project(app: &mut RSpiceApp, name: &str) {
    let params = NewProjectParams {
        name: name.to_owned(),
        ..NewProjectParams::default()
    };
    app.state.create_new_project_with(&params).unwrap();
}

impl Room {
    /// Max has a project of Ada's open, with a resistor on its sheet.
    fn open(choices: Choices) -> Self {
        let mut ada = RSpiceApp::test_instance();
        new_project(&mut ada, "Filter");
        draw(&mut ada, ComponentType::Resistor, 2);
        let room = Self::share(ada, choices);
        assert_eq!(parts(&room.max), [ComponentType::Resistor]);
        room
    }

    fn share(mut ada: RSpiceApp, choices: Choices) -> Self {
        let mut max = RSpiceApp::test_instance();
        max.state
            .close_project_discard(ProjectCloseDestination::EmptyWorkbench);
        let project = ada.state.model.workspace.content.project.id();
        let together = Together::begin(&mut ada.cloud.live, &mut max.cloud.live, project, choices);
        max.close_for_hosts_project();
        let mut room = Self { ada, max, together };
        room.until("Max has the project open", |room| {
            room.max.state.model.safe_mode.hosts_project()
        });
        room
    }

    fn frame(&mut self) {
        self.ada.pump_live_session();
        self.max.pump_live_session();
        self.together
            .carry(&self.ada.cloud.live, &self.max.cloud.live);
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let began = Instant::now();
        while !done(self) {
            assert!(began.elapsed() < Duration::from_secs(20), "never: {what}");
            self.frame();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Long enough for everything that changed to reach the other window.
    fn settle(&mut self) {
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(1500) {
            self.frame();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn max_edits(&mut self) -> String {
        let sheet = sheet(&self.max);
        let request = LiveSheetAction::Edit(sheet.clone());
        self.max.state.workbench.outbox.push(request);
        self.until("Max may edit", |room| {
            !room.max.state.model.schematic.session.read_only
                && room.ada.state.model.schematic.session.read_only
        });
        sheet
    }
}

#[test]
fn a_guests_strokes_reach_the_host_as_steps_that_undo_takes_back() {
    let mut room = Room::open(EDIT);
    assert!(room.max.state.model.schematic.session.read_only);
    draw(&mut room.ada, ComponentType::Capacitor, 8);
    room.until("Max sees the capacitor", |room| parts(&room.max).len() == 2);

    let sheet = room.max_edits();
    draw(&mut room.max, ComponentType::Inductor, 14);
    // Something else of the project changes while Max edits.
    let project = &mut room.ada.state.model.workspace.content.project;
    project.description = "A filter".to_owned();
    room.until("Ada has the inductor, and Max the description", |room| {
        let project = &room.max.state.model.workspace.content.project;
        parts(&room.ada).len() == 3 && project.description == "A filter"
    });
    assert!(!room.max.state.model.live.unsent);
    // What Max sees did not jump back, and Undo still knows the step.
    assert_eq!(parts(&room.max).len(), 3);
    assert!(room.max.state.model.schematic.undo());
    room.max.state.sync_active_schematic_to_workspace();
    assert_eq!(parts(&room.max).len(), 2);
    assert!(room.max.state.model.schematic.redo());
    room.max.state.sync_active_schematic_to_workspace();

    let done = LiveSheetAction::Done(sheet);
    room.max.state.workbench.outbox.push(done);
    room.until("Ada edits again", |room| {
        !room.ada.state.model.schematic.session.read_only
            && room.max.state.model.schematic.session.read_only
    });
    room.settle();
    assert_eq!(parts(&room.ada).len(), 3);
    assert_eq!(parts(&room.max).len(), 3);
    assert!(room.ada.state.model.schematic.undo());
    room.ada.state.sync_active_schematic_to_workspace();
    let left = parts(&room.ada).len();
    assert!(left < 3, "Undo takes back what Max drew");
    room.until("Max sees what Ada undid", |room| {
        parts(&room.max).len() == left
    });
}

#[test]
fn what_never_reached_the_host_goes_to_the_clipboard_with_a_word() {
    let mut room = Room::open(EDIT);
    let sheet = room.max_edits();
    let (ada, max) = (&room.ada.cloud.live, &room.max.cloud.live);
    room.together.disconnect(ada, max);
    draw(&mut room.max, ComponentType::Inductor, 14);
    let take_over = LiveSheetAction::TakeOver(sheet);
    room.ada.state.workbench.outbox.push(take_over);
    for _ in 0..40 {
        room.max.pump_live_session();
        room.ada.pump_live_session();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(room.max.state.model.live.unsent);
    assert!(!room.ada.state.model.schematic.session.read_only);
    draw(&mut room.ada, ComponentType::Capacitor, 8);

    let (ada, max) = (&room.ada.cloud.live, &room.max.cloud.live);
    room.together.connect(ada, max);
    room.until("Max sees what Ada drew", |room| {
        parts(&room.max) == [ComponentType::Resistor, ComponentType::Capacitor]
    });
    let clipboard = &room.max.state.design.schematic_clipboard;
    let kept: Vec<_> = (clipboard.components.iter())
        .map(|part| part.kind)
        .collect();
    assert!(kept.contains(&ComponentType::Inductor), "{kept:?}");
    assert_eq!(parts(&room.ada).len(), 2);
}

#[test]
fn a_guest_keeps_the_project_only_if_the_host_allows_it() {
    for guests_keep_copy in [true, false] {
        let mut room = Room::open(Choices {
            guests_keep_copy,
            ..LOOK
        });
        let hosts = room.ada.state.model.workspace.content.project.id();
        Together::end(&room.max.cloud.live, "Ada ended the live session.");
        room.max.pump_live_session();

        let state = &room.max.state;
        assert!(!state.model.safe_mode.hosts_project());
        assert_eq!(state.platform.project_lifecycle.is_open(), guests_keep_copy);
        if guests_keep_copy {
            assert_ne!(state.model.workspace.content.project.id(), hosts);
            assert!(!state.model.schematic.session.read_only);
            assert_eq!(parts(&room.max), [ComponentType::Resistor]);
            assert!(!room.max.state.closing_loses_nothing());
        }
    }
}

fn finished_run(number: u64, samples: &[f64]) -> SimulationRun {
    let times = vec![0.0, 1.0, 2.0];
    let trace = RetainedTrace::new("V(out)", times, samples.to_vec(), "#00aaff");
    let mut run = SimulationRun::new(number);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![trace]),
    );
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.lifecycle = SimulationRunLifecycle::Completed;
    run
}

#[test]
fn a_run_of_the_host_is_a_result_of_the_guest() {
    let mut room = Room::open(LOOK);
    let samples = [0.0, 0.5, 1.0];
    let mut run = finished_run(1, &samples);
    let id = run.run_id;
    let model = &mut room.ada.state.model;
    let test = model.sim_setup.stable_analysis_plan().unwrap().id();
    let payloads = &model.workspace.content.simulation_plan_payloads;
    let setup = TestSetup::of(&model.sim_setup, payloads, test).unwrap();
    let design = model.test_design_digest();
    run.setup = Some(setup.kept(design, Vec::new(), Vec::new()).unwrap());
    let simulation = &mut model.simulation;
    simulation.retained.runs = vec![run].into();
    simulation.retained.next_run_id = 2;

    room.until("Max has the run", |room| {
        !room.max.state.model.simulation.retained.runs.is_empty()
    });
    let run = &room.max.state.model.simulation.retained.runs[0];
    assert_eq!(run.run_id, id);
    let trace = &run.analyses[0].waveforms[0];
    let received: Vec<_> = (0..3).filter_map(|at| trace.sample(at)).collect();
    assert_eq!(received, samples);

    // Whether it still is what a run would compute now, Ada's app says.
    let says = |current: bool| {
        move |room: &Room| room.max.state.model.live.hosts_results.get(&id) == Some(&Some(current))
    };
    room.ada.state.model.refresh_kept_setups();
    room.until("Max knows that the result is current", says(true));
    draw(&mut room.ada, ComponentType::Capacitor, 6);
    room.ada.state.model.refresh_kept_setups();
    room.until("Max knows that the result is old", says(false));

    // The next run shows at once.
    let next = finished_run(2, &[1.0, 0.5, 0.0]);
    let id = next.run_id;
    let simulation = &mut room.ada.state.model.simulation;
    simulation.put_runs_back(vec![next], Vec::new());
    room.until("Max sees the next run", |room| {
        let shown = room.max.state.model.simulation.active_run();
        shown.is_some_and(|run| run.run_id == id)
    });
}

#[test]
fn the_guest_hears_why_a_run_did_not_start() {
    let mut room = Room::open(LOOK);
    let ada = &mut room.ada;
    ada.state.runs.preflight.request_run_and_queue();
    ada.pump_live_session();
    while ada.state.runs.preflight.take_run_and_queue_request() {
        preflight::start(&mut ada.state, &mut ada.simulation_controller, true);
        ada.settle_preflight();
    }
    let said = |room: &Room| {
        let log = &room.max.state.model.log_buffer;
        log.entries()
            .map(|entry| entry.message.clone())
            .find(|message| message.contains("no ground reference"))
    };
    room.until("Max is told", |room| said(room).is_some());
}

#[test]
fn the_host_is_asked_before_the_shared_project_goes() {
    let mut room = Room::open(LOOK);
    room.settle();
    let shared = room.ada.state.model.workspace.content.project.id();

    room.ada.state.request_close_project();
    assert!(room.ada.state.shell.leaves_live_session.is_some());
    room.ada.answer_leave_live_session(false);
    room.settle();
    let state = &room.ada.state;
    assert!(state.shell.leaves_live_session.is_none());
    assert_eq!(state.model.workspace.content.project.id(), shared);
    assert!(state.model.live.hosting, "the session goes on");

    // Another project in its place, whichever way it got there, never goes
    // out.
    new_project(&mut room.ada, "Secret");
    room.settle();
    assert!(!room.ada.state.model.live.hosting);
    let project = &room.max.state.model.workspace.content.project;
    assert_eq!(project.id(), shared);
    assert_eq!(project.name(), "Filter");
    assert_eq!(parts(&room.max), [ComponentType::Resistor]);
}

/// The middle of what `app` shows of its drawing.
fn middle(app: &RSpiceApp) -> [f32; 2] {
    let size = app.state.design.canvas_size.unwrap();
    let [x, y, _, _] = part_on_canvas(&app.state.model, size);
    [x, y].map(f32::round)
}

#[test]
fn a_follower_sees_what_the_other_looks_at_until_a_step_of_their_own() {
    let mut room = Room::open(EDIT);
    let ctx = egui::Context::default();
    for app in [&mut room.ada, &mut room.max] {
        app.state.workbench.activate(Workspace::Design);
        app.state.design.canvas_size = Some((800.0, 600.0));
    }
    let step = |room: &mut Room| {
        for _ in 0..40 {
            room.ada.meet_live_session(&ctx);
            room.max.meet_live_session(&ctx);
            (room.together).carry(&room.ada.cloud.live, &room.max.cloud.live);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    room.together.follow(&mut room.max.cloud.live);
    step(&mut room);

    room.ada.state.model.schematic.session.editor.pan = (-900.0, 340.0);
    step(&mut room);
    assert!(room.max.cloud.live.follows());
    assert_eq!(middle(&room.max), middle(&room.ada));

    // What Ada draws arrives, and is no step of Max's.
    draw(&mut room.ada, ComponentType::Capacitor, 8);
    step(&mut room);
    assert_eq!(parts(&room.max).len(), 2);
    assert!(room.max.cloud.live.follows());

    room.max.state.model.schematic.session.editor.pan.0 += 200.0;
    step(&mut room);
    assert!(!room.max.cloud.live.follows());
    assert_ne!(middle(&room.max), middle(&room.ada), "Max stays there");
}

/// The page that an export or a print of the sheet in front of `app` makes.
#[cfg(not(target_arch = "wasm32"))]
fn exported(app: &mut RSpiceApp) -> (ResolvedHardcopyDocument, String) {
    let front = app.state.model.workspace.content.active_view.clone();
    let documents = &mut app.state.workbench.documents;
    documents.activate(WorkspaceDocumentId::CellView(front));
    let (source, scope) = active_retained_source_selection(&hardcopy_parts(app)).unwrap();
    let page = resolve_retained_hardcopy_source(&app.state, &source, scope).unwrap();
    let mut parts = hardcopy_parts(app);
    apply_open_resolved(&mut parts, HardcopyWorkflow::Export, page.clone()).unwrap();
    app.state.hardcopy.hardcopy.format = OutputFormat::SvgVector;
    app.state.hardcopy.hardcopy.refresh_preview();
    let parts = hardcopy_parts(app);
    let plan = current_plan(&parts, &page).unwrap();
    let metadata = current_metadata(&parts).unwrap();
    let file = HardcopyRenderer::render_resolved(&plan, &page, metadata).unwrap();
    let svg = String::from_utf8(file.parts()[0].bytes().to_vec()).unwrap();
    (page, svg)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nothing_of_the_others_gets_into_an_export() {
    let mut room = Room::open(EDIT);
    let (page, _) = exported(&mut room.ada);

    let max = &mut room.max.state;
    max.workbench.activate(Workspace::Design);
    let part = max.model.schematic.document().components[0].id;
    let selection = &mut max.model.schematic.session.editor.selection;
    selection.components.insert(part);
    max.design.canvas_hover = Some((6.0, 6.0));
    let drawing = sheet(&room.ada);
    let front = room.ada.state.model.active_sheet_id();
    room.until("Ada's sheet shows Max", |room| {
        let others = room.ada.cloud.others_on(&drawing, front);
        let max = others.iter().find(|person| person.name == "Max");
        max.is_some_and(|max| max.selected == [part] && max.pointer.is_some())
    });

    let (with_max, svg) = exported(&mut room.ada);
    assert_eq!(with_max, page);
    assert!(!svg.contains("Max"));
}
