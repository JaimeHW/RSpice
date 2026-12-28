//! The Stimulus Library reached from the rest of the application: its key,
//! its palette commands from another workspace, and the Simulate menu's
//! verbs on a source selected in Design.

use egui::{Context, Key, Modifiers, Rect, pos2, vec2};
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::command_catalog::{CommandKey, CommandPlatform};
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
use rspice_app_state::state::{Component, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::command_palette::{
    PaletteEntry, PaletteScope, palette_rows, render_command_palette,
};
use rspice_app_workbench::workbench::chrome::title_bar::application_menus::ApplicationMenu;
use rspice_app_workbench::workbench::chrome::title_bar::menu_entries::MenuEntry;
use rspice_app_workbench::workbench::framework::host::Host;

/// A project with one voltage stimulus, `sensor_drive`, and a sine source V1
/// drawn on the open schematic, following it when `follows` says so and
/// selected.
fn drawn_source(follows: bool) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let mut stimulus = StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin)
        .expect("a stimulus");
    stimulus.value = "0".to_owned();
    stimulus.params = "va=1 freq=1k".to_owned();
    let mut source = Component::new(7, ComponentType::VoltageSourceSin, Point::origin());
    source.name = "V1".to_owned();
    if follows {
        stimulus.use_on(&mut source).expect("the source follows it");
    }
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(stimulus)
        .expect("the library takes it");
    let schematic = app.state.model.schematic.document_mut_for_test();
    schematic.components.clear();
    schematic.components.push(source);
    app.state.sync_active_schematic_to_workspace();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(7);
    app.state.workbench.activate(Workspace::Design);
    app
}

fn frame_input(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 900.0))),
        events,
        ..Default::default()
    }
}

fn pressed(key: Key, modifiers: Modifiers) -> Vec<egui::Event> {
    [true, false]
        .into_iter()
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        })
        .collect()
}

/// Whether `entries` list `command` anywhere, in a submenu or not.
fn lists(entries: &[MenuEntry], command: CommandKey) -> bool {
    entries.iter().any(|entry| match *entry {
        MenuEntry::Command(item) => item.command == command,
        MenuEntry::Submenu { entries, .. } | MenuEntry::Only(_, entries) => lists(entries, command),
        MenuEntry::Separator | MenuEntry::RecentFiles(_) => false,
    })
}

/// The stimulus the library has open.
fn open_stimulus(app: &RSpiceApp) -> Option<&str> {
    app.state.design.selected_stimulus_definition.as_deref()
}

/// Alt+4, the workspace's place on the rail, opens it from Design.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn alt_4_opens_the_stimulus_library() {
    let ctx = Context::default();
    // The keys pressed are those of Windows and Linux.
    ctx.set_os(egui::os::OperatingSystem::Nix);
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = drawn_source(false);
    assert_eq!(app.state.workbench.workspace, Workspace::Design);

    let _ = ctx.run_headless(frame_input(pressed(Key::Num4, Modifiers::ALT)), |ctx| {
        app.handle_shortcuts(ctx);
    });

    assert_eq!(app.state.workbench.workspace, Workspace::Stimulus);
}

/// New stimulus taken from the palette while Design is in front opens the
/// library and makes the stimulus there, open and alone in the selection,
/// rather than greying the command until the reader goes there first.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn new_stimulus_from_the_palette_in_design_opens_the_library_and_makes_one() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = drawn_source(false);
    let before: Vec<String> = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .map(|stimulus| stimulus.name().to_owned())
        .collect();

    let query = "New stimulus";
    let key = DesignCommand::NewStimulusDefinition.key();
    let row = palette_rows(
        &app,
        query,
        PaletteScope::All,
        CommandPlatform::Desktop,
        egui::os::OperatingSystem::Windows,
    )
    .iter()
    .position(|row| matches!(&row.entry, PaletteEntry::Command(command) if command.key() == key))
    .expect("the palette lists New stimulus");
    app.state.workbench.command_palette.open();
    app.state.workbench.command_palette.query = query.to_owned();
    app.state.workbench.command_palette.selected = row;
    let _ = ctx.run_headless(frame_input(Vec::new()), |ctx| {
        render_command_palette(&mut app, ctx);
    });
    let _ = ctx.run_headless(frame_input(pressed(Key::Enter, Modifiers::NONE)), |ctx| {
        render_command_palette(&mut app, ctx);
    });

    assert!(
        !app.state.workbench.command_palette.open,
        "the command ran and the palette closed"
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Stimulus);
    let library = &app.state.model.workspace.content.stimulus_library;
    assert_eq!(library.definitions().len(), before.len() + 1);
    let made = open_stimulus(&app).expect("the new stimulus is open");
    assert!(
        !before.iter().any(|name| name == made) && library.by_name(made).is_some(),
        "the open stimulus is the new one: {made}"
    );
}

/// Open in Stimulus Library is on the Simulate menu, and taken there with a
/// following source selected in Design it opens the stimulus that source
/// follows, as the source's own menu does.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn open_in_library_from_the_menu_bar_opens_the_stimulus_the_selected_source_follows() {
    let mut app = drawn_source(true);
    let key = DesignCommand::OpenSourceStimulus.key();
    assert!(
        lists(app.menu_entries(ApplicationMenu::Simulate), key),
        "the Simulate menu holds Open in Stimulus Library"
    );
    assert!(
        app.command_availability(key).is_available(),
        "{:?}",
        app.command_availability(key)
    );

    app.execute_command_key(key);

    assert_eq!(app.state.workbench.workspace, Workspace::Stimulus);
    assert_eq!(open_stimulus(&app), Some("sensor_drive"));
}
