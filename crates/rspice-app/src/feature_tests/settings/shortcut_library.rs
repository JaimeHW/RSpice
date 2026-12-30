//! The shortcut library in use over a whole application.

use crate::workbench::app_state::AppState;
use crate::workbench::commands::vocabulary::CommandRegistry;
use rspice_app_settings::workbench::app_state::session::shortcut_library::*;
use rspice_app_settings::workbench::shortcuts::library_persistence::PersistedShortcutProfileLibrary;
use rspice_app_state::state::command_catalog::CommandPlatform;
use rspice_app_state::state::shortcuts::{ShortcutBindingSlot, ShortcutSequence, ShortcutStroke};
use rspice_app_workbench::workbench::app_state::session::shortcuts::{
    ShortcutEnvironment, ShortcutInputSnapshot,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::framework::requests::ResetShortcutResolver;

#[test]
fn unacknowledged_completion_blocks_reentrant_publication() {
    let mut state = AppState::default();
    state
        .shortcut_library_parts()
        .enable_volatile_test_shortcut_persistence();
    let predecessor = state
        .settings
        .shortcut_library_persistence
        .persisted()
        .expect("volatile predecessor")
        .clone();
    state.settings.shortcut_library_persistence = ShortcutLibraryPersistenceRuntime::Ready {
        persisted: Box::new(predecessor),
        publication_completion: Some(Ok(())),
        volatile_test: true,
    };
    let before = state.model.preferences.shortcut_profiles().clone();
    let mut candidate = before.clone();
    candidate
        .insert_named_preset(
            "Reentrant candidate",
            rspice_app_state::state::shortcuts::ShortcutPreferences::default(),
            false,
        )
        .unwrap();

    let error = state
        .shortcut_library_parts()
        .publish_shortcut_library_candidate(&candidate, &egui::Context::default())
        .unwrap_err();

    assert!(error.contains("awaiting acknowledgement"));
    assert_eq!(state.model.preferences.shortcut_profiles(), &before);
    assert!(
        state
            .shortcut_library_parts()
            .shortcut_library_publication_completion_pending()
    );
}

/// Type one stroke with the primary modifier, `at` into the session, and
/// answer the command the resolver dispatches for it.
fn type_stroke(
    state: &mut AppState,
    key: egui::Key,
    at: std::time::Duration,
) -> Option<rspice_app_state::state::command_catalog::CommandKey> {
    let press = egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            command: true,
            ctrl: true,
            ..egui::Modifiers::NONE
        },
    };
    let profile = state.model.preferences.shortcuts().clone();
    state
        .shortcut_resolver
        .resolve(
            &ShortcutInputSnapshot::from_events_for_test(&[press], false),
            &profile,
            &CommandRegistry,
            CommandPlatform::Desktop,
            ShortcutEnvironment {
                workspace: rspice_app_state::workbench::workspace::Workspace::Design,
                active_view: Some(rspice_app_state::state::ViewType::Schematic),
                canvas_focus: false,
                source_editor_focus: false,
            },
            at,
            |_| true,
        )
        .command
}

/// A session whose library binds Command palette to Ctrl+K, Ctrl+P, kept
/// in a store a test may write, with Ctrl+K already typed: Ctrl+P would
/// complete the chord.
fn with_half_typed_chord() -> AppState {
    let mut state = AppState::default();
    state
        .model
        .preferences
        .shortcuts_mut()
        .unwrap()
        .set_binding(
            &CommandRegistry,
            ids::COMMAND_PALETTE,
            ShortcutBindingSlot::Primary,
            vec![CommandPlatform::Desktop],
            Some(
                ShortcutSequence::new(vec![
                    ShortcutStroke::new(egui::Key::K, true, false, false),
                    ShortcutStroke::new(egui::Key::P, true, false, false),
                ])
                .unwrap(),
            ),
        )
        .unwrap();
    state
        .shortcut_library_parts()
        .enable_volatile_test_shortcut_persistence();
    assert_eq!(
        type_stroke(&mut state, egui::Key::K, std::time::Duration::ZERO),
        None,
        "the first stroke of the chord waits for the second"
    );
    state
}

/// Ctrl+P, typed after the library changed, and what it would have done
/// had the resolver kept the chord begun under the previous library.
fn complete_the_chord(state: &mut AppState) {
    let later = std::time::Duration::from_millis(100);
    let mut kept = state.clone();
    assert_eq!(
        type_stroke(&mut kept, egui::Key::P, later),
        Some(ids::COMMAND_PALETTE),
        "with the chord kept, the second stroke completes it"
    );
    assert!(
        state
            .workbench
            .outbox
            .peek::<ResetShortcutResolver>()
            .is_some(),
        "putting a library in use asks for the reset"
    );
    state.take_shortcut_resolver_reset();
    assert!(
        state
            .workbench
            .outbox
            .peek::<ResetShortcutResolver>()
            .is_none()
    );
    let mut fresh = state.clone();
    fresh.shortcut_resolver = Default::default();
    let answered = type_stroke(state, egui::Key::P, later);
    assert_ne!(
        answered,
        Some(ids::COMMAND_PALETTE),
        "the chord begun under the previous library does not complete"
    );
    assert_eq!(
        answered,
        type_stroke(&mut fresh, egui::Key::P, later),
        "Ctrl+P is read on its own, as a resolver with nothing typed reads it"
    );
}

/// Whatever puts a library in use resets the resolver before the next
/// shortcut is resolved: a publication the Preferences dialog makes, and
/// the library a launch restores from its store. The library in use keeps
/// its active profile, so only the reset drops the half-typed chord.
#[test]
fn a_library_put_in_use_resets_the_resolver_before_the_next_shortcut() {
    let mut published = with_half_typed_chord();
    let mut candidate = published.model.preferences.shortcut_profiles().clone();
    candidate
        .insert_named_preset(
            "Another preset",
            rspice_app_state::state::shortcuts::ShortcutPreferences::default(),
            false,
        )
        .unwrap();
    assert!(matches!(
        published
            .shortcut_library_parts()
            .publish_shortcut_library_candidate(&candidate, &egui::Context::default()),
        Ok(ShortcutLibraryPublication::Published)
    ));
    complete_the_chord(&mut published);

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut restored = with_half_typed_chord();
        let library = restored.model.preferences.shortcut_profiles().clone();
        restored
            .shortcut_library_parts()
            .install_shortcut_library_startup(NativeOrBrowserStartup::Native(
                rspice_app_settings::workbench::shortcuts::library_persistence::ShortcutProfileLibraryStartup::Ready {
                    persisted: Box::new(PersistedShortcutProfileLibrary::test_snapshot(
                        library, 2,
                    )),
                    initialized_from_session: false,
                },
            ));
        complete_the_chord(&mut restored);
    }
}

/// Two windows on one store: the second to save is told that the first did,
/// keeps its draft with the first one's changes in it, and can save again;
/// the first then takes up the second one's.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_shortcut_saved_in_another_window_is_kept_when_this_one_saves() {
    use crate::feature_tests::settings::preferences_dialogs;
    use rspice_app_settings::workbench::app::dialogs::preferences::shortcut_preferences::commit_editor;
    use rspice_app_settings::workbench::shortcuts::library_persistence::{
        NATIVE_FILENAME, keep_shortcuts_in,
    };

    let folder = std::env::temp_dir().join(format!("rspice-shortcuts-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).unwrap();
    keep_shortcuts_in(folder.join(NATIVE_FILENAME));
    let ctx = egui::Context::default();
    let window = || {
        let mut state = AppState::default();
        state
            .shortcut_library_parts()
            .initialize_shortcut_library_persistence(&ctx);
        let live = state.model.preferences.shortcuts().clone();
        state.settings.shortcut_editor.open(&live);
        state
    };
    let bind = |state: &mut AppState, command, key| {
        let draft = state.settings.shortcut_editor.draft.as_mut().unwrap();
        draft
            .set_binding(
                &CommandRegistry,
                command,
                ShortcutBindingSlot::Primary,
                vec![CommandPlatform::Desktop],
                Some(ShortcutSequence::single(ShortcutStroke::new(
                    key, false, false, false,
                ))),
            )
            .unwrap();
    };
    let keys = |state: &AppState| {
        let profile = state.model.preferences.shortcuts();
        [ids::SAVE, ids::COMMAND_PALETTE].map(|command| {
            profile.resolved_label(
                &CommandRegistry,
                command,
                CommandPlatform::Desktop,
                egui::os::OperatingSystem::Windows,
            )
        })
    };
    let (mut one, mut other) = (window(), window());

    bind(&mut one, ids::SAVE, egui::Key::F13);
    commit_editor(&ctx, &mut preferences_dialogs(&mut one));
    assert!(!one.settings.shortcut_editor.open, "saved");

    bind(&mut other, ids::COMMAND_PALETTE, egui::Key::F14);
    commit_editor(&ctx, &mut preferences_dialogs(&mut other));
    assert!(other.settings.shortcut_editor.open, "the draft stays");
    let refusal = other.settings.shortcut_editor.error_summary.clone();
    assert!(
        refusal.is_some_and(|text| text.contains("another RSpice window")),
        "the reader is told"
    );
    assert_eq!(keys(&other)[0], "F13", "what was saved is in use here");
    commit_editor(&ctx, &mut preferences_dialogs(&mut other));
    assert!(!other.settings.shortcut_editor.open);
    assert_eq!(keys(&other), ["F13", "F14"]);

    one.shortcut_library_parts()
        .take_up_other_windows_shortcuts();
    assert_eq!(keys(&one), ["F13", "F14"]);
    let _ = std::fs::remove_dir_all(folder);
}
