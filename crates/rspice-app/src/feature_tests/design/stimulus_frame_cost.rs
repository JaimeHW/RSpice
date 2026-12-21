//! What a frame of the Stimulus Library costs, and what it may never cost.
//!
//! A frame that reads a stimulus again paints exactly what a frame that kept
//! its reading paints, so these count instead of reading: the probe counts
//! every netlist line written, every walk of the project's uses or of the
//! design and every table parsed, and a frame in which nothing changed may
//! write none and walk none, as an edit may walk or parse only what it
//! changed. Kept
//! readings are only safe if a change reaches them, so the same frames are
//! read after an edit, an undo and a rename.

use egui::{Pos2, Rect, vec2};
use rspice_app_design::workbench::app::actions::stimulus::{edit_field, edit_name};
use rspice_app_state::simulation::stimulus_realize::StimulusRealization;
use rspice_app_state::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusId, StimulusKind, StoredDataFile,
};
use rspice_app_state::state::{Component, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_simulation_contract::cost_probe::{Derivation, count, reset};
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::workbench::RSpiceApp;

/// Whole frames of the application, drawn off-screen one after another.
struct Frames {
    ctx: egui::Context,
    frame: eframe::Frame,
    time: f64,
}

impl Frames {
    fn new() -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            frame: eframe::Frame::_new_kittest(),
            time: 0.0,
        }
    }

    /// Draw one frame; every string it published.
    fn draw(&mut self, app: &mut RSpiceApp) -> Vec<String> {
        self.time += 0.1;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0))),
                time: Some(self.time),
                focused: true,
                ..Default::default()
            },
            |ui| eframe::App::ui(app, ui, &mut self.frame),
        );
        output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|(_, node)| {
                [
                    node.label().map(str::to_owned),
                    node.value().map(str::to_owned),
                ]
            })
            .flatten()
            .collect()
    }
}

/// The stimulus the library opens on.
const OPEN: &str = "sin";

/// An open project whose library holds six stimuli of each type whose
/// waveform is one curve (a noise train is drawn on another thread, and its
/// row asks again until it is), with a source on the drawing following the
/// first sine, which is open in the Stimulus Library.
fn library_in_front() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let library = &mut app.state.model.workspace.content.stimulus_library;
    for family in [
        StimulusFamily::Dc,
        StimulusFamily::Pulse,
        StimulusFamily::Sin,
        StimulusFamily::Pwl,
        StimulusFamily::Exp,
        StimulusFamily::Sffm,
        StimulusFamily::Am,
        StimulusFamily::Pat,
    ] {
        for _ in 0..6 {
            library
                .new_definition(family, StimulusKind::Voltage)
                .expect("a new stimulus");
        }
    }
    rspice_app_design::workbench::surfaces::stimulus::tests::follower(
        &mut app.state.model,
        OPEN,
        "V1",
    );
    app.state.design.selected_stimulus_definition = Some(OPEN.to_owned());
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Stimulus);
    app
}

fn id_of(app: &RSpiceApp, name: &str) -> StimulusId {
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .expect("held")
        .id()
}

/// The line the instrument's footer states for the stimulus called `name`.
fn line_of(app: &RSpiceApp, name: &str) -> String {
    let held = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .expect("held");
    StimulusRealization::spec(held).expect("a line")
}

/// A frame in which nothing changed writes no netlist line and walks no
/// use of the project; a frame after one edit reads the stimulus it changed,
/// not the library.
#[test]
fn a_frame_that_changes_nothing_writes_no_line_and_walks_nothing() {
    let mut app = library_in_front();
    let stimuli = app.state.model.workspace.content.stimulus_library.len();
    let mut frames = Frames::new();
    for _ in 0..3 {
        frames.draw(&mut app);
    }

    reset();
    let published = frames.draw(&mut app);
    assert!(
        published.iter().any(|text| text == OPEN),
        "the frame drew the library"
    );
    assert_eq!(
        (
            count(Derivation::SourceLine),
            count(Derivation::StimulusUses),
            count(Derivation::PlacedSources),
        ),
        (0, 0, 0),
        "a frame that changed nothing wrote lines, walked the uses or walked the design"
    );

    let edited = id_of(&app, OPEN);
    edit_field(
        edited,
        &mut app.state.model,
        &mut app.state.workbench,
        "freq",
        "3.3k",
    );
    reset();
    frames.draw(&mut app);
    let written = count(Derivation::SourceLine);
    assert!(written > 0, "the edited stimulus's line was written again");
    assert!(
        written < stimuli / 4,
        "one edit wrote {written} lines in a library of {stimuli}"
    );
    reset();
    frames.draw(&mut app);
    assert_eq!(
        count(Derivation::SourceLine),
        0,
        "the frame after that one wrote nothing"
    );
}

/// Who follows a stimulus is no part of its values, so an edit of one of its
/// fields in a design of five thousand followers walks none of them: neither
/// the project's uses nor the design's placed sources.
#[test]
fn a_field_edit_walks_no_follower_of_a_large_design() {
    const FOLLOWERS: u64 = 5_000;
    let mut app = library_in_front();
    let held: Vec<StimulusDefinition> = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .map(|definition| StimulusDefinition::clone(definition))
        .collect();
    let components = &mut app.state.model.schematic.document_mut_for_test().components;
    for index in 0..FOLLOWERS {
        let definition = &held[index as usize % held.len()];
        let at = Point::new((index % 100) as i32 * 80, (index / 100) as i32 * 80);
        let mut component = Component::new(10_000 + index, definition.component_type(), at);
        definition.use_on(&mut component).expect("a follower");
        components.push(component);
    }
    let mut frames = Frames::new();
    for _ in 0..3 {
        frames.draw(&mut app);
    }
    let id = id_of(&app, OPEN);
    let users = app.state.model.stimulus_use_index().count(id);
    assert!(
        users as u64 > FOLLOWERS / held.len() as u64,
        "the open stimulus has its share of the followers: {users}"
    );

    reset();
    edit_field(
        id,
        &mut app.state.model,
        &mut app.state.workbench,
        "freq",
        "3.3k",
    );
    frames.draw(&mut app);
    frames.draw(&mut app);
    assert_eq!(
        (
            count(Derivation::StimulusUses),
            count(Derivation::PlacedSources)
        ),
        (0, 0),
        "a field edit walked the uses or the design"
    );
    assert_eq!(
        app.state.model.stimulus_use_index().count(id),
        users,
        "and every follower is still counted"
    );
}

/// A File stimulus's table is parsed once however its card scales it: after
/// an edit of its Value scale the instrument and the list draw it again, and
/// both read the table already parsed.
#[test]
fn a_value_scale_edit_parses_no_table() {
    use rspice_app_design::workbench::state::stimulus_editor::write_field;
    const FILE: &str = "scaled_once.csv";
    let mut app = RSpiceApp::test_instance();
    let library = &mut app.state.model.workspace.content.stimulus_library;
    let mut file = library
        .new_definition(StimulusFamily::PwlFile, StimulusKind::Voltage)
        .expect("a file")
        .clone();
    write_field(&mut file, "file", FILE);
    let rows: String = (0..400_u32)
        .map(|row| format!("{row}e-9 {}\n", 1.25 * f64::from(row % 2)))
        .collect();
    file.data_file = Some(StoredDataFile::new(FILE, rows.into_bytes()));
    library.replace(file.clone()).expect("stored");
    app.state.design.selected_stimulus_definition = Some(file.name().to_owned());
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Stimulus);
    let mut frames = Frames::new();
    for _ in 0..3 {
        frames.draw(&mut app);
    }
    let drawn = (
        app.state.design.stimulus_editor.evaluations(),
        app.state.design.stimulus_browser.evaluations(),
    );

    reset();
    edit_field(
        file.id(),
        &mut app.state.model,
        &mut app.state.workbench,
        "vscale",
        "2",
    );
    frames.draw(&mut app);
    frames.draw(&mut app);
    assert!(
        app.state.design.stimulus_editor.evaluations() > drawn.0
            && app.state.design.stimulus_browser.evaluations() > drawn.1,
        "the instrument and the list drew the scaled table"
    );
    assert_eq!(
        count(Derivation::TableParse),
        0,
        "a Value scale edit parsed the table again"
    );
}

/// An edit, an undo and a rename each show on the very next frame: what the
/// frames keep is keyed on what changed, never on a frame count.
#[test]
fn an_edit_an_undo_and_a_rename_show_on_the_next_frame() {
    let mut app = library_in_front();
    let mut frames = Frames::new();
    for _ in 0..3 {
        frames.draw(&mut app);
    }
    let before = line_of(&app, OPEN);
    assert!(frames.draw(&mut app).contains(&before), "{before}");

    let id = id_of(&app, OPEN);
    edit_field(
        id,
        &mut app.state.model,
        &mut app.state.workbench,
        "freq",
        "3.3k",
    );
    let edited = line_of(&app, OPEN);
    assert_ne!(edited, before, "the edit changed the line");
    let published = frames.draw(&mut app);
    assert!(
        published.contains(&edited) && !published.contains(&before),
        "the frame after the edit states {edited:?}: {published:?}"
    );

    app.execute_command_key(ids::UNDO);
    let published = frames.draw(&mut app);
    assert!(
        published.contains(&before) && !published.contains(&edited),
        "the frame after Undo states {before:?} again: {published:?}"
    );

    edit_name(
        &mut app.state.design.selected_stimulus_definition,
        &mut app.state.model,
        &mut app.state.workbench,
        "sine_renamed",
    );
    let published = frames.draw(&mut app);
    assert!(
        published.iter().any(|text| text == "sine_renamed")
            && !published.iter().any(|text| text == OPEN),
        "the frame after the rename names the stimulus by its new name: {published:?}"
    );
    assert!(published.contains(&before), "and states its line");
    let (sources, _) = app.state.model.test_excitations();
    let follower = sources
        .iter()
        .find(|source| source.reference == "V1")
        .expect("the follower");
    assert_eq!(
        follower.follows,
        rspice_app_state::simulation::placed_sources::Following::Stimulus {
            id,
            name: "sine_renamed".to_owned()
        },
        "the follower's row names the stimulus by its new name"
    );
}

/// An undo step shares every stimulus it did not change: a table edited
/// nowhere is the same table, not a copy, before the edit, after it, after
/// Undo and after Redo.
#[test]
fn a_stored_table_is_not_copied_by_an_undo_step() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Stimulus;
    let library = &mut app.state.model.workspace.content.stimulus_library;
    let table = library
        .new_definition(StimulusFamily::Pwl, StimulusKind::Voltage)
        .expect("a table")
        .id();
    let file = library
        .new_definition(StimulusFamily::PwlFile, StimulusKind::Voltage)
        .expect("a file")
        .id();
    let other = library
        .new_definition(StimulusFamily::Pulse, StimulusKind::Voltage)
        .expect("another")
        .id();
    let points: String = (0..20_000)
        .map(|step| format!("{}n {} ", step, step % 2))
        .collect();
    library.get_mut(table).expect("held").value = points;
    library.get_mut(file).expect("held").data_file = Some(StoredDataFile::new(
        "steps.csv",
        b"0 0\n1e-9 1\n".repeat(10_000),
    ));
    let other_name = library.get(other).expect("held").name().to_owned();
    app.state.design.selected_stimulus_definition = Some(other_name);

    let params = |app: &RSpiceApp| -> String {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .get(other)
            .expect("held")
            .params
            .clone()
    };
    let where_stored = |app: &RSpiceApp| {
        let library = &app.state.model.workspace.content.stimulus_library;
        (
            library.get(table).expect("held").value.as_ptr(),
            library
                .get(file)
                .and_then(|file| file.data_file.as_ref())
                .expect("stored")
                .bytes()
                .as_ptr(),
        )
    };
    let stored = where_stored(&app);
    let unedited = params(&app);

    edit_field(
        other,
        &mut app.state.model,
        &mut app.state.workbench,
        "td",
        "5n",
    );
    let edited = params(&app);
    assert_ne!(edited, unedited, "the edit changed the stimulus");
    assert_eq!(
        where_stored(&app),
        stored,
        "the edit copied a table it did not change"
    );

    app.execute_command_key(ids::UNDO);
    assert_eq!(params(&app), unedited, "Undo took the edit back");
    assert_eq!(
        where_stored(&app),
        stored,
        "Undo put back a copy of a table"
    );

    app.execute_command_key(ids::REDO);
    assert_eq!(params(&app), edited, "Redo put it back");
    assert_eq!(
        where_stored(&app),
        stored,
        "Redo put back a copy of a table"
    );
}
