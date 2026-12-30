//! The Stimulus Library's list driven through the whole application: New ▸
//! makes the type picked and puts its name up to type, several rows go with
//! one question, a problem on the Problems page opens its field, Copy and
//! Paste carry a stimulus to another project, a stimulus opened from a
//! source is shown however the list was narrowed, and the details' Notes
//! keeps a note of several lines.

use egui::accesskit::Role;
use egui::{Key, Modifiers, Pos2};

use super::super::replay::{Control, PRIMARY, Replay, only};
use super::stimulus_exchange::{drive_lines, fixture, follow, held, rc_following};
use rspice_app_design::workbench::design::navigator::stimulus::folded_node;
use rspice_app_design::workbench::docks::navigator::stimulus_browser_state::StimulusScope;
use rspice_app_state::state::stimulus_library::definition::{
    StimulusFamily, StimulusId, StimulusKind,
};
use rspice_app_state::state::stimulus_library::fixtures;
use rspice_app_state::workbench::app_state::diagnostic_store::{DiagnosticInputs, DiagnosticRoute};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// The fixture library open in the Stimulus Library on `selection`.
fn library_on(selection: &str) -> Replay {
    let mut replay = Replay::new();
    let state = &mut replay.app.state;
    state.model.workspace.content.stimulus_library = fixtures::library();
    state.workbench.activate(Workspace::Stimulus);
    state.design.selected_stimulus_definition = Some(selection.to_owned());
    replay.frames(Vec::new());
    replay
}

/// The id of the stimulus the library holds under `name`, if any.
fn id_of(replay: &Replay, name: &str) -> Option<StimulusId> {
    replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .map(|held| held.id())
}

/// The centre of the row of the stimulus called `name`, which announces
/// what it is after its name.
fn row(controls: &[Control], name: &str) -> Pos2 {
    let spoken = format!("{name},");
    controls
        .iter()
        .find(|control| control.label.starts_with(&spoken))
        .unwrap_or_else(|| panic!("{name} has no row"))
        .center
}

/// The control named `label` with `role` nearest `to`: the entry of a menu
/// just opened there, where the screen holds another of that name.
fn nearest(controls: &[Control], label: &str, role: Role, to: Pos2) -> Pos2 {
    controls
        .iter()
        .filter(|control| control.label == label && control.role == role)
        .min_by(|a, b| a.center.distance(to).total_cmp(&b.center.distance(to)))
        .unwrap_or_else(|| panic!("nothing is a {role:?} named {label:?}"))
        .center
}

/// New ▸ Sinusoidal ▸ Current makes a current sine, opens it alone, and puts
/// its name in its row ready to type.
#[test]
fn new_makes_the_type_picked_and_puts_its_name_up_to_type() {
    let mut replay = library_on("bridge_cal_step");
    let before: Vec<StimulusId> = replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .map(|held| held.id())
        .collect();

    let opened = replay.click("New stimulus", Role::Button);
    let sine = only(&opened, "Sinusoidal", Role::Button).center;
    let offered = replay.press_at(sine);
    let current = nearest(&offered, "Current", Role::Button, sine);
    replay.press_at(current);

    let state = &replay.app.state;
    let made: Vec<_> = state
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .filter(|held| !before.contains(&held.id()))
        .cloned()
        .collect();
    let [made] = made.as_slice() else {
        panic!("New made {} stimuli", made.len());
    };
    assert_eq!(made.family(), StimulusFamily::Sin);
    assert_eq!(
        made.component_type(),
        StimulusFamily::Sin.component_type(StimulusKind::Current),
        "New made a voltage sine"
    );
    assert_eq!(
        state.design.selected_stimulus_definition.as_deref(),
        Some(made.name()),
        "the new stimulus is not the one open"
    );
    assert_eq!(state.design.stimulus_browser.selection(), [made.id()]);
    assert_eq!(
        state
            .design
            .stimulus_browser
            .rename
            .as_ref()
            .map(|rename| rename.id),
        Some(made.id()),
        "the new stimulus's name is not up to type"
    );

    // What is typed next is its name: the press on the menu's entry, made
    // away from the row, does not take the keyboard from the field.
    let made = made.id();
    replay.frames(vec![egui::Event::Text("vin_drive".to_owned())]);
    replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        id_of(&replay, "vin_drive"),
        Some(made),
        "the name typed after New did not reach the new stimulus"
    );
}

/// Escape on a name being typed into a row drops what was typed: the
/// stimulus keeps the name it had.
#[test]
fn escape_on_a_name_typed_into_a_row_keeps_the_name() {
    let mut replay = library_on("bridge_cal_step");
    let rows = replay.frames(Vec::new());
    let id = id_of(&replay, "bridge_cal_step").expect("the fixture's stimulus");
    replay.press_at(row(&rows, "bridge_cal_step"));
    replay.key(Key::F2, Modifiers::NONE);
    assert_eq!(
        replay
            .app
            .state
            .design
            .stimulus_browser
            .rename
            .as_ref()
            .map(|rename| rename.id),
        Some(id),
        "F2 did not put the row's name up to type"
    );
    replay.frames(vec![egui::Event::Text("zz".to_owned())]);
    replay.key(Key::Escape, Modifiers::NONE);
    assert_eq!(
        id_of(&replay, "bridge_cal_step"),
        Some(id),
        "Escape kept the name typed into the row"
    );
    assert_eq!(id_of(&replay, "zz"), None);
    assert!(replay.app.state.design.stimulus_browser.rename.is_none());
}

/// Delete on three selected rows asks once, deletes the three on the
/// answer, and opens the row the list showed after them.
#[test]
fn delete_on_three_selected_rows_asks_once_and_opens_the_row_after_them() {
    let mut replay = library_on("bridge_cal_step");
    let rows = replay.frames(Vec::new());
    for name in ["load_step_50u", "sensor_diff_1k"] {
        replay.press_with(row(&rows, name), egui::PointerButton::Primary, PRIMARY);
    }
    let doomed: Vec<StimulusId> = ["bridge_cal_step", "load_step_50u", "sensor_diff_1k"]
        .iter()
        .map(|name| id_of(&replay, name).expect("a fixture stimulus"))
        .collect();
    let browser = &replay.app.state.design.stimulus_browser;
    assert_eq!(
        browser.selection().len(),
        3,
        "Ctrl+click did not take the rows in"
    );
    let shown = browser.shown().to_vec();
    let last = shown
        .iter()
        .rposition(|row| doomed.contains(row))
        .expect("the list shows them");
    let after = shown[last + 1..]
        .iter()
        .find(|row| !doomed.contains(row))
        .copied()
        .expect("a row after them");

    let asked = replay.key(Key::Delete, Modifiers::NONE);
    assert_eq!(
        replay.app.state.design.stimulus_editor.pending_delete(),
        doomed.as_slice(),
        "Delete did not ask about the three"
    );
    for id in &doomed {
        assert!(
            replay
                .app
                .state
                .model
                .workspace
                .content
                .stimulus_library
                .get(*id)
                .is_some(),
            "Delete deleted before asking"
        );
    }
    only(&asked, "Delete", Role::Button);

    replay.click("Delete", Role::Button);
    let state = &replay.app.state;
    let library = &state.model.workspace.content.stimulus_library;
    assert!(doomed.iter().all(|id| library.get(*id).is_none()));
    assert_eq!(
        state.design.selected_stimulus_definition.as_deref(),
        library.get(after).map(|held| held.name()),
        "the row after them is not the one open"
    );
    assert_eq!(state.design.stimulus_browser.selection(), [after]);
}

/// A value the deck cannot read is on the Problems page, about the stimulus
/// and the field; following it opens the stimulus with that field taking
/// what is typed, in the right panel, which opens if it was closed.
#[test]
fn a_bad_value_on_the_problems_page_opens_its_field_ready_to_type() {
    let mut replay = library_on("sensor_diff_1k");
    let id = id_of(&replay, "bridge_cal_step").expect("a fixture stimulus");
    replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(id)
        .expect("held")
        .params = "v2=10m td=100u tr=1nn tf=1u pw=500u per=1m".to_owned();
    replay.app.state.workbench.activate(Workspace::Design);
    replay.app.state.workbench.inspector_visible = false;
    replay.frames(Vec::new());

    let route = replay
        .app
        .state
        .model
        .diagnostics
        .batch(&DiagnosticInputs::Stimuli)
        .expect("the stimuli's problems are published")
        .records
        .iter()
        .filter_map(|record| record.route.clone())
        .find(|route| {
            matches!(route, DiagnosticRoute::Stimulus { stimulus, field }
                if *stimulus == id && field.as_deref() == Some("tr"))
        })
        .expect("the rise time's problem is on the page");
    replay.app.state.model.diagnostics.request_route(route);
    replay.frames(Vec::new());
    replay.type_text("0");

    let state = &replay.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Stimulus);
    assert_eq!(
        state.design.selected_stimulus_definition.as_deref(),
        Some("bridge_cal_step")
    );
    assert_eq!(
        state
            .design
            .stimulus_editor
            .pending_field()
            .map(|edit| (edit.stimulus, edit.field.as_str())),
        Some((id, "tr")),
        "what was typed did not go into the rise time"
    );
}

/// Edit ▸ Copy on a stimulus, then Edit ▸ Paste in another project, brings a
/// stimulus a source there writes the same line by.
#[test]
fn copy_and_paste_carry_a_stimulus_to_another_project() {
    let mut app = rc_following("bridge_cal_step");
    let before = drive_lines(&app);
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    app.execute_command_key(ids::COPY);

    app.state.create_new_project();
    app.state.workbench.activate(Workspace::Stimulus);
    crate::workbench::commands::tests::paste_by_key(&mut app);

    let brought = held(&app, "bridge_cal_step").expect("Paste brought the stimulus");
    assert_eq!(
        app.state.design.selected_stimulus_definition.as_deref(),
        Some("bridge_cal_step"),
        "the stimulus pasted is not the one open"
    );
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    follow(&mut app, brought);
    assert_eq!(drive_lines(&app), before);
}

/// Edit ▸ Cut on a stimulus is Copy, then Delete: a stimulus nothing uses
/// goes at once, one Undo brings it back, and Paste brings the cut one in.
/// One a source follows is asked about first, as Delete asks.
#[test]
fn cut_copies_a_stimulus_and_deletes_it_as_one_step() {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("sensor_diff_1k".to_owned());
    let count = |app: &crate::workbench::RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .definitions()
            .len()
    };
    let before = count(&app);

    app.execute_command_key(ids::CUT);
    assert!(held(&app, "sensor_diff_1k").is_none(), "Cut deleted it");
    assert_eq!(count(&app), before - 1);
    assert!(
        app.state
            .design
            .stimulus_clipboard
            .as_deref()
            .is_some_and(|text| text.contains("sensor_diff_1k")),
        "Cut copied it"
    );
    app.execute_command_key(ids::UNDO);
    assert!(
        held(&app, "sensor_diff_1k").is_some(),
        "one Undo brought it back"
    );
    assert_eq!(count(&app), before);

    let mut app = rc_following("bridge_cal_step");
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    app.execute_command_key(ids::CUT);
    assert!(
        held(&app, "bridge_cal_step").is_some(),
        "a followed one is asked about"
    );
    assert_eq!(app.state.design.stimulus_editor.pending_delete().len(), 1);
}

/// Edit ▸ Select all in the library selects every row, the open stimulus
/// first.
#[test]
fn select_all_selects_every_stimulus_in_the_list() {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.model.workspace.content.stimulus_library = fixtures::library();
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("sensor_diff_1k".to_owned());
    let open = held(&app, "sensor_diff_1k").expect("fixture").id();

    app.execute_command_key(ids::SELECT_ALL);
    let selected = app.state.design.stimulus_browser.selection();
    assert_eq!(
        selected.len(),
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .definitions()
            .len()
    );
    assert_eq!(selected.first(), Some(&open));
}

/// A stimulus opened from a source it drives is listed and selected however
/// the list was narrowed: the filter that hid it lets go, the scope that
/// left it out widens, and its folded type opens.
#[test]
fn a_stimulus_opened_from_a_source_is_shown_and_selected_in_the_list() {
    let mut app = rc_following("bridge_cal_step");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(fixture("sensor_diff_1k"))
        .expect("the library takes it");
    let mut replay = Replay::of(app);
    let id = id_of(&replay, "bridge_cal_step").expect("held");
    {
        let state = &mut replay.app.state;
        state.workbench.activate(Workspace::Stimulus);
        state.design.selected_stimulus_definition = Some("sensor_diff_1k".to_owned());
    }
    replay.frames(Vec::new());
    {
        let state = &mut replay.app.state;
        state.workbench.set_navigator_filter("zzz");
        state.design.stimulus_browser.scope = StimulusScope::Unused;
        state
            .workbench
            .navigator_trees
            .for_workspace(Workspace::Stimulus)
            .toggle(folded_node(StimulusFamily::Pulse));
        state.workbench.activate(Workspace::Design);
    }
    replay.frames(Vec::new());
    // The drive's Component Properties, as a double-click opens them, and
    // their Open in Stimulus Library.
    let drive = replay
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "VIN")
        .map(|component| component.id)
        .expect("the drive");
    replay.app.state.open_property_editor(drive);
    let controls = replay.frames(Vec::new());
    let open = controls
        .iter()
        .find(|control| control.label == "Open in Stimulus Library")
        .unwrap_or_else(|| panic!("the drive's properties offer no Open in Stimulus Library"))
        .center;
    replay.press_at(open);
    replay.frames(Vec::new());

    let state = &replay.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Stimulus);
    assert_eq!(
        state.design.selected_stimulus_definition.as_deref(),
        Some("bridge_cal_step")
    );
    let browser = &state.design.stimulus_browser;
    assert_eq!(browser.selection(), [id]);
    assert_eq!(state.workbench.navigator_filter(), "", "the filter stood");
    assert_eq!(browser.scope, StimulusScope::All, "the scope stood");
    assert!(
        browser.shown().contains(&id),
        "the list does not show it: {:?}",
        browser.shown()
    );
}

/// The note `name` holds.
fn note(replay: &Replay, name: &str) -> String {
    held(&replay.app, name)
        .unwrap_or_else(|| panic!("the library holds no {name}"))
        .purpose
}

/// Notes is one area, named by its section, that keeps a note of several
/// lines whole and writes it into the stimulus when the area is left; in a
/// project opened read-only it takes no typing.
#[test]
fn notes_keep_a_note_of_several_lines_and_a_read_only_project_takes_none() {
    let mut replay = library_on("sensor_diff_1k");
    let notes = only(
        &replay.frames(Vec::new()),
        "Notes",
        Role::MultilineTextInput,
    )
    .center;
    replay.press_at(notes);
    replay.type_text("bench drive\nfrom the 1 kHz reference");
    replay.key(Key::Tab, Modifiers::NONE);
    assert_eq!(
        note(&replay, "sensor_diff_1k"),
        "bench drive\nfrom the 1 kHz reference"
    );

    let safe_mode = &mut replay.app.state.model.safe_mode;
    safe_mode.active = true;
    safe_mode.applied.open_project_read_only = true;
    replay.frames(Vec::new());
    replay.press_at(notes);
    replay.type_text("more");
    replay.key(Key::Tab, Modifiers::NONE);
    assert_eq!(
        note(&replay, "sensor_diff_1k"),
        "bench drive\nfrom the 1 kHz reference",
        "a read-only project's note takes no typing"
    );
}

/// In a project opened read-only, Edit > Paste on the Stimulus Library is
/// greyed with the reason the stimuli Copy took cannot come in, the reason
/// the menu, the toolbar and the palette say; Cut and Delete of the chosen
/// stimulus are greyed with it too.
#[test]
fn paste_is_greyed_with_why_a_read_only_project_takes_no_stimuli() {
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

    let mut app = rc_following("bridge_cal_step");
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    app.execute_command_key(ids::COPY);
    app.state.model.safe_mode.active = true;
    app.state.model.safe_mode.applied.open_project_read_only = true;

    for key in [ids::PASTE, ids::CUT, ids::DELETE] {
        assert_eq!(
            app.command_availability(key),
            CommandAvailability::Disabled(
                "The project is open read-only, so its stimuli cannot be changed."
            ),
            "{key:?}"
        );
    }
}
