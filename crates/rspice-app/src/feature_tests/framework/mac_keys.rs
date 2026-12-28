//! The keys of a Mac: which each command has, and what they do.

use std::collections::BTreeSet;
use std::time::Duration;

use egui::os::OperatingSystem;
use egui::{Event, Key, Modifiers};
use rspice_app_state::state::ViewType;
use rspice_app_state::state::command_catalog::{CommandKey, CommandPlatform};
use rspice_app_state::state::shortcuts::{
    ShortcutPreferences, ShortcutStroke, shortcut_contexts_overlap,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app_state::session::shortcuts::ShortcutInputSnapshot;
use rspice_app_workbench::workbench::app_state::session::shortcuts::resolver::{
    ShortcutEnvironment, ShortcutResolverState,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;

use crate::workbench::commands::vocabulary::{CommandRegistry, ShellCommand, command_registry};

/// Command, as macOS reports it.
const COMMAND: Modifiers = Modifiers {
    alt: false,
    ctrl: false,
    shift: false,
    mac_cmd: true,
    command: true,
};
const CONTROL: Modifiers = Modifiers::CTRL;

/// Every stroke bound on `platform` and the command it runs.
fn bound(platform: CommandPlatform) -> Vec<(CommandKey, ShortcutStroke)> {
    let profile = ShortcutPreferences::default();
    command_registry()
        .ordered()
        .flat_map(|spec| {
            profile
                .effective_bindings(&CommandRegistry, spec.key)
                .into_iter()
                .filter(|binding| binding.supports(platform))
                .map(|binding| (spec.key, binding.sequence().strokes()[0]))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The pairs of commands that can be asked for at once with one key.
fn sharing(platform: CommandPlatform) -> BTreeSet<(&'static str, &'static str)> {
    use rspice_app_state::state::command_catalog::CommandCatalog as _;
    let bound = bound(platform);
    let context = |key| CommandRegistry.context(key).expect("a command's context");
    let mut pairs = BTreeSet::new();
    for (index, (left, stroke)) in bound.iter().enumerate() {
        for (right, other) in &bound[index + 1..] {
            if stroke == other && shortcut_contexts_overlap(context(*left), context(*right)) {
                pairs.insert((left.as_str(), right.as_str()));
            }
        }
    }
    pairs
}

/// A Mac's own keys make no two commands share one that do not on Windows,
/// where the few that do are told apart by what is selected.
#[test]
fn no_two_commands_share_a_key_on_a_mac_alone() {
    let windows = sharing(CommandPlatform::Desktop);
    let browser = sharing(CommandPlatform::Browser);
    assert_eq!(
        sharing(CommandPlatform::Mac)
            .difference(&windows)
            .collect::<Vec<_>>(),
        Vec::<&(&str, &str)>::new()
    );
    assert_eq!(
        sharing(CommandPlatform::MacBrowser)
            .difference(&browser)
            .collect::<Vec<_>>(),
        Vec::<&(&str, &str)>::new()
    );
}

/// macOS switches applications, hides them, opens Spotlight and shows the
/// desktop on these; Command+Q quits and Command+M minimizes, and nothing
/// else.
#[test]
fn no_command_is_bound_to_a_key_macos_keeps() {
    let command = |key, alt, shift| ShortcutStroke::new(key, true, alt, shift);
    let control = |key, shift| ShortcutStroke::new(key, false, false, shift).with_control();
    let kept = [
        command(Key::Tab, false, false),
        command(Key::Tab, false, true),
        command(Key::Backtick, false, false),
        command(Key::H, false, false),
        command(Key::H, true, false),
        command(Key::Space, false, false),
        command(Key::Space, true, false),
        command(Key::F5, false, false),
        control(Key::Space, false),
        control(Key::ArrowLeft, false),
        control(Key::ArrowRight, false),
        control(Key::ArrowUp, false),
        control(Key::ArrowDown, false),
        ShortcutStroke::new(Key::F11, false, false, false),
    ];
    for platform in [CommandPlatform::Mac, CommandPlatform::MacBrowser] {
        for stroke in kept {
            assert!(!stroke.reaches(platform), "{stroke:?} on {platform:?}");
        }
        for (key, stroke) in bound(platform) {
            assert!(
                stroke.reaches(platform),
                "{} on {} {platform:?}",
                key.as_str(),
                stroke.display_label_for(OperatingSystem::Mac)
            );
        }
    }
    let owners = |stroke| {
        bound(CommandPlatform::Mac)
            .into_iter()
            .filter(|(_, bound)| *bound == stroke)
            .map(|(key, _)| key)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        owners(command(Key::Q, false, false)),
        [ShellCommand::Exit.key()]
    );
    assert_eq!(
        owners(command(Key::M, false, false)),
        [ShellCommand::MinimizeWindow.key()]
    );
}

fn press(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

/// The command `key` runs on `platform`, on the sheet.
fn resolve(platform: CommandPlatform, key: Key, modifiers: Modifiers) -> Option<CommandKey> {
    ShortcutResolverState::default()
        .resolve(
            &ShortcutInputSnapshot::from_events_for_test(&[press(key, modifiers)], false),
            &ShortcutPreferences::default(),
            &CommandRegistry,
            platform,
            ShortcutEnvironment {
                workspace: Workspace::Design,
                active_view: Some(ViewType::Schematic),
                canvas_focus: true,
                source_editor_focus: false,
            },
            Duration::ZERO,
            |_| true,
        )
        .command
}

/// Control and Command are two keys: Control+Tab is the next document, and
/// neither runs what the other is bound to.
#[test]
fn control_is_not_command_on_a_mac() {
    let mac = |key, modifiers| resolve(CommandPlatform::Mac, key, modifiers);
    assert_eq!(
        mac(Key::Tab, CONTROL),
        Some(ShellCommand::NextDocument.key())
    );
    assert_eq!(mac(Key::Tab, COMMAND), None);
    assert_eq!(mac(Key::K, COMMAND), Some(ids::COMMAND_PALETTE));
    assert_eq!(mac(Key::K, CONTROL), None);
    assert_eq!(mac(Key::Enter, COMMAND), Some(ids::RUN_SIMULATION));
    assert_eq!(mac(Key::F5, Modifiers::NONE), Some(ids::RUN_SIMULATION));
    assert_eq!(
        resolve(
            CommandPlatform::Desktop,
            Key::Enter,
            Modifiers {
                ctrl: true,
                ..Modifiers::COMMAND
            }
        ),
        None
    );
}
