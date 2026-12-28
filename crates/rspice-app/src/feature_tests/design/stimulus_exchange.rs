//! Stimuli carried between projects: a stimulus file exported from one and
//! imported into another, another project's stimuli copied in, and the
//! stimuli copied sources bring when they are pasted into another project;
//! and a trace a run recorded saved as a stimulus.

use std::path::PathBuf;

use super::super::replay::{PRIMARY, Replay};
use crate::workbench::RSpiceApp;
use egui::accesskit::Role;
use rspice_app_design::workbench::app::dialogs::stimulus_exchange::{Outcome, Source, Stage};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_design::workbench::state::stimulus_editor::write_field;
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::stimulus_library::definition::{
    StimulusDefinition, StimulusId, StoredDataFile,
};
use rspice_app_state::state::stimulus_library::fixtures;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::stimulus_library::exchange::{ClashChoice, StimulusExchange};

/// The RC lowpass, its drive with values of its own, in the Stimulus
/// Library.
pub(super) fn rc() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app.state.workbench.workspace = Workspace::Stimulus;
    app
}

/// The fixture stimulus `name`.
pub(super) fn fixture(name: &str) -> StimulusDefinition {
    fixtures::library()
        .by_name(name)
        .cloned()
        .expect("a fixture stimulus")
}

/// `app`'s drive following `stimulus`, which the library takes if it does
/// not hold it.
pub(super) fn follow(app: &mut RSpiceApp, stimulus: StimulusDefinition) {
    let drive = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == "VIN")
        .expect("the drive");
    stimulus
        .use_on(drive)
        .expect("the drive follows the stimulus");
    let library = &mut app.state.model.workspace.content.stimulus_library;
    if library.get(stimulus.id()).is_none() {
        library.insert(stimulus).expect("the library takes it");
    }
    app.state.sync_active_schematic_to_workspace();
}

/// The RC lowpass, its drive following the fixture stimulus `name`.
pub(super) fn rc_following(name: &str) -> RSpiceApp {
    let mut app = rc();
    follow(&mut app, fixture(name));
    app
}

/// The library's stimulus `name`, if it holds one.
pub(super) fn held(app: &RSpiceApp, name: &str) -> Option<StimulusDefinition> {
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .cloned()
}

/// The deck the run reads.
pub(super) fn run_deck(app: &RSpiceApp) -> String {
    rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &app.state.model,
    )
    .expect("the deck")
}

/// Every source line of `deck` named `name`, and the comment naming what it
/// follows.
pub(super) fn source_lines(deck: &str, name: &str) -> Vec<String> {
    let follows = format!("* {name} follows");
    let line = format!("{name} ");
    deck.lines()
        .filter(|text| text.starts_with(&line) || text.starts_with(&follows))
        .map(str::to_owned)
        .collect()
}

/// The drive's lines in `app`'s deck.
pub(super) fn drive_lines(app: &RSpiceApp) -> Vec<String> {
    let lines = source_lines(&run_deck(app), "VIN");
    assert!(!lines.is_empty(), "the deck writes the drive");
    lines
}

/// Export writes the selected stimulus to a file, and Import brings it into
/// a project that has none: a source following it there is written as the
/// source following it where it came from is, and it is a stimulus of its
/// own, with an id of its own.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_stimulus_exported_and_imported_into_an_empty_project_netlists_the_same_lines() {
    let file = unique_temp_dir("stimulus-exchange-file").join("bridge.rspicestim");
    let mut from = Replay::of(rc_following("bridge_cal_step"));
    from.app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    script_next_choice(ScriptedChoice::Chose(file.clone()));
    from.app
        .execute_command_key(DesignCommand::ExportStimuli.key());
    from.frames(Vec::new());
    assert!(file.is_file(), "Export writes the stimulus file");

    let mut into = Replay::of(rc());
    assert!(
        into.app
            .state
            .model
            .workspace
            .content
            .stimulus_library
            .is_empty()
    );
    script_next_choice(ScriptedChoice::Chose(file));
    into.app
        .execute_command_key(DesignCommand::ImportStimuli.key());
    into.frames(Vec::new());
    let brought = held(&into.app, "bridge_cal_step").expect("Import brings the stimulus");
    let original = held(&from.app, "bridge_cal_step").expect("the exported stimulus");
    assert_ne!(brought.id(), original.id(), "an imported stimulus is new");
    assert_eq!(
        into.app
            .state
            .design
            .selected_stimulus_definition
            .as_deref(),
        Some("bridge_cal_step"),
        "the library shows what came in"
    );
    follow(&mut into.app, brought);
    assert_eq!(drive_lines(&into.app), drive_lines(&from.app));
}

/// A stimulus whose name the project uses for another is asked about, and
/// each answer does what it says: Rename brings it under a free name and
/// leaves the project's own alone; Replace puts it in place of the
/// project's own, for the source that follows that one, as one step Undo
/// takes back; Skip brings nothing.
#[test]
fn a_name_in_use_offers_rename_replace_or_skip_and_each_does_what_it_says() {
    let mut incoming = fixture("bridge_cal_step").copy_as("bridge_cal_step");
    write_field(&mut incoming, "v2", "20m");
    for choice in ClashChoice::ALL {
        let mut app = rc_following("bridge_cal_step");
        let ours = held(&app, "bridge_cal_step").expect("the project's stimulus");
        let before = drive_lines(&app);
        assert!(!before.join("\n").contains("20m"), "{before:?}");

        let exchange = &mut app.state.design.stimulus_exchange;
        let source = Source::File("bench.rspicestim".to_owned());
        let brought = exchange
            .receive(
                &mut app.state.model,
                source,
                std::slice::from_ref(&incoming),
            )
            .expect("the file is read");
        assert_eq!(brought, None, "a name in use is asked about first");
        assert!(exchange.open);
        assert_eq!(exchange.stage, Stage::Clashes);
        assert_eq!(exchange.asked(), vec![0]);
        assert_eq!(exchange.arrivals[0].renamed, "bridge_cal_step_2");
        exchange.choices[0] = choice;
        let outcome = exchange
            .confirm(&mut app.state.model)
            .expect("the answer is taken");
        assert!(!app.state.design.stimulus_exchange.open);

        let library = &app.state.model.workspace.content.stimulus_library;
        match choice {
            ClashChoice::Rename => {
                assert_eq!(outcome, Outcome::Brought("bridge_cal_step_2".to_owned()));
                assert_eq!(library.len(), 2);
                let renamed = held(&app, "bridge_cal_step_2").expect("the renamed stimulus");
                assert_ne!(renamed.id(), ours.id());
                assert_eq!(held(&app, "bridge_cal_step"), Some(ours.clone()));
                assert_eq!(drive_lines(&app), before, "the project's own is unchanged");
            }
            ClashChoice::Replace => {
                assert_eq!(outcome, Outcome::Brought("bridge_cal_step".to_owned()));
                assert_eq!(library.len(), 1);
                let replaced = held(&app, "bridge_cal_step").expect("the replaced stimulus");
                assert_eq!(
                    replaced.id(),
                    ours.id(),
                    "a replacement keeps the id followed"
                );
                let after = drive_lines(&app);
                assert!(after.join("\n").contains("20m"), "{after:?}");
                app.state.workbench.workspace = Workspace::Stimulus;
                app.execute_command_key(ids::UNDO);
                assert_eq!(held(&app, "bridge_cal_step"), Some(ours.clone()));
                assert_eq!(
                    drive_lines(&app),
                    before,
                    "one Undo takes the replacement back"
                );
            }
            ClashChoice::Skip => {
                assert_eq!(outcome, Outcome::Nothing);
                assert_eq!(library.len(), 1);
                assert_eq!(held(&app, "bridge_cal_step"), Some(ours.clone()));
                assert_eq!(drive_lines(&app), before);
            }
        }
    }
}

/// An import that asks lists every stimulus the file holds, those whose
/// names are free and those already here as well, with what this project
/// holds of each name, and the footer counts what the actions come to. A
/// row's Action select, opened and picked from, is what the import does.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_import_that_asks_lists_every_stimulus_and_counts_what_each_does() {
    let mut app = rc_following("bridge_cal_step");
    let ours = held(&app, "bridge_cal_step").expect("the project's stimulus");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(fixture("vdd_operate"))
        .expect("a second stimulus");
    let mut changed = fixture("bridge_cal_step").copy_as("bridge_cal_step");
    write_field(&mut changed, "v2", "20m");
    let file = stimulus_file(vec![changed, fixture("vdd_operate"), fixture("vref_mid")]);
    let mut replay = Replay::of(app);
    import(&mut replay, file);
    assert!(replay.app.state.design.stimulus_exchange.open, "asked");

    // A row names its cells; a label's words are its value.
    let shown = |replay: &mut Replay| {
        replay
            .frames(Vec::new())
            .into_iter()
            .filter_map(|control| match control.role {
                Role::Row => Some(control.label),
                Role::Label => Some(control.value),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let rows = shown(&mut replay);
    for (name, here, action) in [
        (
            "bridge_cal_step",
            "a different Pulse, used by 1 source",
            "Import as bridge_cal_step_2",
        ),
        ("vdd_operate", "identical", "Skip, already here"),
        ("vref_mid", "\u{2014}", "Import"),
    ] {
        assert!(
            rows.iter()
                .any(|row| row.starts_with(&format!("Stimulus: {name},"))
                    && row.contains(&format!("In this project: {here},"))
                    && row.ends_with(&format!("Action: {action}"))),
            "{name}'s row: {rows:?}"
        );
    }
    assert!(
        rows.iter().any(|label| label == "2 to import, 1 skipped"),
        "{rows:?}"
    );

    replay.click("Edit Action: Import as bridge_cal_step_2", Role::Button);
    replay.click("Replace bridge_cal_step", Role::Button);
    let rows = shown(&mut replay);
    assert!(
        rows.iter()
            .any(|label| label == "1 to import, 1 to replace, 1 skipped"),
        "{rows:?}"
    );
    press_button(&mut replay, "Import");

    assert!(!replay.app.state.design.stimulus_exchange.open);
    let replaced = held(&replay.app, "bridge_cal_step").expect("the replaced stimulus");
    assert_eq!(
        replaced.id(),
        ours.id(),
        "a replacement keeps the id followed"
    );
    let after = drive_lines(&replay.app);
    assert!(after.join("\n").contains("20m"), "{after:?}");
    assert!(
        held(&replay.app, "vref_mid").is_some(),
        "a free name comes in"
    );
    assert_eq!(held(&replay.app, "bridge_cal_step_2"), None);
    assert_eq!(
        replay
            .app
            .state
            .model
            .workspace
            .content
            .stimulus_library
            .len(),
        3
    );
}

/// The RC lowpass with `vin_chirp`, a 1 kHz sine, in the library and the
/// open test driving VIN with it; with the chirp.
fn rc_choosing_a_chirp() -> (RSpiceApp, StimulusDefinition) {
    let mut app = rc();
    let mut chirp =
        StimulusDefinition::new("vin_chirp", ComponentType::VoltageSourceSin).expect("a stimulus");
    chirp.params = "vo=0 va=1 freq=1k".to_owned();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(chirp.clone())
        .expect("the library takes it");
    let vin = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "VIN")
        .expect("the drive")
        .id;
    app.state
        .model
        .choose_test_stimulus(vin, chirp.id())
        .expect("the test chooses the chirp");
    (app, chirp)
}

/// The stimuli the open test chooses, in its order.
fn chosen(app: &RSpiceApp) -> Vec<StimulusId> {
    app.state
        .model
        .open_test_choices()
        .iter()
        .map(|choice| choice.stimulus)
        .collect()
}

/// A stimulus a test chooses counts as used when an import meets it by
/// name, and no answer leaves the test without it: Replace puts what came in
/// in its place, so the test drives VIN with that and Undo gives the
/// project's own back under the same choice; Rename and Skip leave the
/// choice on the project's own. A replacement driving a current is refused
/// for the source the test drives.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_import_keeps_a_tests_choice_of_the_stimulus_it_meets() {
    for choice in ClashChoice::ALL {
        let (app, ours) = rc_choosing_a_chirp();
        let before = drive_lines(&app);
        assert!(before.join("\n").contains("1k"), "{before:?}");
        let mut incoming = ours.copy_as("vin_chirp");
        incoming.params = "vo=0 va=1 freq=2k".to_owned();
        let mut replay = Replay::of(app);
        import(&mut replay, stimulus_file(vec![incoming]));
        assert!(
            replay.frames(Vec::new()).iter().any(|control| control
                .label
                .contains("a different Sinusoidal, used by 1 source")),
            "the test's choice is a use the row names"
        );
        let app = &mut replay.app;
        let exchange = &mut app.state.design.stimulus_exchange;
        assert_eq!(exchange.stage, Stage::Clashes);
        exchange.choices[0] = choice;
        exchange
            .confirm(&mut app.state.model)
            .expect("the answer is taken");
        assert_eq!(chosen(app), vec![ours.id()], "{choice:?} keeps the choice");
        match choice {
            ClashChoice::Replace => {
                let replaced = held(app, "vin_chirp").expect("the replacement");
                assert_eq!(replaced.params, "vo=0 va=1 freq=2k");
                let after = drive_lines(app);
                assert!(after.join("\n").contains("2k"), "{after:?}");
                app.state.workbench.workspace = Workspace::Stimulus;
                app.execute_command_key(ids::UNDO);
                assert_eq!(held(app, "vin_chirp"), Some(ours.clone()));
                assert_eq!(chosen(app), vec![ours.id()], "Undo keeps the choice");
                assert_eq!(drive_lines(app), before);
            }
            ClashChoice::Rename | ClashChoice::Skip => {
                assert_eq!(held(app, "vin_chirp"), Some(ours.clone()));
                assert_eq!(drive_lines(app), before);
            }
        }
    }

    let (mut app, ours) = rc_choosing_a_chirp();
    let mut current =
        StimulusDefinition::new("vin_chirp", ComponentType::CurrentSourceSin).expect("a stimulus");
    current.params = "io=0 ia=1m freq=2k".to_owned();
    let exchange = &mut app.state.design.stimulus_exchange;
    exchange
        .receive(
            &mut app.state.model,
            Source::File("bench.rspicestim".to_owned()),
            &[current],
        )
        .expect("the file is read");
    exchange.choices[0] = ClashChoice::Replace;
    let refusal = exchange
        .confirm(&mut app.state.model)
        .expect_err("the test drives a voltage source with it");
    assert!(
        refusal.contains("1 source uses it") && refusal.contains("Rename it instead"),
        "{refusal}"
    );
    assert_eq!(held(&app, "vin_chirp"), Some(ours.clone()));
    assert_eq!(chosen(&app), vec![ours.id()]);
}

/// A project opened read-only takes no stimuli in, and the commands that
/// bring them say why.
#[test]
fn a_read_only_project_refuses_an_import() {
    let mut app = rc();
    app.state.model.safe_mode.active = true;
    app.state.model.safe_mode.applied.open_project_read_only = true;
    let refused = app.state.design.stimulus_exchange.receive(
        &mut app.state.model,
        Source::File("bench.rspicestim".to_owned()),
        &[fixture("bridge_cal_step")],
    );
    assert!(refused.is_err(), "{refused:?}");
    assert!(
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .is_empty()
    );
}

/// Copy, a new project, Paste: the pasted drive follows a stimulus of the new
/// project, under a new id, and is written as the copied drive was.
#[test]
fn a_follower_pasted_into_another_project_brings_its_stimulus_under_a_new_id() {
    use rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste;

    let mut app = rc_following("bridge_cal_step");
    let copied = held(&app, "bridge_cal_step").expect("the stimulus");
    let before = drive_lines(&app);
    app.state.workbench.workspace = Workspace::Design;
    app.execute_command_key(ids::SELECT_ALL);
    app.execute_command_key(ids::COPY);

    app.state.create_new_project();
    app.state.workbench.workspace = Workspace::Design;
    assert!(
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .is_empty()
    );
    crate::workbench::commands::tests::paste_by_key(&mut app);
    assert!(place_floating_paste(
        &mut app.state.design.floating_paste,
        &mut app.state.model,
        &mut app.state.workbench,
    ));

    let brought = held(&app, "bridge_cal_step").expect("the paste brings the stimulus");
    assert_ne!(brought.id(), copied.id(), "the stimulus brought is new");
    let drive = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.follows.is_some())
        .cloned()
        .expect("the pasted drive");
    assert_eq!(drive.follows, Some(brought.id()));
    // The paste names its parts afresh; what the drive is written as is not.
    let written: Vec<String> = before
        .iter()
        .map(|line| line.replacen("VIN", &drive.name, 1))
        .collect();
    assert_eq!(source_lines(&run_deck(&app), &drive.name), written);
}

/// A follower pasted in the project it was copied from follows what it
/// followed, and the library is as it was.
#[test]
fn a_follower_pasted_in_its_own_project_keeps_its_link() {
    use rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste;

    let mut app = rc_following("bridge_cal_step");
    let followed = held(&app, "bridge_cal_step").expect("the stimulus");
    let library = app.state.model.workspace.content.stimulus_library.clone();
    app.state.workbench.workspace = Workspace::Design;
    let drive = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "VIN")
        .map(|component| component.id)
        .expect("the drive");
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(drive);
    app.execute_command_key(ids::COPY);
    crate::workbench::commands::tests::paste_by_key(&mut app);
    assert!(place_floating_paste(
        &mut app.state.design.floating_paste,
        &mut app.state.model,
        &mut app.state.workbench,
    ));

    let followers: Vec<_> = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| component.follows == Some(followed.id()))
        .map(|component| component.name.clone())
        .collect();
    assert_eq!(followers.len(), 2, "{followers:?}");
    assert_eq!(app.state.model.workspace.content.stimulus_library, library);
}

/// Two projects saved to disk. In the second, Copy stimuli from another
/// project reads the first, lists its stimuli, and Copy brings the one
/// ticked, its table kept in the second project's data folder.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn copy_from_another_project_carries_a_stimulus_and_its_table_between_two_projects() {
    let first = unique_temp_dir("stimulus-exchange-first").join("first.rspiceproj");
    let mut app = rc_following("bridge_meas_step");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(fixture("bridge_cal_step"))
        .expect("a second stimulus");
    assert!(
        app.state.save_project_to_path(&first),
        "the first project saves"
    );
    let table = held(&app, "bridge_meas_step")
        .and_then(|stimulus| stimulus.data_file)
        .expect("the stored table");

    let second = unique_temp_dir("stimulus-exchange-second").join("second.rspiceproj");
    let mut other = rc();
    assert!(
        other.state.save_project_to_path(&second),
        "the second project saves"
    );
    let mut replay = Replay::of(other);
    replay.frames(Vec::new());
    replay.app.state.workbench.activate(Workspace::Stimulus);
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Stimulus);
    script_next_choice(ScriptedChoice::Chose(first));
    // The command search, as the reader types the start of the name.
    replay.key(egui::Key::K, PRIMARY);
    replay.click("Command search", Role::ComboBox);
    let found = replay.type_text("Copy stimuli from another");
    let row = found
        .iter()
        .find(|control| {
            control.role == Role::ListBoxOption
                && control
                    .label
                    .starts_with("Copy stimuli from another project")
        })
        .cloned()
        .expect("the command search lists the command");
    assert!(
        !row.description.starts_with("Unavailable"),
        "{}: {}",
        row.label,
        row.description
    );
    replay.click(&row.label, Role::ListBoxOption);
    replay.frames(Vec::new());
    let said = replay
        .app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.clone());
    let exchange = &mut replay.app.state.design.stimulus_exchange;
    assert!(
        exchange.open,
        "the picker lists the first project's stimuli: {said:?}"
    );
    assert_eq!(exchange.stage, Stage::Pick);
    let names: Vec<_> = exchange
        .arrivals
        .iter()
        .map(|arrival| arrival.stimulus.name().to_owned())
        .collect();
    assert_eq!(names, ["bridge_meas_step", "bridge_cal_step"]);
    exchange.picked = vec![true, false];
    replay.click("Copy", Role::Button);

    assert!(!replay.app.state.design.stimulus_exchange.open);
    let brought = held(&replay.app, "bridge_meas_step").expect("Copy brings the ticked stimulus");
    assert_eq!(
        held(&replay.app, "bridge_cal_step"),
        None,
        "nothing unticked comes"
    );
    let kept = brought.data_file.clone().expect("the table comes with it");
    assert_eq!(kept.bytes(), table.bytes());
    let data_root = replay
        .app
        .state
        .model
        .workspace
        .content
        .project
        .data_root()
        .expect("the second project has a data folder");
    let on_disk = std::fs::read(data_root.join(kept.reference())).expect("the table is kept");
    assert_eq!(on_disk, table.bytes());
    follow(&mut replay.app, brought);
    let lines = drive_lines(&replay.app);
    assert!(
        lines.iter().any(|line| line.contains("bridge_meas_step")),
        "{lines:?}"
    );
}

/// Results' Save trace as stimulus makes the selected trace a PWL File
/// stimulus named after it and shows it in the library: a source following
/// it reads a table whose every time and value is the trace's sample.
#[test]
fn a_trace_saved_as_a_stimulus_netlists_a_table_of_its_own_samples() {
    use rspice_app_results::workbench::results::commands::ResultsCommand;
    use rspice_app_state::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};
    use rspice_results_ui::selection::SelectedResultTrace;

    // A 5 kHz sine sampled every microsecond: closed form, not a run's answer.
    let times: Vec<f64> = (0..=400).map(|step| f64::from(step) * 1e-6).collect();
    let values: Vec<f64> = times
        .iter()
        .map(|time| (std::f64::consts::TAU * 5e3 * time).sin())
        .collect();
    let mut app = rc();
    let mut run = SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", times.clone(), values.clone(), "#ffbd2e"),
        ]),
    );
    let simulation = &mut app.state.model.simulation;
    simulation.retained.runs.push(run);
    simulation.place_shown_run(Some(simulation.retained.runs.len() - 1));
    simulation.view.active_analysis_idx = Some(0);
    let shown = simulation.retained.runs.last().expect("the run");
    app.state.results.results.session.selected_trace =
        Some(SelectedResultTrace::from_run_indices(shown, 0, 0).expect("the trace"));
    app.state.workbench.workspace = Workspace::Results;

    app.execute_command_key(ResultsCommand::SaveTraceAsStimulus.key());

    let saved = held(&app, "V_out").expect("the trace is a stimulus named after it");
    assert_eq!(
        saved.component_type(),
        rspice_app_state::state::ComponentType::VoltageSourcePwlFile
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Stimulus);
    assert_eq!(
        app.state.design.selected_stimulus_definition.as_deref(),
        Some("V_out")
    );
    follow(&mut app, saved);
    let lines = drive_lines(&app);
    let line = lines
        .iter()
        .find(|line| line.starts_with("VIN "))
        .expect("the drive's line");
    let file = line.split('"').nth(1).expect("the line names its table");
    let table = std::fs::read_to_string(file).expect("the table is there");
    let samples: Vec<(f64, f64)> = table
        .lines()
        .map(|row| {
            let mut columns = row.split_whitespace().map(|text| text.parse::<f64>());
            match (columns.next(), columns.next()) {
                (Some(Ok(time)), Some(Ok(value))) => (time, value),
                _ => panic!("a row of time and value: {row:?}"),
            }
        })
        .collect();
    let expected: Vec<(f64, f64)> = times.into_iter().zip(values).collect();
    assert_eq!(samples, expected);
}

/// A PWL File stimulus `name` whose line names `reference`, in its file
/// field when `in_field` and in its value otherwise, storing `stored`'s
/// bytes under its reference when given.
pub(super) fn table_stimulus(
    name: &str,
    reference: &str,
    in_field: bool,
    stored: Option<(&str, &[u8])>,
) -> StimulusDefinition {
    let mut stimulus = StimulusDefinition::new(name, ComponentType::VoltageSourcePwlFile)
        .expect("a file stimulus");
    if in_field {
        stimulus.params = format!("file={reference}");
    } else {
        stimulus.value = reference.to_owned();
    }
    stimulus.data_file = stored.map(|(at, bytes)| StoredDataFile::new(at, bytes.to_vec()));
    stimulus
}

/// The RC lowpass saved in a folder of its own, beside `files` (each a path
/// under the folder and its bytes), and the folder.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn saved_rc(tag: &str, files: &[(&str, &[u8])]) -> (RSpiceApp, PathBuf) {
    let path = unique_temp_dir(tag).join("project.rspiceproj");
    let mut app = rc();
    assert!(app.state.save_project_to_path(&path), "the project saves");
    let folder = path.parent().expect("a folder").to_path_buf();
    write_files(&folder, files);
    (app, folder)
}

/// `files` written under `folder`.
pub(super) fn write_files(folder: &std::path::Path, files: &[(&str, &[u8])]) {
    for (name, bytes) in files {
        let at = folder.join(name);
        std::fs::create_dir_all(at.parent().expect("a folder")).expect("the folder is made");
        std::fs::write(at, bytes).expect("the file is written");
    }
}

/// A stimulus file holding `stimuli`.
fn stimulus_file(stimuli: Vec<StimulusDefinition>) -> PathBuf {
    let file = unique_temp_dir("stimulus-exchange-import").join("stimuli.rspicestim");
    std::fs::write(&file, StimulusExchange::holding(stimuli).to_json())
        .expect("the stimulus file is written");
    file
}

/// `replay` in the Stimulus Library.
fn in_library(replay: &mut Replay) {
    replay.frames(Vec::new());
    replay.app.state.workbench.activate(Workspace::Stimulus);
    replay.frames(Vec::new());
}

/// Import stimuli, the picker answered with `file`.
fn import(replay: &mut Replay, file: PathBuf) {
    in_library(replay);
    script_next_choice(ScriptedChoice::Chose(file));
    replay
        .app
        .execute_command_key(DesignCommand::ImportStimuli.key());
    replay.frames(Vec::new());
}

/// Export the stimulus `name`, and the file written.
fn export(replay: &mut Replay, name: &str) -> PathBuf {
    in_library(replay);
    let file = unique_temp_dir("stimulus-exchange-export").join(format!("{name}.rspicestim"));
    replay.app.state.design.selected_stimulus_definition = Some(name.to_owned());
    script_next_choice(ScriptedChoice::Chose(file.clone()));
    replay
        .app
        .execute_command_key(DesignCommand::ExportStimuli.key());
    replay.frames(Vec::new());
    assert!(file.is_file(), "Export writes the stimulus file");
    file
}

/// Copy stimuli from the project `from`, ticking only those `names`, and
/// Copy pressed.
fn copy_from_project(replay: &mut Replay, from: PathBuf, names: &[&str]) {
    in_library(replay);
    script_next_choice(ScriptedChoice::Chose(from));
    replay
        .app
        .execute_command_key(DesignCommand::CopyStimuliFromProject.key());
    replay.frames(Vec::new());
    let exchange = &mut replay.app.state.design.stimulus_exchange;
    assert!(exchange.open, "the picker lists the project's stimuli");
    exchange.picked = exchange
        .arrivals
        .iter()
        .map(|arrival| names.contains(&arrival.stimulus.name()))
        .collect();
    replay.click("Copy", Role::Button);
}

/// The dialog's button `label`: the last drawn under that name, the
/// dialog standing over the workspace.
pub(super) fn press_button(replay: &mut Replay, label: &str) {
    let at = replay
        .frames(Vec::new())
        .iter()
        .rfind(|control| control.role == Role::Button && control.label == label)
        .unwrap_or_else(|| panic!("a {label} button"))
        .center;
    replay.press_at(at);
}

/// Two tables of one file name come into a folder already holding a third
/// of that name: each is kept under a name of its own and reads its own
/// bytes, and the file already there is left alone.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn two_tables_of_one_file_name_come_in_under_names_of_their_own() {
    let (app, folder) = saved_rc("stimulus-two-tables", &[("data/step.csv", b"0 9\n1 9\n")]);
    let mut replay = Replay::of(app);
    let tables: [(&str, &str, &[u8]); 2] = [
        ("first", "meas/step.csv", b"0 1\n1 1\n"),
        ("second", "lab/step.csv", b"0 2\n1 2\n"),
    ];
    let file = stimulus_file(
        tables
            .iter()
            .map(|(name, at, bytes)| table_stimulus(name, at, false, Some((at, bytes))))
            .collect(),
    );
    import(&mut replay, file);
    let mut references = Vec::new();
    for (name, _, bytes) in tables {
        let brought = held(&replay.app, name).expect("both come in");
        let reference = brought.file_reference();
        let kept = std::fs::read(folder.join(&reference)).expect("each table is kept");
        assert_eq!(kept, bytes, "{name} reads {reference}");
        references.push(reference);
    }
    assert_ne!(references[0], references[1]);
    assert!(!references.contains(&"data/step.csv".to_owned()));
    assert_eq!(
        std::fs::read(folder.join("data/step.csv")).expect("the folder's own"),
        b"0 9\n1 9\n"
    );
}

/// A stimulus imported from one file whose file field was then typed to
/// name another carries the file it names now, read from its project's
/// folder, not the bytes it was imported with.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_stimulus_whose_file_field_was_retyped_carries_the_file_it_names_now() {
    let (mut from, _) = saved_rc("stimulus-retyped-from", &[("data/new.csv", b"0 5\n1 5\n")]);
    from.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(table_stimulus(
            "meas",
            "data/new.csv",
            false,
            Some(("data/old.csv", b"0 1\n1 1\n")),
        ))
        .expect("the library takes it");
    let file = export(&mut Replay::of(from), "meas");

    let (into, folder) = saved_rc("stimulus-retyped-into", &[]);
    let mut replay = Replay::of(into);
    import(&mut replay, file);
    let brought = held(&replay.app, "meas").expect("it comes in");
    let stored = brought.data_file.clone().expect("its table comes with it");
    assert_eq!(
        stored.bytes(),
        b"0 5\n1 5\n",
        "the file the field names now"
    );
    assert_eq!(
        std::fs::read(folder.join(brought.file_reference())).expect("kept"),
        b"0 5\n1 5\n"
    );
}

/// A table kept under another name because the folder holds a different
/// file of its name is named where the line reads it, its file field, so
/// the line reads the bytes that came in.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_table_renamed_on_the_way_in_is_named_where_its_line_reads_it() {
    let (app, folder) = saved_rc("stimulus-field-renamed", &[("data/r.csv", b"0 9\n1 9\n")]);
    let mut replay = Replay::of(app);
    let file = stimulus_file(vec![table_stimulus(
        "ramp",
        "data/r.csv",
        true,
        Some(("data/r.csv", b"0 1\n1 1\n")),
    )]);
    import(&mut replay, file);
    let brought = held(&replay.app, "ramp").expect("it comes in");
    let reference = brought.file_reference();
    assert_ne!(
        reference, "data/r.csv",
        "the folder's own r.csv is another table"
    );
    assert_eq!(
        std::fs::read(folder.join(&reference)).expect("kept"),
        b"0 1\n1 1\n"
    );
    let kept_name = reference
        .rsplit('/')
        .next()
        .expect("a file name")
        .to_owned();
    follow(&mut replay.app, brought);
    let lines = drive_lines(&replay.app);
    assert!(
        lines.iter().any(|line| line.contains(&kept_name)),
        "{lines:?}"
    );
}

/// A stimulus whose file was typed rather than imported stores no bytes:
/// Copy from another project reads the file from that project's folder, and
/// the copy here keeps it.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_table_named_by_a_typed_path_is_read_from_the_project_it_is_copied_from() {
    let first = unique_temp_dir("stimulus-typed-first").join("first.rspiceproj");
    let mut app = rc();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(table_stimulus("typed", "data/typed.csv", false, None))
        .expect("the library takes it");
    assert!(
        app.state.save_project_to_path(&first),
        "the first project saves"
    );
    write_files(
        first.parent().expect("a folder"),
        &[("data/typed.csv", b"0 3\n1 3\n")],
    );

    let (into, folder) = saved_rc("stimulus-typed-into", &[]);
    let mut replay = Replay::of(into);
    copy_from_project(&mut replay, first, &["typed"]);
    let brought = held(&replay.app, "typed").expect("Copy brings it");
    assert_eq!(
        brought
            .data_file
            .as_ref()
            .map(|stored| stored.bytes().to_vec()),
        Some(b"0 3\n1 3\n".to_vec()),
        "the table is read from the first project's folder"
    );
    assert_eq!(
        std::fs::read(folder.join(brought.file_reference())).expect("kept"),
        b"0 3\n1 3\n"
    );
}

/// A typed file the project copied from does not hold is refused by its
/// name, and nothing comes in.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_typed_path_to_no_file_is_refused_by_its_name() {
    let first = unique_temp_dir("stimulus-gone-first").join("first.rspiceproj");
    let mut app = rc();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(table_stimulus("gone", "data/gone.csv", false, None))
        .expect("the library takes it");
    assert!(
        app.state.save_project_to_path(&first),
        "the first project saves"
    );

    let (into, _) = saved_rc("stimulus-gone-into", &[]);
    let mut replay = Replay::of(into);
    copy_from_project(&mut replay, first, &["gone"]);
    assert_eq!(held(&replay.app, "gone"), None, "nothing comes in");
    let exchange = &replay.app.state.design.stimulus_exchange;
    let refusal = exchange.refusal.clone().unwrap_or_default();
    assert!(
        exchange.open && refusal.contains("data/gone.csv"),
        "{refusal:?}"
    );
}

/// A file imported twice into a project whose name it uses for another
/// stimulus: the first time Rename brings a copy beside the project's own;
/// the second time that copy is already here, the question starts on
/// leaving it out, and nothing more comes in.
#[test]
fn importing_one_file_twice_brings_nothing_the_second_time() {
    let mut app = rc();
    let mut own = fixture("bridge_cal_step");
    write_field(&mut own, "per", "2m");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(own)
        .expect("the project's own");
    let file = stimulus_file(vec![fixture("bridge_cal_step")]);
    let mut replay = Replay::of(app);

    import(&mut replay, file.clone());
    assert!(replay.app.state.design.stimulus_exchange.open, "asked");
    press_button(&mut replay, "Import");
    assert!(held(&replay.app, "bridge_cal_step_2").is_some(), "renamed");
    let count = replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .len();

    import(&mut replay, file);
    if replay.app.state.design.stimulus_exchange.open {
        press_button(&mut replay, "Import");
    }
    assert_eq!(
        replay
            .app
            .state
            .model
            .workspace
            .content
            .stimulus_library
            .len(),
        count,
        "the copy already here is not brought again"
    );
}

/// Undo takes back an import with the table it kept in the project's
/// folder, and Redo puts both back.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn undoing_an_import_takes_back_the_table_it_kept() {
    let (app, folder) = saved_rc("stimulus-undo-import", &[]);
    let mut replay = Replay::of(app);
    let file = stimulus_file(vec![table_stimulus(
        "meas",
        "meas/m.csv",
        false,
        Some(("meas/m.csv", b"0 4\n1 4\n")),
    )]);
    import(&mut replay, file);
    let brought = held(&replay.app, "meas").expect("it comes in");
    let kept = folder.join(brought.file_reference());
    assert!(kept.is_file(), "the table is kept");

    replay.app.execute_command_key(ids::UNDO);
    replay.frames(Vec::new());
    assert_eq!(held(&replay.app, "meas"), None);
    assert!(!kept.exists(), "Undo takes back the file the import kept");

    replay.app.execute_command_key(ids::REDO);
    replay.frames(Vec::new());
    assert!(held(&replay.app, "meas").is_some());
    assert!(kept.is_file(), "Redo keeps it again");
}

/// Undo takes back a trace saved as a stimulus with the table it kept in the
/// project's folder, so saving it again keeps the table under its own name.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn undoing_a_saved_trace_takes_back_the_table_it_kept() {
    use rspice_app_results::workbench::results::commands::ResultsCommand;
    use rspice_app_state::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};
    use rspice_results_ui::selection::SelectedResultTrace;

    let (mut app, folder) = saved_rc("stimulus-undo-trace", &[]);
    let times = vec![0.0, 1e-6, 2e-6];
    let mut run = SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", times, vec![0.0, 1.0, 0.0], "#ffbd2e"),
        ]),
    );
    let simulation = &mut app.state.model.simulation;
    simulation.retained.runs.push(run);
    simulation.place_shown_run(Some(simulation.retained.runs.len() - 1));
    simulation.view.active_analysis_idx = Some(0);
    let shown = simulation.retained.runs.last().expect("the run");
    app.state.results.results.session.selected_trace =
        Some(SelectedResultTrace::from_run_indices(shown, 0, 0).expect("the trace"));
    app.state.workbench.workspace = Workspace::Results;
    app.execute_command_key(ResultsCommand::SaveTraceAsStimulus.key());
    let saved = held(&app, "V_out").expect("the trace is a stimulus");
    let kept = folder.join(saved.file_reference());
    assert!(kept.is_file(), "its table is kept");

    app.execute_command_key(ids::UNDO);
    assert_eq!(held(&app, "V_out"), None);
    assert!(!kept.exists(), "Undo takes back the table the save kept");
}
