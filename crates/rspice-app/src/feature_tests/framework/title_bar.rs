//! Tests for the menu bar's contents.
//!
//! The suite asserts that every menu entry corresponds to a real, completed
//! workflow and carries its canonical icon - the title bar must not advertise
//! capability the workbench does not have.

use egui::{Context, Frame, Id, Key, Modifiers, Popup, Rect, Ui};
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::workbench::RSpiceApp;
use crate::workbench::commands::vocabulary::{ShellCommand, command_registry};
use rspice_app_cloud::workbench::cloud::commands::CloudCommand;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_results::workbench::results::commands::ResultsCommand;
use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::VerificationPage;
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::title_bar::application_menus::{
    ALL_MENUS, ApplicationMenu, file_menu_shows_exit,
};
use rspice_app_workbench::workbench::chrome::title_bar::menu_entries::{MenuEntry, menu_rows};
use rspice_app_workbench::workbench::chrome::title_bar::*;
use rspice_app_workbench::workbench::framework::command_registry::{
    CommandAvailability, CommandFlags, ids,
};
use rspice_app_workbench::workbench::framework::host::Host;
use rspice_app_workbench::workbench::layout::LayoutSpec;

mod access_keys;
#[cfg(not(target_arch = "wasm32"))]
mod capabilities;
mod macos;
mod pins;

#[cfg(not(target_arch = "wasm32"))]
use pins::{
    menu_pin, menu_pin_for, menu_pin_on, source_editor_app, symbol_view_app, veriloga_view_app,
};

#[cfg(not(target_arch = "wasm32"))]
fn title_test_app() -> RSpiceApp {
    RSpiceApp::test_instance()
}

/// A context that draws the Windows and Linux menus whatever the host, as
/// `shown_rows` and the pins read them. The macOS menus differ (the
/// RSpice menu holds About, Settings and Quit) and are pinned in `macos`.
#[cfg(not(target_arch = "wasm32"))]
fn title_test_ctx() -> Context {
    let ctx = Context::default();
    ctx.set_os(egui::os::OperatingSystem::Windows);
    ctx
}

/// What `menu` holds, as the shell hands it to the title bar.
fn application_menu_entries(menu: ApplicationMenu) -> &'static [MenuEntry] {
    RSpiceApp::test_instance().menu_entries(menu)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn closed_project_title_context_does_not_leak_the_previous_document_identity() {
    let mut app = title_test_app();
    app.state.workbench.workspace = Workspace::Design;
    app.state.close_project_session();

    assert_eq!(title_context_text(&app, false), "RSpice Workbench");
    assert_eq!(title_context_text(&app, true), "No project open");
    assert_eq!(active_title_cell(&app), "No project open");
}

/// Unsaved project changes are stated once, as a `*` after the visible title,
/// the way Virtuoso and ADS mark them. The status bar no longer says it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unsaved_project_changes_put_a_star_after_the_painted_title() {
    fn painted(app: &RSpiceApp, width: f32) -> String {
        let ctx = title_test_ctx();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let bounds = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, 32.0));
        let output = ctx.run_headless(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ctx, |ui| paint_title_context(ui, app, bounds, false, false));
        });
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(painted) => Some(painted.galley.job.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    let mut app = title_test_app();
    app.state.workbench.workspace = Workspace::Design;
    assert_eq!(painted(&app, 640.0), "Untitled Project");

    app.state.model.schematic.session.is_dirty = true;
    assert_eq!(painted(&app, 640.0), "Untitled Project*");
    assert!(
        painted(&app, 90.0).ends_with("\u{2026}*"),
        "a narrow title shortens the name and keeps the marker: {}",
        painted(&app, 90.0)
    );

    app.state.close_project_session();
    assert_eq!(painted(&app, 640.0), "RSpice Workbench");
}

fn title_key_event(key: Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_title_menu_frame(ctx: &Context, app: &mut RSpiceApp, events: Vec<egui::Event>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1_440.0, 900.0),
        )),
        events,
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            menus(ui, app, MenuProjection::All, 35.0);
        });
    });
}

/// Draw `entries` the way an open menu draws them.
#[cfg(not(target_arch = "wasm32"))]
fn draw_menu_entries(ui: &mut Ui, app: &RSpiceApp, entries: &[MenuEntry]) {
    let rows = menu_rows(entries, app, ui.ctx());
    let _ = menu_entries::show_menu_rows(ui, &rows);
}

/// Every command `entries` list, in order, whatever context their blocks
/// show in; a submenu's commands follow its row.
fn listed_commands(entries: &[MenuEntry]) -> Vec<CommandKey> {
    let mut commands = Vec::new();
    for entry in entries {
        match *entry {
            MenuEntry::Command(item) => {
                assert!(
                    command_registry().spec(item.command).is_some(),
                    "a menu names registered commands"
                );
                commands.push(item.command);
            }
            MenuEntry::Submenu { entries, .. } | MenuEntry::Only(_, entries) => {
                commands.extend(listed_commands(entries));
            }
            MenuEntry::Separator | MenuEntry::RecentFiles(_) => {}
        }
    }
    commands
}

/// Simulate-menu rows as the platform sees them: the painted label paired with
/// the description the row publishes only when its command is unavailable,
/// beside what the plan-manager command said about itself while they were
/// painted.
///
/// The application is built here rather than borrowed from the caller. A
/// helper that took the whole app mutably would hand every caller reach over
/// every subsystem to render a menu; what the callers actually vary is whether
/// the active plan has stable analysis identity, so that is the parameter. Returning the availability read
/// from this same instance is what lets a caller compare a row's published
/// description against the command's own refusal without a second app to
/// disagree with.
#[cfg(not(target_arch = "wasm32"))]
fn rendered_simulate_menu_rows(
    stable_analysis_plan: bool,
) -> (CommandAvailability, Vec<(String, Option<String>)>) {
    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = title_test_app();
    app.state.open_project_session();
    if !stable_analysis_plan {
        app.state.model.sim_setup.analysis_plan = None;
    }
    let availability = app.command_availability(SimulateCommand::AddAnalysis.key());
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(MENU_OUTER_WIDTH, 720.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ctx, |ui| {
                    draw_menu_entries(
                        ui,
                        &app,
                        application_menu_entries(ApplicationMenu::Simulate),
                    )
                });
        },
    );
    let mut items = output
        .platform_output
        .accesskit_update
        .expect("AccessKit simulate-menu tree")
        .nodes
        .into_iter()
        .filter_map(|(_, node)| {
            if node.role() == egui::accesskit::Role::MenuItem {
                node.label().zip(node.bounds()).map(|(label, bounds)| {
                    (
                        bounds.y0,
                        bounds.x0,
                        label.to_owned(),
                        node.description().map(str::to_owned),
                    )
                })
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| left.1.total_cmp(&right.1))
    });
    (
        availability,
        items
            .into_iter()
            .map(|(_, _, label, description)| (label, description))
            .collect(),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn simulate_menu_row_description(
    rows: &[(String, Option<String>)],
    command: SimulateCommand,
) -> Option<Option<String>> {
    rows.iter()
        .find(|(label, _)| label.as_str() == command.declared_spec().label)
        .map(|(_, description)| description.clone())
}

/// Above 820 pt the bar shows every menu; at and below it, and in the
/// compact shell at any width, one Menu button holds them. The in-between
/// widths used to drop menus into an overflow.
#[test]
fn the_bar_shows_every_menu_above_820_and_one_menu_button_below() {
    for width in [821.0, 1_021.0, 1_280.0, 1_440.0] {
        assert_eq!(
            MenuProjection::for_layout(width, false),
            MenuProjection::All
        );
    }
    assert_eq!(
        MenuProjection::for_layout(820.0, false),
        MenuProjection::Compact
    );
    assert_eq!(
        MenuProjection::for_layout(1_024.0, true),
        MenuProjection::Compact
    );
    assert!(title_context_is_left_aligned(844.0, true));
    assert!(!title_context_is_left_aligned(820.0, true));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn menu_controls_reference_only_rendered_popups() {
    let ctx = title_test_ctx();
    ctx.enable_accesskit();
    let mut app = title_test_app();
    let mut saw_controls = false;
    for key in [
        None,
        Some(Key::F10),
        None,
        Some(Key::Enter),
        None,
        Some(Key::ArrowRight),
        None,
        Some(Key::Escape),
        None,
    ] {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events: key.into_iter().map(title_key_event).collect(),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    menus(ui, &mut app, MenuProjection::All, 35.0);
                });
            },
        );
        let tree = output
            .platform_output
            .accesskit_update
            .expect("accessible frame");
        for (_, node) in &tree.nodes {
            for target in node.controls() {
                assert!(
                    tree.nodes.iter().any(|(id, _)| id == target),
                    "{:?} refers to missing {target:?} after {key:?}",
                    node.label()
                );
                saw_controls = true;
            }
        }
    }
    assert!(
        saw_controls,
        "an open popup must keep its accessible relationship"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn f10_then_enter_opens_the_focused_application_menu() {
    let ctx = title_test_ctx();
    let mut app = title_test_app();
    run_title_menu_frame(&ctx, &mut app, vec![title_key_event(Key::F10)]);
    run_title_menu_frame(&ctx, &mut app, Vec::new());

    let trigger_id = Id::new((
        "workbench.title_menu.trigger",
        MenuTriggerKey::Application(ApplicationMenu::File),
    ));
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(trigger_id));

    run_title_menu_frame(&ctx, &mut app, vec![title_key_event(Key::Enter)]);
    let popup_id = trigger_id.with("popup");
    assert!(Popup::is_id_open(&ctx, popup_id));
}

#[test]
fn exit_is_a_desktop_lifecycle_action_not_a_browser_menu_item() {
    use rspice_app_state::state::command_catalog::CommandPlatform;

    assert!(file_menu_shows_exit(CommandPlatform::Desktop));
    assert!(file_menu_shows_exit(CommandPlatform::Mac));
    for platform in [
        CommandPlatform::Browser,
        CommandPlatform::MacBrowser,
        CommandPlatform::Tablet,
        CommandPlatform::Phone,
    ] {
        assert!(!file_menu_shows_exit(platform), "{}", platform.label());
    }
}

#[test]
fn menu_shortcuts_are_projected_from_the_typed_registry() {
    let platform = rspice_app_state::state::command_catalog::CommandPlatform::Desktop;
    let app = RSpiceApp::test_instance();
    for command in [
        ProjectCommand::OpenProject.declared_spec(),
        ProjectCommand::Save.declared_spec(),
        SimulateCommand::Run.declared_spec(),
        SourceCommand::GenerateNetlist.declared_spec(),
    ] {
        let declared = command
            .bindings
            .iter()
            .find(|binding| binding.supports(platform))
            .map_or("", |binding| binding.chord.label);
        assert_eq!(
            Host::shortcut_label(
                &app,
                command.key,
                platform,
                egui::os::OperatingSystem::Windows
            ),
            declared
        );
    }
    for command in [ShellCommand::ToggleFullScreen, ShellCommand::ToggleConsole] {
        assert_eq!(
            Host::shortcut_label(
                &app,
                command.key(),
                platform,
                egui::os::OperatingSystem::Windows
            ),
            command.default_shortcut_label(platform)
        );
    }
    assert_eq!(
        Host::shortcut_label(
            &app,
            ShellCommand::KeyboardShortcuts.key(),
            platform,
            egui::os::OperatingSystem::Windows
        ),
        ""
    );
}

/// No View-menu row is drawn twice.
///
/// `Visibility options…` was listed in the viewport group and then emitted a
/// second time immediately after the loop, so the menu showed the same row
/// twice in a row with the same shortcut and the same enablement. A row
/// offered under another name in a symbol view is still drawn once there.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_view_menu_lists_each_viewport_row_exactly_once() {
    let entries = application_menu_entries(ApplicationMenu::View);
    for (view, app) in [
        ("schematic", title_test_app()),
        ("symbol", symbol_view_app()),
    ] {
        let rows = menu_pin(entries, &app);
        let mut seen = std::collections::BTreeSet::new();
        for row in &rows {
            let fields: Vec<&str> = row.trim_start().split(" | ").collect();
            if fields.len() >= 4 {
                assert!(
                    seen.insert(fields[1].to_owned()),
                    "{} is drawn twice in the {view} View menu: {rows:#?}",
                    fields[1]
                );
            }
        }
        // Display options are a schematic's: a symbol draws only itself.
        assert_eq!(
            seen.contains(DesignCommand::VisibilityOptions.key().as_str()),
            view == "schematic",
            "{rows:#?}"
        );
    }
}

const DESIGN_PLACEMENT_COMMANDS: [CommandKey; 13] = [
    DesignCommand::PlaceInstance.key(),
    DesignCommand::PlaceWire.key(),
    DesignCommand::PlaceBus.key(),
    DesignCommand::PlaceBusTap.key(),
    DesignCommand::PlaceJunction.key(),
    DesignCommand::PlaceLabel.key(),
    DesignCommand::PlaceProbe.key(),
    DesignCommand::PlacePin.key(),
    DesignCommand::PlaceText.key(),
    DesignCommand::PlaceRectangle.key(),
    DesignCommand::PlaceLine.key(),
    DesignCommand::PlacePolygon.key(),
    DesignCommand::PlaceArc.key(),
];
const SELECTION_EDIT_COMMANDS: [CommandKey; 6] = [
    DesignCommand::MoveSelection.key(),
    DesignCommand::StretchSelection.key(),
    DesignCommand::ArraySelection.key(),
    DesignCommand::ReplaceInstance.key(),
    DesignCommand::SwapToRSpiceSymbols.key(),
    DesignCommand::SelectionBulkEdit.key(),
];
const DESIGN_MANAGEMENT_COMMANDS: [CommandKey; 4] = [
    DesignCommand::CreateHierarchy.key(),
    DesignCommand::RenumberParts.key(),
    ShellCommand::ConfigurationSets.key(),
    DesignCommand::RuleSetup.key(),
];
const DESIGN_SHEET_COMMANDS: [SheetsCommand; 5] = [
    SheetsCommand::PreviousSheet,
    SheetsCommand::NextSheet,
    SheetsCommand::NewSheet,
    SheetsCommand::DuplicateSheet,
    SheetsCommand::DeleteSheet,
];

/// View > Grid draws one style at a time: its rows are radio items, the
/// drawn style's selected, and choosing one draws it; G still steps through
/// them.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_grid_rows_choose_the_drawn_style() {
    use egui::accesskit::{Role, Toggled};
    use rspice_app_state::state::GridStyle;

    let grid = application_menu_entries(ApplicationMenu::View)
        .iter()
        .find_map(|entry| match *entry {
            MenuEntry::Submenu {
                label: "Grid",
                entries,
                ..
            } => Some(entries),
            _ => None,
        })
        .expect("View has a Grid submenu");
    let mut app = title_test_app();
    app.state.workbench.workspace = Workspace::Design;
    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(MENU_OUTER_WIDTH, 720.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ctx, |ui| draw_menu_entries(ui, &app, grid));
        },
    );
    let nodes = output
        .platform_output
        .accesskit_update
        .expect("AccessKit Grid-menu tree")
        .nodes;
    let read = |label: &str| {
        nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .map(|(_, node)| (node.role(), node.toggled()))
            .unwrap_or_else(|| panic!("the Grid menu has no {label:?} row"))
    };
    assert_eq!(read("Dots"), (Role::MenuItemRadio, Some(Toggled::True)));
    assert_eq!(read("Lines"), (Role::MenuItemRadio, Some(Toggled::False)));
    assert_eq!(read("Off"), (Role::MenuItemRadio, Some(Toggled::False)));

    app.execute(DesignCommand::GridOff.key());
    assert_eq!(app.state.design.grid, GridStyle::Off);
    assert_eq!(app.checked(DesignCommand::GridOff.key()), Some(true));
    assert_eq!(app.checked(DesignCommand::GridDots.key()), Some(false));
    app.execute(DesignCommand::CycleGrid.key());
    assert_eq!(app.state.design.grid, GridStyle::Dots);
}

/// Undo and Redo name the step they take and Repeat the command it runs
/// again, so a reader knows what the row does before choosing it; with
/// nothing to name, each reads its plain label.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn undo_redo_and_repeat_name_what_they_act_on() {
    let mut app = title_test_app();
    let edit_rows = |app: &RSpiceApp| {
        shown_rows(ApplicationMenu::Edit, app)
            .into_iter()
            .take(3)
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    assert_eq!(edit_rows(&app), ["Undo", "Redo", "Repeat last command"]);

    assert!(
        app.state
            .model
            .schematic
            .with_undo("Place resistor", |schematic| {
                schematic.add_component(
                    rspice_app_state::state::ComponentType::Resistor,
                    rspice_app_state::state::Point::origin(),
                );
            })
    );
    assert_eq!(edit_rows(&app)[0], "Undo place resistor");

    app.execute(ids::UNDO);
    assert_eq!(edit_rows(&app)[1], "Redo place resistor");

    app.state.workbench.last_repeatable_command = Some("place-wire".to_owned());
    assert_eq!(edit_rows(&app)[2], "Repeat draw wire");
}

/// The symbol editor's Undo and Redo name the step they take, as the
/// schematic's do.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn symbol_undo_and_redo_name_the_step_they_take() {
    let mut app = symbol_view_app();
    let edit_rows = |app: &RSpiceApp| {
        shown_rows(ApplicationMenu::Edit, app)
            .into_iter()
            .take(2)
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    app.state.design.symbol.editor.select_shape(0);
    app.execute(ids::DELETE);
    assert_eq!(edit_rows(&app), ["Undo delete dot", "Redo"]);

    app.execute(ids::UNDO);
    assert_eq!(edit_rows(&app), ["Undo", "Redo delete dot"]);
}

/// A symbol has no drawing sheet: its View menu's Fit reads "Fit" and
/// frames the symbol, and the schematic's sheet and content fits are not
/// offered beside it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_symbol_view_fits_the_symbol_not_a_sheet() {
    let rows = menu_pin(
        application_menu_entries(ApplicationMenu::View),
        &symbol_view_app(),
    );
    assert!(
        rows.iter()
            .any(|row| row == "Fit | canvas-fit-sheet | F | on"),
        "{rows:#?}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.starts_with("Fit drawing sheet") || row.starts_with("Fit content")),
        "{rows:#?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with("Zoom box | zoom-box |") && row.ends_with("| on")),
        "{rows:#?}"
    );
}

/// Deselect all clears the selection Select all made, and is grey with
/// nothing selected.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deselect_all_clears_the_selection() {
    let mut app = title_test_app();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    assert_eq!(
        app.availability(ids::DESELECT_ALL),
        CommandAvailability::Disabled("nothing is selected")
    );
    app.execute(ids::SELECT_ALL);
    assert!(
        !app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .is_empty()
    );
    assert!(app.is_enabled(ids::DESELECT_ALL));

    app.execute(ids::DESELECT_ALL);
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .is_empty()
    );
    assert!(!app.is_enabled(ids::DESELECT_ALL));
}

/// One frame of what `draw` paints, returning the labels of the menu items
/// the platform sees and the label of the one with the keyboard focus.
#[cfg(not(target_arch = "wasm32"))]
fn menu_items_after_frame(
    ctx: &Context,
    events: Vec<egui::Event>,
    mut draw: impl FnMut(&mut Ui),
) -> (Vec<String>, Option<String>) {
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_440.0, 900.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| draw(ui));
        },
    );
    let update = output
        .platform_output
        .accesskit_update
        .expect("AccessKit menu tree");
    let label_of = |id| {
        update
            .nodes
            .iter()
            .find(|(node_id, _)| *node_id == id)
            .and_then(|(_, node)| node.label().map(str::to_owned))
    };
    let items = update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::MenuItem)
        .filter_map(|(_, node)| node.label().map(str::to_owned))
        .collect();
    (items, label_of(update.focus))
}

/// Rotate, Mirror, Align and Distribute were reachable only from the command
/// palette: no menu listed them (audit E-9, G-13). The Design menu's Arrange
/// row opens a submenu of all twelve. Right arrow walks into it with its
/// first row focused, Down steps one row, Enter runs the row, and Left arrow
/// walks back out onto Arrange.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_design_menu_arrange_submenu_reaches_every_arrange_command() {
    use rspice_app_state::state::{Component, ComponentType, Point};

    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = title_test_app();
    app.state.workbench.activate(Workspace::Design);
    let document = app.state.model.schematic.document_mut_for_test();
    document.components = vec![
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)),
        Component::new(2, ComponentType::Resistor, Point::new(200, 100)),
    ];
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_component(1);
    selection.select_component(2);
    let arrange = menu_entries::submenu_row_id("Arrange");
    let design_menu = Id::new((
        "workbench.title_menu.trigger",
        MenuTriggerKey::Application(ApplicationMenu::Design),
    ))
    .with("popup");
    // Arrange stands in the Design menu of every view but a Verilog-A one.
    let arrange_labels: Vec<&str> = application_menu_entries(ApplicationMenu::Design)
        .iter()
        .flat_map(|entry| match entry {
            MenuEntry::Only(_, entries) => entries.iter().collect::<Vec<_>>(),
            entry => vec![entry],
        })
        .find_map(|entry| match entry {
            MenuEntry::Submenu {
                label: "Arrange",
                entries,
                ..
            } => Some(listed_commands(entries)),
            _ => None,
        })
        .expect("the Design menu lists Arrange")
        .iter()
        .map(|command| command_registry().label(*command))
        .collect();
    assert_eq!(arrange_labels.len(), 17);
    let before = app.state.model.schematic.document().components[1].pos;
    let mut frame = |events| {
        menu_items_after_frame(&ctx, events, |ui| {
            menus(ui, &mut app, MenuProjection::All, 35.0);
        })
    };

    Popup::open_id(&ctx, design_menu);
    let (items, _) = frame(Vec::new());
    assert!(items.iter().any(|label| label == "Arrange"), "{items:?}");
    assert!(
        !items.iter().any(|label| label == "Align left"),
        "the submenu waits to be opened"
    );

    ctx.memory_mut(|memory| memory.request_focus(arrange));
    let _ = frame(Vec::new());
    let _ = frame(vec![title_key_event(Key::ArrowRight)]);
    let (items, focused) = frame(Vec::new());
    for label in &arrange_labels {
        assert!(
            items.iter().any(|item| item == label),
            "{label} in {items:?}"
        );
    }
    assert_eq!(focused.as_deref(), Some("Rotate clockwise"));

    let _ = frame(vec![title_key_event(Key::ArrowDown)]);
    let (_, focused) = frame(Vec::new());
    assert_eq!(focused.as_deref(), Some("Rotate counter-clockwise"));

    let _ = frame(vec![title_key_event(Key::ArrowLeft)]);
    let (items, focused) = frame(Vec::new());
    assert_eq!(focused.as_deref(), Some("Arrange"));
    assert!(
        !items.iter().any(|label| label == "Align left"),
        "Left arrow closes the submenu"
    );
    assert!(
        Popup::is_id_open(&ctx, design_menu),
        "the Design menu stays"
    );

    // Enter on a submenu row runs its command and closes the menus.
    let _ = frame(vec![title_key_event(Key::ArrowRight)]);
    let _ = frame(Vec::new());
    let _ = frame(vec![title_key_event(Key::Enter)]);
    let _ = frame(Vec::new());
    assert!(!Popup::is_id_open(&ctx, design_menu));
    assert_ne!(
        app.state.model.schematic.document().components[1].pos,
        before,
        "Rotate clockwise turned the selection"
    );
}

#[test]
fn upgraded_design_menu_commands_remain_palette_discoverable() {
    for key in DESIGN_PLACEMENT_COMMANDS
        .into_iter()
        .chain(DESIGN_MANAGEMENT_COMMANDS)
        .chain(SELECTION_EDIT_COMMANDS)
    {
        assert!(
            command_registry()
                .spec(key)
                .is_some_and(|spec| spec.flags.contains(CommandFlags::PALETTE_VISIBLE)),
            "{key:?}"
        );
    }
    for command in DESIGN_SHEET_COMMANDS {
        assert!(
            command
                .declared_spec()
                .flags
                .contains(CommandFlags::PALETTE_VISIBLE)
        );
    }
    assert!(
        DesignCommand::CreateHierarchy
            .declared_spec()
            .flags
            .contains(CommandFlags::PALETTE_VISIBLE)
    );
}

/// Every Verify row is a command the palette finds too.
#[test]
fn every_verify_row_is_in_the_palette() {
    let registry = command_registry();
    let rows = listed_commands(application_menu_entries(ApplicationMenu::Verify));
    for key in rows {
        assert!(
            registry
                .spec(key)
                .is_some_and(|spec| spec.flags.contains(CommandFlags::PALETTE_VISIBLE)),
            "{key:?} is not in the palette"
        );
        assert!(registry.order().contains(&key), "{key:?} is not ordered");
    }
}

/// A row offered only while it can run is left out, not greyed, while it
/// cannot; a submenu whose rows are all left out is left out with them.
#[test]
fn offered_rows_and_empty_submenus_are_left_out() {
    let app = RSpiceApp::test_instance();
    let rows = menu_entries::resolve_menu_rows(
        application_menu_entries(ApplicationMenu::Results),
        &app,
        rspice_app_state::state::command_catalog::CommandPlatform::Desktop,
        egui::os::OperatingSystem::Windows,
    );
    let view_as = rows
        .iter()
        .find_map(|row| match row {
            menu_entries::MenuRow::Submenu {
                label: "View as",
                rows,
                ..
            } => Some(rows),
            _ => None,
        })
        .expect("Results holds View as");
    assert!(!view_as.is_empty());
    for row in view_as {
        if let menu_entries::MenuRow::Command(row) = row {
            assert_eq!(
                row.availability,
                CommandAvailability::Hidden,
                "{}",
                row.label
            );
        }
    }
    assert!(
        menu_entries::visible_rows(&rows)
            .iter()
            .all(|row| !matches!(
                row,
                menu_entries::MenuRow::Submenu {
                    label: "View as",
                    ..
                }
            )),
        "View as would open on nothing"
    );
}

/// The menu row has to be exactly as honest as the command behind it: a project
/// whose plan never migrated to stable analysis identity gets an inert row that
/// names the reason, not a row that opens an empty dialog.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn simulate_menu_add_analysis_row_reports_the_commands_truthful_unavailable_reason() {
    let (availability, available) = rendered_simulate_menu_rows(true);
    assert_eq!(availability, CommandAvailability::Available);
    assert_eq!(
        simulate_menu_row_description(&available, SimulateCommand::AddAnalysis),
        Some(None),
        "an available Add analysis row must not describe itself as unavailable: {available:?}"
    );

    let (availability, disabled) = rendered_simulate_menu_rows(false);
    let CommandAvailability::Disabled(reason) = availability else {
        panic!("Add analysis stayed available with no stable analysis plan");
    };
    assert_eq!(
        simulate_menu_row_description(&disabled, SimulateCommand::AddAnalysis),
        Some(Some(reason.to_owned())),
        "the disabled row must name the command's own reason: {disabled:?}"
    );
}

/// With a symbol in front, Design places the symbol's own shapes, offers the
/// way back out of a symbol edited in place and saves the symbol; with a
/// Verilog-A view in front, it opens on the module's own commands and has
/// none of a drawing's. Rotate counter-clockwise turns a
/// symbol's selection as Rotate clockwise does: it was grey in every symbol.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn design_follows_the_view_in_front() {
    let veriloga = shown_rows(ApplicationMenu::Design, &veriloga_view_app())
        .into_iter()
        .map(|(label, _)| label)
        .collect::<Vec<_>>();
    // Format document follows Build settings once the module's editor holds
    // the keyboard; this app draws no editor, so the row stays hidden.
    assert!(
        veriloga.starts_with(&[
            "Compile Verilog-A/AMS".to_owned(),
            "Cancel Verilog-A/AMS compile".to_owned(),
            "Open symbol".to_owned(),
        ]),
        "{veriloga:?}"
    );
    assert!(veriloga[3].starts_with("Place in "), "{veriloga:?}");
    assert_eq!(veriloga[4], "Build settings…", "{veriloga:?}");
    // The drawing's own submenus and rows, by their whole labels: Place in
    // <schematic> is the module's.
    for drawing in ["Place", "Arrange", "Sheet", "Check cellview"] {
        assert!(
            !veriloga.iter().any(|label| label == drawing),
            "{drawing}: {veriloga:?}"
        );
    }
    let schematic = shown_rows(ApplicationMenu::Design, &title_test_app())
        .into_iter()
        .map(|(label, _)| label)
        .collect::<Vec<_>>();
    assert!(
        !schematic
            .iter()
            .any(|label| label == "Compile Verilog-A/AMS"),
        "{schematic:?}"
    );

    let mut app = symbol_view_app();
    let rotate_ccw = DesignCommand::RotateSelectionCounterClockwise.key();
    assert!(!app.is_enabled(rotate_ccw), "nothing is selected yet");
    app.execute(ids::SELECT_ALL);
    assert!(
        app.is_enabled(rotate_ccw),
        "Rotate counter-clockwise turns the symbol's selection"
    );
    app.execute(rotate_ccw);
    let turned = app
        .state
        .model
        .load_active_symbol_document()
        .expect("the symbol loads");
    assert_eq!(
        turned.body,
        [rspice_app_state::state::SymbolShape::Dot {
            center: rspice_app_state::state::Point::new(0, -20),
            radius: 2,
        }],
        "a quarter counter-clockwise about the origin"
    );
}

/// The commands of every row a reader sees in `menu`, its submenus' too.
fn shown_commands(menu: ApplicationMenu, app: &RSpiceApp) -> Vec<CommandKey> {
    fn walk(rows: &[menu_entries::MenuRow], into: &mut Vec<CommandKey>) {
        for row in menu_entries::visible_rows(rows) {
            match row {
                menu_entries::MenuRow::Command(row) => into.push(row.command),
                menu_entries::MenuRow::Submenu { rows, .. } => walk(rows, into),
                menu_entries::MenuRow::Separator => {}
            }
        }
    }
    let rows = menu_entries::resolve_menu_rows(
        application_menu_entries(menu),
        app,
        rspice_app_state::state::command_catalog::CommandPlatform::Desktop,
        egui::os::OperatingSystem::Windows,
    );
    let mut commands = Vec::new();
    walk(&rows, &mut commands);
    commands
}

/// A symbol view's menus show no row that can never run on a symbol: no
/// hierarchy, instance, net, find or display-options row, and no way back
/// to a parent sheet from a symbol open in its own view. A schematic keeps
/// every one of them.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_symbol_view_shows_no_row_that_cannot_run_on_a_symbol() {
    let schematic_only = [
        (ApplicationMenu::Edit, DesignCommand::ArraySelection.key()),
        (ApplicationMenu::Edit, DesignCommand::ReplaceInstance.key()),
        (
            ApplicationMenu::Edit,
            DesignCommand::SwapToRSpiceSymbols.key(),
        ),
        (
            ApplicationMenu::Edit,
            DesignCommand::SelectionBulkEdit.key(),
        ),
        (ApplicationMenu::Edit, DesignCommand::RenameSelection.key()),
        (ApplicationMenu::Edit, DesignCommand::ObjectProperties.key()),
        (ApplicationMenu::Edit, ids::FIND_IN_DESIGN),
        (ApplicationMenu::Edit, DesignCommand::FindReplace.key()),
        (ApplicationMenu::Edit, DesignCommand::FindNext.key()),
        (ApplicationMenu::Edit, DesignCommand::FindPrevious.key()),
        (
            ApplicationMenu::View,
            DesignCommand::VisibilityOptions.key(),
        ),
        (
            ApplicationMenu::Design,
            DesignCommand::DescendHierarchyDirect.key(),
        ),
        (
            ApplicationMenu::Design,
            DesignCommand::DescendHierarchy.key(),
        ),
        (
            ApplicationMenu::Design,
            DesignCommand::AscendHierarchy.key(),
        ),
        (
            ApplicationMenu::Design,
            DesignCommand::CreateHierarchy.key(),
        ),
        (ApplicationMenu::Design, ProjectCommand::CreateSymbol.key()),
        (
            ApplicationMenu::Design,
            DesignCommand::SymbolForSubcircuit.key(),
        ),
        (ApplicationMenu::Design, DesignCommand::RenumberParts.key()),
        (
            ApplicationMenu::Design,
            DesignCommand::CleanUpSchematic.key(),
        ),
        (ApplicationMenu::Design, DesignCommand::HighlightNet.key()),
        (
            ApplicationMenu::Design,
            DesignCommand::JoinCollinearWires.key(),
        ),
        (
            ApplicationMenu::Design,
            DesignCommand::ResetLabelPosition.key(),
        ),
    ];
    let symbol = symbol_view_app();
    let schematic = title_test_app();
    for (menu, command) in schematic_only {
        assert!(
            !shown_commands(menu, &symbol).contains(&command),
            "{command:?} is shown in a symbol's {menu:?} menu"
        );
        assert!(
            shown_commands(menu, &schematic).contains(&command),
            "{command:?} is missing from a schematic's {menu:?} menu"
        );
    }
    let design = shown_commands(ApplicationMenu::Design, &symbol);
    assert!(
        !design.contains(&DesignCommand::ExitSymbolInPlace.key()),
        "a symbol in its own view has no parent sheet to return to: {design:?}"
    );
    for kept in [
        DesignCommand::SymbolPinTool.key(),
        DesignCommand::RotateSelection.key(),
        DesignCommand::CheckCellview.key(),
    ] {
        assert!(
            design.contains(&kept),
            "{kept:?} left a symbol's Design menu"
        );
    }
    // Ctrl+F finds nothing in a symbol: its navigator has no search box.
    assert!(!symbol.is_enabled(ids::FIND_IN_DESIGN));
}

/// Annotate DC operating point shows the operating point on the schematic
/// while checked; unchecked, it puts back the layer the display options had
/// on, or leaves only the check marks when there was none.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn annotate_dc_operating_point_switches_the_schematic_annotation() {
    use rspice_app_state::state::SchematicAnnotationVisibility;
    let mut app = title_test_app();
    app.state.workbench.activate(Workspace::Design);
    let key = DesignCommand::AnnotateOperatingPoint.key();
    assert!(app.is_enabled(key));
    assert_eq!(app.checked(key), Some(true));
    app.execute(key);
    assert_eq!(
        app.state.design.schematic_visibility.annotations,
        SchematicAnnotationVisibility::ViolationsOnly
    );
    assert_eq!(app.checked(key), Some(false));
    app.execute(key);
    assert_eq!(
        app.state.design.schematic_visibility.annotations,
        SchematicAnnotationVisibility::OperatingPoint
    );

    // Hidden chosen in the display options comes back when the toggle that
    // replaced it goes off; so does it after the transient's.
    for toggle in [key, DesignCommand::AnnotateTransientVoltages.key()] {
        app.state.design.schematic_visibility.annotations = SchematicAnnotationVisibility::Hidden;
        app.execute(toggle);
        assert_ne!(
            app.state.design.schematic_visibility.annotations,
            SchematicAnnotationVisibility::Hidden
        );
        app.execute(toggle);
        assert_eq!(
            app.state.design.schematic_visibility.annotations,
            SchematicAnnotationVisibility::Hidden,
            "{toggle:?} off puts Hidden back"
        );
    }
}

/// Windows beside the main one are a desktop application's: the browser
/// and a tablet show one window, so Window offers no way to open, fill,
/// gather, recover or list them there. Workspace reaches all eight
/// workspaces, each by its Alt digit, in the digits' order.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn window_opens_and_gathers_windows_only_on_the_desktop_and_reaches_every_workspace() {
    use rspice_app_state::state::command_catalog::CommandPlatform;
    let app = title_test_app();
    let window = application_menu_entries(ApplicationMenu::Window);
    let gathers = |rows: &[String]| {
        rows.iter().any(|row| {
            [
                "New window\u{2026} |",
                "Move document to >",
                "Reattach document |",
                "Merge all windows\u{2026} |",
                "Recover off-screen windows\u{2026} |",
            ]
            .iter()
            .any(|label| row.starts_with(label))
        })
    };
    let os = egui::os::OperatingSystem::Windows;
    assert!(gathers(&menu_pin_for(
        window,
        &app,
        CommandPlatform::Desktop,
        os
    )));
    for platform in [CommandPlatform::Browser, CommandPlatform::Tablet] {
        let rows = menu_pin_for(window, &app, platform, os);
        assert!(!gathers(&rows), "{}: {rows:?}", platform.label());
    }

    let rows = menu_pin(window, &app);
    let workspaces = rows
        .iter()
        .skip_while(|row| *row != "Workspace >")
        .skip(1)
        .take_while(|row| row.starts_with("  "))
        .collect::<Vec<_>>();
    assert_eq!(workspaces.len(), 8, "{rows:?}");
    for (digit, row) in (1..).zip(&workspaces) {
        assert!(row.contains(&format!("| Alt+{digit} |")), "{row}");
    }
}

/// File ▸ Open recent lists the recent-files list as it stands, newest
/// first, projects by name, with the file's where it differs, and schematics
/// by file name, and ends in the launcher holding every project.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn open_recent_lists_the_recent_files_newest_first_then_all_projects() {
    use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
    let recent = |kind, path: &str| RecentFile {
        kind,
        path: std::path::PathBuf::from(path),
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
        project_name: String::new(),
    };
    let mut app = title_test_app();
    app.state.platform.recent_files = vec![
        recent(RecentKind::Project, "C:/work/amplifier.rsproj"),
        recent(RecentKind::Schematic, "C:/work/bias.rsch"),
        RecentFile {
            project_name: "Precision reference".to_owned(),
            ..recent(RecentKind::Project, "C:/work/filter.rsproj")
        },
    ];
    let rows = menu_pin(application_menu_entries(ApplicationMenu::File), &app);
    let start = rows
        .iter()
        .position(|row| row == "Open recent >")
        .expect("File lists Open recent");
    assert_eq!(
        rows[start + 1..start + 6],
        [
            "  amplifier | open-project |  | on",
            "  bias.rsch | open-project |  | on",
            "  Precision reference (filter.rsproj) | open-project |  | on",
            "  ---",
            "  All projects… | project-launcher | Ctrl+Shift+O | on",
        ]
    );
}

/// Run is grey only while the last Run is still starting: an unrunnable plan
/// stays enabled on purpose, so the run itself can say why it cannot start,
/// and a run going does not grey it, as a press waits behind it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_grey_run_row_says_the_last_run_is_still_starting() {
    let mut app = title_test_app();
    app.state.model.simulation.execution.trigger_simulation = true;
    assert_eq!(
        app.command_availability(SimulateCommand::Run.key()),
        CommandAvailability::Disabled("the last Run is still starting")
    );
    let rows = menu_pin(application_menu_entries(ApplicationMenu::Simulate), &app);
    assert!(
        rows.iter()
            .any(|row| row == "Run | start-run | F5 | off: the last Run is still starting"),
        "{rows:?}"
    );
}

/// A build with no cloud endpoints can never host a live session, publish or
/// sign in, so the File menu leaves these out instead of showing them
/// grey for good, and the rule that framed them goes with them.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_build_without_cloud_endpoints_leaves_out_what_needs_one() {
    let app = title_test_app();
    assert_eq!(
        app.cloud.account.availability(),
        rspice_app_cloud::services::cloud_account::CloudAccountAvailability::UnconfiguredBuild,
        "the test build pins no cloud endpoints"
    );
    for command in [
        CloudCommand::LiveSession,
        CloudCommand::Publish,
        CloudCommand::PublishedPages,
        CloudCommand::OpenFromWeb,
        CloudCommand::OpenFromCloud,
        CloudCommand::SaveToCloud,
        CloudCommand::CloudVersions,
        CloudCommand::AccountOrganization,
    ] {
        assert_eq!(
            app.command_availability(command.key()),
            CommandAvailability::Hidden
        );
    }
    let rows = menu_entries::resolve_menu_rows(
        application_menu_entries(ApplicationMenu::File),
        &app,
        rspice_app_state::state::command_catalog::CommandPlatform::Desktop,
        egui::os::OperatingSystem::Windows,
    );
    let shown = visible_row_names(&rows);
    let export = shown
        .iter()
        .position(|name| name == "Export")
        .expect("File lists the Export submenu");
    assert_eq!(
        shown[export + 1..export + 3],
        ["---", "Print…"],
        "{shown:?}"
    );
}

/// The rows that switch a state carry its mark, and the mark reads the
/// state the row flips: choosing a row always turns its mark over.
#[test]
fn switching_rows_are_checked_while_their_state_is_on() {
    let mut app = title_test_app();
    let switches = [
        ShellCommand::ToggleNavigator.key(),
        ShellCommand::ToggleInspector.key(),
        ShellCommand::ToggleConsole.key(),
        ResultsCommand::ShowPlot.key(),
        ShellCommand::ToggleFullScreen.key(),
        ResultsCommand::ToggleLinkedCursors.key(),
    ];
    for key in switches {
        assert!(Host::checked(&app, key).is_some(), "{key:?} reads no state");
    }
    assert_eq!(Host::checked(&app, ProjectCommand::Save.key()), None);
    assert_eq!(ShellCommand::ResetLayout.checked(&app), None);

    for command in [
        ShellCommand::ToggleNavigator,
        ShellCommand::ToggleInspector,
        ShellCommand::ToggleConsole,
    ] {
        let before = command.checked(&app).expect("a switch");
        app.execute_command_key(command.key());
        assert_eq!(
            command.checked(&app),
            Some(!before),
            "choosing {command:?} did not turn its mark over"
        );
    }

    for on in [true, false] {
        if on {
            app.state.workbench.show_plot_page();
        } else {
            app.state.workbench.collapse_dock();
        }
        app.state.workbench.full_screen_presentation = on;
        app.state.results.results.session.linked_cursors = on;
        for key in [
            ResultsCommand::ShowPlot.key(),
            ShellCommand::ToggleFullScreen.key(),
            ResultsCommand::ToggleLinkedCursors.key(),
        ] {
            assert_eq!(Host::checked(&app, key), Some(on), "{key:?}");
        }
    }
}

/// A switching row reads to a screen reader as a checkable menu item with
/// its state, and the check is painted where the icon would be; any other
/// row stays a plain menu item.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn switching_rows_read_as_checkable_menu_items_with_their_state() {
    use egui::accesskit::{Role, Toggled};

    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = title_test_app();
    app.state.workbench.navigator_visible = true;
    app.state.workbench.inspector_visible = false;
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(MENU_OUTER_WIDTH, 720.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ctx, |ui| {
                    draw_menu_entries(ui, &app, application_menu_entries(ApplicationMenu::View))
                });
        },
    );
    let nodes = output
        .platform_output
        .accesskit_update
        .expect("AccessKit View-menu tree")
        .nodes;
    let read = |label: &str| {
        nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .map(|(_, node)| (node.role(), node.toggled()))
            .unwrap_or_else(|| panic!("the View menu has no {label:?} row"))
    };
    assert_eq!(
        read("Navigator"),
        (Role::MenuItemCheckBox, Some(Toggled::True))
    );
    assert_eq!(
        read("Inspector"),
        (Role::MenuItemCheckBox, Some(Toggled::False))
    );
    assert_eq!(
        read("Show plot"),
        (Role::MenuItemCheckBox, Some(Toggled::False))
    );
    assert_eq!(read("Display options…"), (Role::MenuItem, None));
}

/// The labels of the command and submenu rows `menu` shows for `app`, in
/// order, and whether each one can be chosen.
#[cfg(not(target_arch = "wasm32"))]
fn shown_rows(menu: ApplicationMenu, app: &RSpiceApp) -> Vec<(String, bool)> {
    let rows = menu_entries::resolve_menu_rows(
        application_menu_entries(menu),
        app,
        rspice_app_state::state::command_catalog::CommandPlatform::Desktop,
        egui::os::OperatingSystem::Windows,
    );
    menu_entries::visible_rows(&rows)
        .into_iter()
        .filter_map(|row| match row {
            menu_entries::MenuRow::Command(row) => {
                Some((row.label.to_string(), row.availability.is_available()))
            }
            menu_entries::MenuRow::Submenu { label, .. } => Some(((*label).to_owned(), true)),
            menu_entries::MenuRow::Separator => None,
        })
        .collect()
}

/// A greyed row takes the keyboard focus like any other, so Down walks
/// every row a reader can see and a screen reader hears why a row is grey.
/// Enter on a greyed row does nothing: the menu stays open on it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_keyboard_walks_greyed_rows_and_enter_on_one_does_nothing() {
    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = title_test_app();
    let results_menu = Id::new((
        "workbench.title_menu.trigger",
        MenuTriggerKey::Application(ApplicationMenu::Results),
    ))
    .with("popup");
    let shown = shown_rows(ApplicationMenu::Results, &app);
    let grey_index = shown
        .iter()
        .position(|(_, enabled)| !enabled)
        .expect("the Results menu has a grey row without results");
    let grey = shown[grey_index].0.clone();
    let mut frame = |events| {
        menu_items_after_frame(&ctx, events, |ui| {
            menus(ui, &mut app, MenuProjection::All, 35.0);
        })
    };

    Popup::open_id(&ctx, results_menu);
    let _ = frame(Vec::new());
    let mut walked = Vec::new();
    for _ in &shown {
        let _ = frame(vec![title_key_event(Key::ArrowDown)]);
        let (_, focused) = frame(Vec::new());
        walked.push(focused.expect("a row has the focus"));
    }
    assert_eq!(
        walked,
        shown
            .iter()
            .map(|(label, _)| label.clone())
            .collect::<Vec<_>>()
    );

    let _ = frame(vec![title_key_event(Key::Home)]);
    for _ in 0..grey_index {
        let _ = frame(Vec::new());
        let _ = frame(vec![title_key_event(Key::ArrowDown)]);
    }
    let (_, focused) = frame(Vec::new());
    assert_eq!(focused.as_deref(), Some(grey.as_str()));
    let _ = frame(vec![title_key_event(Key::Enter)]);
    let (_, focused) = frame(Vec::new());
    assert!(
        Popup::is_id_open(&ctx, results_menu),
        "Enter on {grey:?} closed the menu"
    );
    assert_eq!(focused.as_deref(), Some(grey.as_str()));
}

/// A greyed row says why it is grey beside the menu when the keyboard
/// reaches it and when it is tapped, not only under a resting pointer: the
/// reason was a hover tooltip, which shows for neither.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_greyed_row_says_why_under_the_keyboard_focus_and_a_tap() {
    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = title_test_app();
    let results_menu = Id::new((
        "workbench.title_menu.trigger",
        MenuTriggerKey::Application(ApplicationMenu::Results),
    ))
    .with("popup");
    let rows = menu_entries::resolve_menu_rows(
        application_menu_entries(ApplicationMenu::Results),
        &app,
        rspice_app_state::state::command_catalog::CommandPlatform::Desktop,
        egui::os::OperatingSystem::Windows,
    );
    let (grey_index, grey, reason) = menu_entries::visible_rows(&rows)
        .into_iter()
        .filter(|row| !matches!(row, menu_entries::MenuRow::Separator))
        .enumerate()
        .find_map(|(index, row)| match row {
            menu_entries::MenuRow::Command(row) => match row.availability {
                CommandAvailability::Disabled(reason) => {
                    let mut letters = reason.chars();
                    let first = letters.next().expect("a reason").to_uppercase();
                    let reason = first.chain(letters).collect::<String>();
                    Some((index, row.label.to_string(), reason))
                }
                _ => None,
            },
            _ => None,
        })
        .expect("the Results menu has a grey row without results");
    // One frame: the words the window's labels say, the focused row and
    // where each menu row is.
    let mut frame = |events| {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_440.0, 900.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    menus(ui, &mut app, MenuProjection::All, 35.0);
                });
            },
        );
        let update = output
            .platform_output
            .accesskit_update
            .expect("AccessKit menu tree");
        let said = update
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::accesskit::Role::Label)
            .filter_map(|(_, node)| node.value().map(str::to_owned))
            .collect::<Vec<_>>();
        let focused = update
            .nodes
            .iter()
            .find(|(id, _)| *id == update.focus)
            .and_then(|(_, node)| node.label().map(str::to_owned));
        let rows = update
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::accesskit::Role::MenuItem)
            .filter_map(|(_, node)| {
                let bounds = node.bounds()?;
                Some((
                    node.label()?.to_owned(),
                    Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                ))
            })
            .collect::<Vec<_>>();
        (said, focused, rows)
    };

    Popup::open_id(&ctx, results_menu);
    let (said, _, _) = frame(Vec::new());
    assert!(
        !said.contains(&reason),
        "{reason:?} said before anything asked"
    );
    for _ in 0..=grey_index {
        let _ = frame(vec![title_key_event(Key::ArrowDown)]);
    }
    let (said, focused, _) = frame(Vec::new());
    assert_eq!(focused.as_deref(), Some(grey.as_str()));
    assert!(
        said.contains(&reason),
        "the focused {grey:?} does not say {reason:?}: {said:?}"
    );

    let _ = frame(vec![title_key_event(Key::Escape)]);
    Popup::open_id(&ctx, results_menu);
    let (said, focused, rows) = frame(Vec::new());
    assert_ne!(focused.as_deref(), Some(grey.as_str()));
    assert!(
        !said.contains(&reason),
        "{reason:?} said after the menu reopened"
    );
    let at = rows
        .iter()
        .find(|(label, _)| *label == grey)
        .map(|(_, rect)| rect.center())
        .expect("the grey row is drawn");
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let _ = frame(vec![egui::Event::PointerMoved(at), button(true)]);
    let _ = frame(vec![button(false), egui::Event::PointerGone]);
    let (said, _, _) = frame(Vec::new());
    assert!(
        Popup::is_id_open(&ctx, results_menu),
        "a tap on {grey:?} closed the menu"
    );
    assert!(
        said.contains(&reason),
        "a tap on {grey:?} does not say {reason:?}: {said:?}"
    );
}

/// A menu whose rows are all grey still answers Down, End, Home,
/// type-to-find and Escape. It answered none of them: the keys stepped only
/// among enabled rows and gave up when there were none.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_menu_of_greyed_rows_still_answers_its_keys() {
    let ctx = title_test_ctx();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = title_test_app();
    app.state.close_project_session();
    let (menu, shown) = ALL_MENUS
        .into_iter()
        .map(|menu| (menu, shown_rows(menu, &app)))
        .find(|(_, rows)| rows.len() > 2 && rows.iter().all(|(_, enabled)| !enabled))
        .expect("some menu is all grey with no project open");
    let labels = shown
        .iter()
        .map(|(label, _)| label.as_str())
        .collect::<Vec<_>>();
    let trigger = Id::new((
        "workbench.title_menu.trigger",
        MenuTriggerKey::Application(menu),
    ));
    let popup = trigger.with("popup");
    let mut frame = |events| {
        menu_items_after_frame(&ctx, events, |ui| {
            menus(ui, &mut app, MenuProjection::All, 35.0);
        })
    };
    // One frame carries the event, the next shows where the focus went.
    let mut press = |events: Vec<egui::Event>| {
        let _ = frame(events);
        frame(Vec::new()).1
    };
    let key = |key| vec![title_key_event(key)];

    Popup::open_id(&ctx, popup);
    let _ = press(Vec::new());
    assert_eq!(press(key(Key::ArrowDown)).as_deref(), Some(labels[0]));
    assert_eq!(press(key(Key::ArrowDown)).as_deref(), Some(labels[1]));
    assert_eq!(press(key(Key::End)).as_deref(), labels.last().copied());
    assert_eq!(press(key(Key::Home)).as_deref(), Some(labels[0]));
    let letter = labels[1]
        .chars()
        .next()
        .expect("a label")
        .to_lowercase()
        .to_string();
    let found = labels
        .iter()
        .cycle()
        .skip(1)
        .take(labels.len())
        .find(|label| label.to_lowercase().starts_with(&letter))
        .copied();
    assert_eq!(
        press(vec![egui::Event::Text(letter.clone())]).as_deref(),
        found,
        "typing {letter:?} in {labels:?}"
    );
    assert_eq!(press(key(Key::Escape)).as_deref(), Some(menu.label()));
    assert!(!Popup::is_id_open(&ctx, popup), "Escape closes {menu:?}");
}

/// Escape in an open menu gives the keyboard back to the field that had it
/// before the menu was opened with the pointer. It went to the menu's title.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn escape_in_a_menu_gives_the_keyboard_back_to_the_field_that_had_it() {
    let ctx = title_test_ctx();
    ctx.enable_accesskit();
    let mut app = title_test_app();
    let field = Id::new("a field under the title bar");
    let mut text = String::new();
    let mut frame = |events| {
        let _ = menu_items_after_frame(&ctx, events, |ui| {
            menus(ui, &mut app, MenuProjection::All, 35.0);
            ui.add(egui::TextEdit::singleline(&mut text).id(field));
        });
        ctx.read_response(Id::new((
            "workbench.title_menu.trigger",
            MenuTriggerKey::Application(ApplicationMenu::File),
        )))
        .expect("File is drawn")
        .rect
        .center()
    };
    let at = frame(Vec::new());
    ctx.memory_mut(|memory| memory.request_focus(field));
    let _ = frame(Vec::new());
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let _ = frame(vec![egui::Event::PointerMoved(at), button(true)]);
    let _ = frame(vec![button(false)]);
    let _ = frame(vec![title_key_event(Key::ArrowDown)]);
    assert_ne!(ctx.memory(|memory| memory.focused()), Some(field));
    let _ = frame(vec![title_key_event(Key::Escape)]);
    let _ = frame(Vec::new());
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(field));
}

/// The title bar in a window of `size`, laid out as the shell lays it out.
#[cfg(not(target_arch = "wasm32"))]
struct TitleBarWindow {
    ctx: Context,
    app: RSpiceApp,
    size: egui::Vec2,
}

#[cfg(not(target_arch = "wasm32"))]
impl TitleBarWindow {
    fn new(size: egui::Vec2) -> Self {
        let ctx = title_test_ctx();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            app: title_test_app(),
            size,
        }
    }

    /// One frame carrying `events`, and the labelled AccessKit nodes it
    /// published with their bounds.
    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::accesskit::Role, Rect)> {
        let size = self.size;
        let app = &mut self.app;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ui| {
                let layout = LayoutSpec::resolve(size.x, size.y, &app.state.workbench);
                show(ui, app, layout);
            },
        );
        output
            .platform_output
            .accesskit_update
            .expect("AccessKit title-bar tree")
            .nodes
            .into_iter()
            .filter_map(|(_, node)| {
                let bounds = node.bounds()?;
                Some((
                    node.label()?.to_owned(),
                    node.role(),
                    Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                ))
            })
            .collect()
    }

    /// Frames until a just-opened popup has settled its size.
    fn settle(&mut self) -> Vec<(String, egui::accesskit::Role, Rect)> {
        let mut nodes = Vec::new();
        for _ in 0..3 {
            nodes = self.frame(Vec::new());
        }
        nodes
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_menu_row(role: egui::accesskit::Role) -> bool {
    matches!(
        role,
        egui::accesskit::Role::MenuItem | egui::accesskit::Role::MenuItemCheckBox
    )
}

/// At every desktop width above 820 pt the bar shows all eleven menus in
/// order, clear of the buttons at its right, and each opens onto every row
/// it holds, on screen. At 821 to 1360 pt the bar used to hide the last
/// three to six menus behind an overflow.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_menu_is_reachable_on_the_bar_at_every_desktop_width() {
    for width in [821.0, 1_021.0, 1_280.0, 1_440.0] {
        let mut window = TitleBarWindow::new(egui::vec2(width, 900.0));
        let nodes = window.settle();
        let triggers = ALL_MENUS
            .into_iter()
            .map(|menu| {
                nodes
                    .iter()
                    .find(|(label, role, rect)| {
                        label == menu.label() && is_menu_row(*role) && rect.top() < 40.0
                    })
                    .map(|(_, _, rect)| *rect)
                    .unwrap_or_else(|| panic!("{width} pt: the bar has no {menu:?} menu"))
            })
            .collect::<Vec<_>>();
        let cluster_left = nodes
            .iter()
            .filter(|(label, _, _)| {
                ["Search and run a command", "Open preferences"].contains(&label.as_str())
            })
            .map(|(_, _, rect)| rect.left())
            .fold(f32::INFINITY, f32::min);
        assert!(
            cluster_left.is_finite(),
            "{width} pt: no right-hand buttons"
        );
        for pair in triggers.windows(2) {
            assert!(
                pair[0].right() <= pair[1].left() + 0.5,
                "{width} pt: {pair:?}"
            );
        }
        let last = triggers.last().expect("eleven menus");
        assert!(
            last.right() <= cluster_left,
            "{width} pt: Help ends at {} under the buttons from {cluster_left}",
            last.right()
        );

        for menu in ALL_MENUS {
            let popup = Id::new((
                "workbench.title_menu.trigger",
                MenuTriggerKey::Application(menu),
            ))
            .with("popup");
            Popup::open_id(&window.ctx, popup);
            let nodes = window.settle();
            for (label, _) in shown_rows(menu, &window.app) {
                assert!(
                    nodes.iter().any(|(drawn, role, rect)| {
                        *drawn == label
                            && is_menu_row(*role)
                            && rect.top() >= 35.0
                            && rect.left() >= 0.0
                            && rect.right() <= width + 0.5
                    }),
                    "{width} pt: {menu:?} does not show {label:?} on screen"
                );
            }
        }
    }
}

/// What a reader sees of `rows`: each row's label, `---` for a rule.
#[cfg(not(target_arch = "wasm32"))]
fn visible_row_names(rows: &[menu_entries::MenuRow]) -> Vec<String> {
    menu_entries::visible_rows(rows)
        .into_iter()
        .map(|row| match row {
            menu_entries::MenuRow::Command(row) => row.label.to_string(),
            menu_entries::MenuRow::Separator => "---".to_owned(),
            menu_entries::MenuRow::Submenu { label, .. } => (*label).to_owned(),
        })
        .collect()
}
