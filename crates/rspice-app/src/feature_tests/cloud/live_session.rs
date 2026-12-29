//! Two windows in one live session: both draw on one sheet at the same time,
//! and nothing that anyone drew is lost without a word.

mod pages;
mod window;

use std::time::{Duration, Instant};

use rspice_app_cloud::services::live_sessions::Choices;
use rspice_app_cloud::workbench::live_session::together::Together;
use rspice_app_design::schematic::view::part_on_canvas;
use rspice_app_design::workbench::design::commands::DesignCommand;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::HardcopyWorkflow;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::publish::{
    active_retained_source_selection, apply_open_resolved, current_metadata, current_plan,
};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::ResolvedHardcopyDocument;
use rspice_app_project::workbench::project::ProjectFeature;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_project::workbench::workflows::project_workflow::NewProjectParams;
use rspice_app_runs::workbench::preflight;
use rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination;
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
use rspice_app_state::state::{
    AnalysisResult, AnalysisType, Cell, CellViewRef, ComponentType, Point, RetainedTrace,
    SchematicState, SimulationPage, SimulationRun, SimulationRunLifecycle, SimulationRunProvenance,
    VerificationPage, View, ViewType,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::framework::feature::CloudSessionPort;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
#[cfg(not(target_arch = "wasm32"))]
use rspice_hardcopy::render::{HardcopyRenderer, JobLimits};
#[cfg(not(target_arch = "wasm32"))]
use rspice_hardcopy_contract::OutputFormat;
use rspice_simulation_contract::run_setup::TestSetup;

use super::super::project::with_cx;
#[cfg(not(target_arch = "wasm32"))]
use crate::feature_tests::hardcopy::{hardcopy_parts, resolve_retained_hardcopy_source};
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;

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

/// Draw as one step, as a gesture on the canvas does.
fn step(app: &mut RSpiceApp, work: impl FnOnce(&mut SchematicState)) {
    let schematic = &mut app.state.model.schematic;
    schematic.begin_operation("edit");
    work(schematic);
    schematic.end_operation();
    app.state.sync_active_schematic_to_workspace();
}

fn undo(app: &mut RSpiceApp) {
    assert!(app.state.model.schematic.undo());
    app.state.sync_active_schematic_to_workspace();
}

/// The part of `kind` on the sheet in front: its id, name, value and place.
fn part(app: &RSpiceApp, kind: ComponentType) -> Option<(u64, String, String, Point)> {
    let parts = &app.state.model.schematic.document().components;
    let part = parts.iter().find(|part| part.kind == kind)?;
    Some((part.id, part.name.clone(), part.value.clone(), part.pos))
}

fn give_value(app: &mut RSpiceApp, id: u64, value: &str) {
    step(app, |schematic| {
        let part = (schematic.document_mut_for_test().components.iter_mut())
            .find(|part| part.id == id)
            .unwrap();
        part.value = value.to_owned();
    });
}

/// What is on the sheet in front, for another window to have the same.
fn drawn(app: &RSpiceApp) -> Vec<(u64, String, String, Point)> {
    let mut parts: Vec<_> = (app.state.model.schematic.document().components.iter())
        .map(|part| (part.id, part.name.clone(), part.value.clone(), part.pos))
        .collect();
    parts.sort_by_key(|(id, ..)| *id);
    parts
}

fn said(app: &RSpiceApp) -> &str {
    let prompt = app.state.workbench.prompt.as_ref();
    prompt.map_or("", |prompt| prompt.text.as_str())
}

fn on_clipboard(app: &RSpiceApp) -> Vec<ComponentType> {
    let clipboard = &app.state.design.schematic_clipboard;
    clipboard.components.iter().map(|part| part.kind).collect()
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
        // What Max may do there, the window knows a frame later.
        room.frame();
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

    /// Both windows show the same sheet, and nothing waits for the other.
    fn agree(&mut self) {
        self.settle();
        assert_eq!(drawn(&self.ada), drawn(&self.max));
        assert!(!self.max.state.model.live.unsent);
    }
}

#[test]
fn both_draw_on_one_sheet_and_each_undoes_their_own() {
    use ComponentType::{Capacitor, Inductor, Resistor};

    let mut room = Room::open(EDIT);
    assert!(!room.ada.state.model.schematic.session.read_only);
    assert!(!room.max.state.model.schematic.session.read_only);
    // Neither knows yet of what the other draws.
    draw(&mut room.ada, Capacitor, 8);
    draw(&mut room.max, Inductor, 14);
    // Something else of the project changes at the same time.
    let project = &mut room.ada.state.model.workspace.content.project;
    project.description = "A filter".to_owned();
    room.until("both have both", |room| {
        let project = &room.max.state.model.workspace.content.project;
        parts(&room.ada).len() == 3
            && parts(&room.max).len() == 3
            && project.description == "A filter"
    });
    room.agree();

    undo(&mut room.max);
    assert_eq!(parts(&room.max), [Resistor, Capacitor]);
    room.agree();
    undo(&mut room.ada);
    assert_eq!(parts(&room.ada), [Resistor]);
    room.agree();
    assert!(room.max.state.model.schematic.redo());
    room.max.state.sync_active_schematic_to_workspace();
    room.agree();
    assert_eq!(parts(&room.ada), [Resistor, Inductor]);
}

#[test]
fn what_both_take_has_whoever_was_first() {
    let mut room = Room::open(EDIT);
    let (id, name, ..) = part(&room.max, ComponentType::Resistor).unwrap();
    give_value(&mut room.ada, id, "2k");
    give_value(&mut room.max, id, "3k");
    room.agree();
    let value = |app: &RSpiceApp| part(app, ComponentType::Resistor).unwrap().2;
    assert_eq!(value(&room.max), "2k");
    let says = format!("Ada changed {name} first, so your change was taken back.");
    assert_eq!(said(&room.max), says);

    // Afterwards each goes on from what the other did.
    give_value(&mut room.max, id, "4k");
    room.agree();
    assert_eq!(value(&room.ada), "4k");
    step(&mut room.ada, |schematic| {
        schematic.session.editor.selection.components = [id].into_iter().collect();
        schematic.delete_selection();
    });
    give_value(&mut room.max, id, "5k");
    room.agree();
    assert_eq!(part(&room.max, ComponentType::Resistor), None);
    let says = format!("Ada removed {name} first, so your change was taken back.");
    assert_eq!(said(&room.max), says);

    // New parts of the same kind get a name each.
    draw(&mut room.ada, ComponentType::Resistor, 20);
    draw(&mut room.max, ComponentType::Resistor, 26);
    room.agree();
    let mut names: Vec<_> = drawn(&room.ada).into_iter().map(|part| part.1).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 2, "{names:?}");
}

#[test]
fn a_guest_draws_while_the_host_drags_another_part() {
    let mut room = Room::open(EDIT);
    draw(&mut room.ada, ComponentType::Capacitor, 8);
    room.agree();
    let (id, name, _, from) = part(&room.ada, ComponentType::Resistor).unwrap();
    let select = |app: &mut RSpiceApp| {
        let selection = &mut app.state.model.schematic.session.editor.selection;
        selection.components = [id].into_iter().collect();
    };

    select(&mut room.ada);
    room.ada.state.model.schematic.begin_operation("move");
    room.ada
        .state
        .model
        .schematic
        .move_selection(Point::new(0, 3));
    draw(&mut room.max, ComponentType::Inductor, 14);
    room.settle();
    // Nothing moves under the host's hands, and the guest sees no half move.
    assert_eq!(parts(&room.ada).len(), 2);
    assert_eq!(part(&room.max, ComponentType::Resistor).unwrap().3, from);
    // The guest's sheet shows what the host has in hand.
    let drawing = room.max.state.model.drawing_in_front().unwrap();
    let front = room.max.state.model.active_sheet_id();
    let others = room.max.cloud.others_on(&drawing, front);
    assert_eq!(others[0].holds, [id]);
    // What the host holds the guest cannot take, and everything else they can.
    select(&mut room.max);
    let refused = room.max.state.model.refused_for_somebody_else();
    assert_eq!(refused, Some(format!("Ada is changing {name}.")));
    assert!(room.max.state.model.schematic_edit_read_only());
    for (key, enabled) in [
        (ids::DELETE, false),
        (DesignCommand::MoveSelection.key(), false),
        (DesignCommand::PlaceWire.key(), true),
        (DesignCommand::PlaceResistor.key(), true),
    ] {
        assert_eq!(room.max.command_key_enabled(key), enabled, "{key:?}");
    }
    room.max.execute_command_key(ids::DELETE);
    assert_eq!(said(&room.max), format!("Ada is changing {name}."));
    assert_eq!(parts(&room.max).len(), 3);
    room.max.execute_command_key(ids::UNDO);
    assert_eq!(parts(&room.max).len(), 2);
    room.max.execute_command_key(ids::REDO);
    assert_eq!(parts(&room.max).len(), 3);
    let editor = &mut room.max.state.model.schematic.session.editor;
    editor.selection = Default::default();
    assert!(!room.max.state.model.schematic_edit_read_only());

    room.ada
        .state
        .model
        .schematic
        .move_selection(Point::new(0, 2));
    room.ada.state.model.schematic.end_operation();
    room.agree();
    assert_eq!(parts(&room.ada).len(), 3);
    let there = Point::new(from.x, from.y + 5);
    assert_eq!(part(&room.max, ComponentType::Resistor).unwrap().3, there);
    select(&mut room.max);
    assert_eq!(room.max.state.model.refused_for_somebody_else(), None);
    // The host takes back the move, and not what the guest drew meanwhile.
    undo(&mut room.ada);
    room.agree();
    assert_eq!(parts(&room.ada).len(), 3);
    assert_eq!(part(&room.max, ComponentType::Resistor).unwrap().3, from);
}

#[test]
fn what_was_drawn_without_a_connection_arrives_once_or_goes_to_the_clipboard() {
    use ComponentType::{Capacitor, Inductor};

    let mut room = Room::open(EDIT);
    // Of two steps one is on its way when the connection breaks.
    draw(&mut room.max, Inductor, 14);
    room.max.pump_live_session();
    let (ada, max) = (&room.ada.cloud.live, &room.max.cloud.live);
    room.together.disconnect(ada, max);
    draw(&mut room.max, Inductor, 20);
    draw(&mut room.ada, Capacitor, 8);
    room.max.pump_live_session();
    room.ada.pump_live_session();
    assert!(room.max.state.model.live.unsent);
    let (ada, max) = (&room.ada.cloud.live, &room.max.cloud.live);
    room.together.connect(ada, max);
    room.agree();
    assert_eq!(parts(&room.ada).len(), 4);

    let (ada, max) = (&room.ada.cloud.live, &room.max.cloud.live);
    room.together.disconnect(ada, max);
    draw(&mut room.max, Inductor, 26);
    room.max.pump_live_session();
    Together::end(&room.max.cloud.live, "Ada ended the live session.");
    room.max.pump_live_session();
    assert_eq!(on_clipboard(&room.max), [Inductor]);
    assert!(!room.max.state.platform.project_lifecycle.is_open());
}

#[test]
fn a_sheet_that_the_host_removes_leaves_what_the_guest_drew_on_the_clipboard() {
    let mut ada = RSpiceApp::test_instance();
    new_project(&mut ada, "Filter");
    let model = &mut ada.state.model;
    let library = model.workspace.content.active_schematic_reference().library;
    let second = CellViewRef::new(library.as_str(), "second", "schematic");
    let mut cell = Cell::new("second");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    let libraries = &mut model.library_manager;
    libraries.get_library_mut(&library).unwrap().add_cell(cell);
    (model.workspace).insert_schematic_editor(second.key(), SchematicState::default());

    let mut room = Room::share(ada, EDIT);
    let workspace = &mut room.max.state.model.workspace;
    workspace.open_view(second.clone(), ViewType::Schematic);
    room.max.state.restore_active_schematic_from_workspace();
    room.settle();
    draw(&mut room.max, ComponentType::Inductor, 14);
    // The host removes the sheet before the stroke arrives.
    room.ada.state.project.pending_delete_cell = Some((library, "second".to_owned()));
    with_cx(
        &mut room.ada,
        ProjectFeature::process_pending_library_deletions,
    );
    room.ada.after_contribution();
    let there = &room.ada.state.model.workspace.content.schematic_buffers;
    assert!(!there.contains_key(&second.key()));
    room.settle();
    assert_eq!(on_clipboard(&room.max), [ComponentType::Inductor]);
    let there = &room.max.state.model.workspace.content.schematic_buffers;
    assert!(!there.contains_key(&second.key()));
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
    let says = |changed: Option<&'static str>| {
        move |room: &Room| {
            let model = &room.max.state.model;
            model
                .live
                .hosts_results
                .get(&id)
                .is_some_and(Option::is_some)
                && model.changed_since_shown_run().as_deref() == changed
        }
    };
    room.ada.state.model.refresh_kept_setups();
    room.until("Max knows that the result is current", says(None));
    draw(&mut room.ada, ComponentType::Capacitor, 6);
    room.ada.state.model.refresh_kept_setups();
    room.until(
        "Max knows that the result is old",
        says(Some("The circuit has changed since Run 1.")),
    );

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

/// A page of a workspace without tabs comes with what is open on it.
#[test]
fn a_follower_sees_what_is_open_on_every_page() {
    let mut ada = RSpiceApp::test_instance();
    new_project(&mut ada, "Filter");
    let stimulus =
        |name: &str| StimulusDefinition::new(name, ComponentType::VoltageSourcePulse).unwrap();
    let library = &mut ada.state.model.workspace.content.stimulus_library;
    for name in ["clock", "reset"] {
        library.insert(stimulus(name)).unwrap();
    }
    let mut room = Room::share(ada, LOOK);
    let ctx = egui::Context::default();
    let sees = |room: &mut Room, what: &str, open: &dyn Fn(&AppState) -> bool| {
        let began = Instant::now();
        while !open(&room.max.state) {
            assert!(began.elapsed() < Duration::from_secs(20), "never: {what}");
            room.ada.meet_live_session(&ctx);
            room.max.meet_live_session(&ctx);
            (room.together).carry(&room.ada.cloud.live, &room.max.cloud.live);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(room.max.cloud.live.follows(), "after {what}");
    };
    let sees_stimulus = |room: &mut Room, name: &str| {
        room.ada.state.design.selected_stimulus_definition = Some(name.to_owned());
        sees(room, name, &|max| {
            max.workbench.workspace == Workspace::Stimulus
                && max.design.selected_stimulus_definition.as_deref() == Some(name)
        });
    };
    room.ada.state.workbench.activate(Workspace::Stimulus);
    room.together.follow(&mut room.max.cloud.live);
    sees_stimulus(&mut room, "clock");
    sees_stimulus(&mut room, "reset");
    // One that is new gets here after Ada has it open.
    let library = &mut room.ada.state.model.workspace.content.stimulus_library;
    library.insert(stimulus("ramp")).unwrap();
    sees_stimulus(&mut room, "ramp");

    let ada = &mut room.ada.state;
    ada.workbench.activate(Workspace::Simulate);
    ada.simulate.simulation_page = SimulationPage::Variables;
    sees(&mut room, "the variables", &|max| {
        max.workbench.workspace == Workspace::Simulate
            && max.simulate.simulation_page == SimulationPage::Variables
    });

    let ada = &mut room.ada.state;
    ada.workbench.activate(Workspace::Verify);
    ada.simulate.verification_page = VerificationPage::Corners;
    sees(&mut room, "the corners", &|max| {
        max.workbench.workspace == Workspace::Verify
            && max.simulate.verification_page == VerificationPage::Corners
    });

    let ada = &mut room.ada.state;
    ada.workbench.activate(Workspace::Project);
    ada.project.project_page = ProjectPage::Dependencies;
    sees(&mut room, "the dependencies", &|max| {
        max.workbench.workspace == Workspace::Project
            && max.project.project_page == ProjectPage::Dependencies
    });

    let ada = &mut room.ada.state;
    let part = (ada.model.parts_index().at(0)).map(|part| part.key.clone());
    assert!(part.is_some());
    ada.workbench.activate(Workspace::Models);
    ada.models.workspace.selected = part.clone();
    sees(&mut room, "the part", &|max| {
        max.workbench.workspace == Workspace::Models && max.models.workspace.selected == part
    });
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
    let file = HardcopyRenderer::render_resolved(&plan, &page, metadata, JobLimits::Fixed).unwrap();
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
    let drawing = room.ada.state.model.drawing_in_front().unwrap();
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
