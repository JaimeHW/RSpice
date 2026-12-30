//! The preferences file against real files in a temporary folder: what it
//! keeps, what it sets aside, when it is written, and what an import may
//! change. Nothing here reads or writes the real settings folder.

use rspice_app_settings::workbench::app_state::session::preferences_file::SHOWN_FOLDERS;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::workbench::app_state::AppState;
use rspice_app_settings::workbench::app_state::session::preferences_file::*;
use rspice_app_state::diagnostics::LogSeverity;
use rspice_app_state::time_compat::Instant;
use rspice_app_state::workbench::preferences::{
    ChoicePreference, FolderListPreference, ScalarPreference, TogglePreference,
};
use rspice_app_workbench::ui::Mode;
use rspice_app_workbench::ui::Theme;
use std::time::Duration;

/// A preferences file in a folder of its own, never the real settings folder.
fn temp_store(label: &str) -> (PathBuf, PreferencesStore) {
    let folder = std::env::temp_dir().join(format!(
        "rspice-preferences-{label}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&folder).expect("temp folder");
    let path = folder.join(FILE_NAME);
    (path.clone(), PreferencesStore::File(path))
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("preferences file")).expect("JSON")
}

#[derive(Default)]
struct MemoryStorage(std::collections::HashMap<String, String>);

impl eframe::Storage for MemoryStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }

    fn remove_string(&mut self, key: &str) {
        self.0.remove(key);
    }

    fn flush(&mut self) {}
}

/// Move every setting the file holds off its default.
fn customize(state: &mut AppState) {
    state.workbench.theme.mode = Mode::Light;
    state.workbench.theme.canvas_contrast = 40;
    state.platform.autosave_minutes = 10;
    state.settings.browser_spoken_feedback = true;
    state
        .model
        .preferences
        .set_choice(ChoicePreference::InterfaceScale, 2)
        .expect("interface scale");
    state
        .model
        .preferences
        .set_toggle(TogglePreference::ReducedMotion, true);
    state
        .model
        .preferences
        .set_scalar(ScalarPreference::DisplayedSignificantDigits, 12)
        .expect("significant digits");
    state
        .model
        .preferences
        .set_folders(
            FolderListPreference::LibraryFolders,
            vec![
                std::env::temp_dir().join("rspice-library-b"),
                std::env::temp_dir().join("rspice-library-a"),
            ],
        )
        .expect("library folders");
}

/// The four settings the file holds, comparable across states.
fn settings_of(state: &AppState) -> Value {
    let mut preferences = serde_json::to_value(&state.model.preferences).expect("preferences");
    preferences
        .as_object_mut()
        .expect("preferences object")
        .remove(SHORTCUTS);
    json!({
        "theme": serde_json::to_value(state.workbench.theme).expect("theme"),
        "autosave": state.platform.autosave_minutes,
        "spoken": state.settings.browser_spoken_feedback,
        "preferences": preferences,
    })
}

fn bound(store: &PreferencesStore) -> AppState {
    let mut state = AppState::default();
    state
        .preferences_file_parts()
        .bind_preferences_file(store.clone());
    state
}

fn console(state: &AppState) -> Vec<(LogSeverity, String)> {
    state
        .model
        .log_buffer
        .entries()
        .map(|entry| (entry.severity, entry.message.clone()))
        .collect()
}

/// The Han form a person prefers is kept in the preferences file, so CJK
/// text letters in it from the next start.
#[test]
fn the_han_form_comes_back_from_the_preferences_file() {
    use rspice_ui_kit::fonts::{HanPreference, HanVariant};

    let (path, store) = temp_store("han-form");
    let mut first = AppState::default();
    first
        .model
        .preferences
        .set_choice(ChoicePreference::HanForm, 5)
        .expect("Korean is one of the Han forms");
    first
        .preferences_file_parts()
        .bind_preferences_file(store.clone());
    assert_eq!(read_json(&path)[PREFERENCES]["choices"]["han-form"], 5);
    assert_eq!(
        bound(&store).model.preferences.han_preference(),
        HanPreference::Prefer(HanVariant::Korean)
    );
}

/// The sizes a person sets come back with the next start, whichever way they
/// were set: the editor's own keys step the preference the row shows.
#[test]
fn the_text_size_and_interface_scale_come_back_from_the_preferences_file() {
    let (path, store) = temp_store("sizes");
    let mut first = AppState::default();
    first
        .model
        .preferences
        .set_choice(ChoicePreference::InterfaceScale, 5)
        .expect("double size is one of the scales");
    first.model.preferences.step_editor_font_size(3);
    first
        .preferences_file_parts()
        .bind_preferences_file(store.clone());
    assert_eq!(
        read_json(&path)[PREFERENCES]["choices"]["editor-font-size"],
        5
    );

    let second = bound(&store);
    assert_eq!(second.model.preferences.editor_font_size(), 14.0);
    assert_eq!(second.model.preferences.interface_scale(), 2.0);
}

#[test]
fn a_setting_the_file_cannot_read_takes_its_default_and_the_console_says_so() {
    let (path, store) = temp_store("unread");
    let mut first = AppState::default();
    customize(&mut first);
    first
        .preferences_file_parts()
        .bind_preferences_file(store.clone());
    let mut file = read_json(&path);
    file[THEME]["mode"] = json!("no-such-mode");
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    let state = bound(&store);
    assert_eq!(
        state.workbench.theme,
        Theme::default(),
        "the theme falls back"
    );
    assert_eq!(state.platform.autosave_minutes, 10, "the rest still loads");
    assert!(
        state
            .model
            .preferences
            .toggle(TogglePreference::ReducedMotion)
    );
    let warnings: Vec<String> = console(&state)
        .into_iter()
        .filter(|(severity, _)| matches!(severity, LogSeverity::Warning))
        .map(|(_, message)| message)
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("(theme)"), "{warnings:?}");
}

/// No library folder list is the shipped state: it is not written, and a
/// file without one reads as none and is left exactly as it was.
#[test]
fn no_library_folder_list_is_written_and_none_reads_as_none() {
    let (path, store) = temp_store("library-folders");
    let mut first = AppState::default();
    customize(&mut first);
    first
        .model
        .preferences
        .restore_folder_defaults(&[FolderListPreference::LibraryFolders]);
    first
        .preferences_file_parts()
        .bind_preferences_file(store.clone());
    let older = std::fs::read(&path).expect("the file was written");
    assert!(
        read_json(&path)[PREFERENCES].get("folders").is_none(),
        "no list is the shipped state and is not written"
    );

    let mut state = bound(&store);
    assert!(
        state
            .model
            .preferences
            .folders(FolderListPreference::LibraryFolders)
            .is_empty()
    );
    state.preferences_file_parts().flush_preferences_file();
    assert_eq!(std::fs::read(&path).unwrap(), older);
}

#[test]
fn a_session_that_will_not_decode_keeps_the_preferences() {
    let (_path, store) = temp_store("session-failure");
    let mut earlier = AppState::default();
    customize(&mut earlier);
    earlier
        .preferences_file_parts()
        .bind_preferences_file(store.clone());

    let mut storage = MemoryStorage::default();
    eframe::Storage::set_string(&mut storage, eframe::APP_KEY, "(not a session".to_owned());
    let restored = AppState::restore_with_store(Some(&storage), Some(store));

    assert_eq!(settings_of(&restored), settings_of(&earlier));
    assert!(
        console(&restored)
            .iter()
            .any(|(_, message)| message.starts_with("The previous session could not be restored")),
        "the session's own warning still stands"
    );
}

#[test]
fn a_session_only_profile_migrates_into_the_file_once_and_loses_nothing() {
    let (path, store) = temp_store("migration");
    let mut old = AppState::default();
    customize(&mut old);
    let mut storage = MemoryStorage::default();
    old.store_session(&mut storage);

    let first = AppState::restore_with_store(Some(&storage), Some(store.clone()));
    assert_eq!(settings_of(&first), settings_of(&old));
    assert_eq!(first.settings.preferences_file.writes, 1);
    let migrated = std::fs::read(&path).expect("the file was written");

    // The next launch restores a session that knows nothing of the file. The
    // file wins, and nothing is written again.
    AppState::default().store_session(&mut storage);
    let second = AppState::restore_with_store(Some(&storage), Some(store));
    assert_eq!(settings_of(&second), settings_of(&old));
    assert_eq!(second.settings.preferences_file.writes, 0);
    assert_eq!(std::fs::read(&path).unwrap(), migrated);
}

#[test]
fn an_unreadable_file_is_set_aside_and_named() {
    let (path, store) = temp_store("corrupt");
    std::fs::write(&path, b"{ this is not json").unwrap();
    let mut state = AppState::default();
    customize(&mut state);

    state.preferences_file_parts().bind_preferences_file(store);

    assert_eq!(settings_of(&state), settings_of(&AppState::default()));
    let backups: Vec<PathBuf> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|candidate| {
            candidate
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("preferences.json.bad-"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(
        std::fs::read(&backups[0]).unwrap(),
        b"{ this is not json".to_vec()
    );
    let warnings = console(&state);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].0, LogSeverity::Warning);
    assert!(
        warnings[0].1.contains(&backups[0].display().to_string()),
        "{}",
        warnings[0].1
    );
    assert_eq!(
        read_json(&path)["format"],
        FORMAT,
        "a fresh file replaces it"
    );
}

#[test]
fn a_change_is_written_once_after_it_settles_not_every_frame() {
    let (path, store) = temp_store("debounce");
    let mut state = bound(&store);
    assert_eq!(state.settings.preferences_file.writes, 1, "the first file");
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);

    // A value dragged for half a second changes on every frame.
    for frame in 0..30_u64 {
        let digits = 6 + u32::try_from(frame % 6).unwrap();
        state
            .model
            .preferences
            .set_scalar(ScalarPreference::DisplayedSignificantDigits, digits)
            .unwrap();
        let wait = state
            .preferences_file_parts()
            .persist_preferences_file_at(at(frame * 16), true);
        assert!(
            wait.is_some(),
            "frame {frame} waits for the change to settle"
        );
    }
    assert_eq!(
        state.settings.preferences_file.writes, 1,
        "nothing while it moves"
    );

    // It settles: frames without input write it once.
    let mut written_at = None;
    for frame in 30..120_u64 {
        let _ = state
            .preferences_file_parts()
            .persist_preferences_file_at(at(frame * 16), false);
        if written_at.is_none() && state.settings.preferences_file.writes == 2 {
            written_at = Some(frame);
        }
    }
    assert_eq!(state.settings.preferences_file.writes, 2);
    let settled = written_at.expect("written") * 16;
    assert!(
        (29 * 16 + 500..29 * 16 + 500 + 32).contains(&settled),
        "written {settled} ms in, half a second after the last change"
    );
    assert_eq!(settings_of(&bound(&store)), settings_of(&state));

    // Frames that change nothing write nothing, however many there are.
    for frame in 120..400_u64 {
        let _ = state
            .preferences_file_parts()
            .persist_preferences_file_at(at(frame * 16), frame % 2 == 0);
    }
    assert_eq!(state.settings.preferences_file.writes, 2);
    assert!(path.exists());
}

#[test]
fn pointer_movement_alone_never_hashes_the_settings() {
    let (_path, store) = temp_store("pointer-move");
    let mut state = bound(&store);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let _ = state
        .preferences_file_parts()
        .persist_preferences_file_at(at(0), false);
    let looks = state.settings.preferences_file.looks;

    // A canvas drag or a hover: nothing but movement, every frame, for
    // under the idle second.
    let hover = [
        egui::Event::PointerMoved(egui::pos2(10.0, 20.0)),
        egui::Event::MouseMoved(egui::vec2(1.0, 0.0)),
    ];
    for frame in 1..60_u64 {
        let _ = state
            .preferences_file_parts()
            .persist_preferences_file_at(at(frame * 16), input_can_change_a_setting(&hover));
    }
    assert_eq!(
        state.settings.preferences_file.looks, looks,
        "movement hashed nothing"
    );

    let release = [egui::Event::PointerButton {
        pos: egui::pos2(10.0, 20.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    }];
    let _ = state
        .preferences_file_parts()
        .persist_preferences_file_at(at(960), input_can_change_a_setting(&release));
    assert_eq!(
        state.settings.preferences_file.looks,
        looks + 1,
        "a release is looked at"
    );

    // The shortcut library is not in the file, so it is not in the hash, and
    // it comes back from the hash exactly as it went in.
    let before = fingerprint(
        &state.workbench,
        &state.platform,
        state.settings.browser_spoken_feedback,
        &mut state.model.preferences,
    );
    state
        .model
        .preferences
        .shortcut_profiles_mut()
        .active_mut()
        .unwrap()
        .policies_mut()
        .set_chord_timeout(rspice_app_state::state::shortcuts::ChordTimeoutPolicy::ThreeSeconds);
    let edited = state.model.preferences.shortcut_profiles().clone();
    assert_eq!(
        fingerprint(
            &state.workbench,
            &state.platform,
            state.settings.browser_spoken_feedback,
            &mut state.model.preferences,
        ),
        before
    );
    assert_eq!(state.model.preferences.shortcut_profiles(), &edited);
}

#[test]
fn a_failed_write_is_reported_once_and_retried_on_the_next_change() {
    let (path, store) = temp_store("write-failure");
    let mut state = bound(&store);
    // Something else takes the file's name: every write now fails.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let start = Instant::now();

    for (step, minutes) in [2_u8, 10, 2].into_iter().enumerate() {
        state.platform.autosave_minutes = minutes;
        let base = u64::try_from(step).unwrap() * 2_000;
        let _ = state
            .preferences_file_parts()
            .persist_preferences_file_at(start + Duration::from_millis(base), true);
        let _ = state
            .preferences_file_parts()
            .persist_preferences_file_at(start + Duration::from_millis(base + 600), false);
    }
    let warnings: Vec<_> = console(&state)
        .into_iter()
        .filter(|(severity, _)| *severity == LogSeverity::Warning)
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0]
            .1
            .starts_with("Preferences not saved: Preferences could not be saved to ")
    );
    assert_eq!(
        state.model.notices.take().len(),
        1,
        "one notice for the run"
    );

    std::fs::remove_dir(&path).unwrap();
    state.platform.autosave_minutes = 10;
    let _ = state
        .preferences_file_parts()
        .persist_preferences_file_at(start + Duration::from_secs(10), true);
    let _ = state
        .preferences_file_parts()
        .persist_preferences_file_at(start + Duration::from_secs(11), false);
    assert_eq!(read_json(&path)[AUTOSAVE], 10, "the next change is written");
}

/// Two windows on one file: each writes only what was changed in it, takes up
/// what the other wrote, and puts it to work.
#[test]
fn two_windows_keep_each_others_settings() {
    let (path, store) = temp_store("two-windows");
    let mut one = bound(&store);
    let mut other = bound(&store);
    let models = [("MODELS".to_owned(), "C:/models".to_owned())];
    one.model
        .preferences
        .set_path_variables(models.clone().into());
    one.platform.autosave_minutes = 10;
    one.preferences_file_parts().flush_preferences_file();

    other.workbench.theme.canvas_contrast = 40;
    other.platform.autosave_minutes = 30;
    other.preferences_file_parts().flush_preferences_file();
    assert_eq!(
        other.model.preferences.path_variables(),
        &models.clone().into(),
        "the other window has what was set here"
    );
    assert!(
        other
            .workbench
            .outbox
            .peek::<rspice_app_workbench::workbench::framework::requests::ApplyPathVariables>()
            .is_some(),
        "and looks for its libraries with it"
    );
    assert_eq!(settings_of(&bound(&store)), settings_of(&other));
    assert_eq!(
        read_json(&path)[AUTOSAVE],
        30,
        "the later change of one setting stands"
    );

    // Back in the first window, with a change of its own not written yet.
    one.model
        .preferences
        .set_toggle(TogglePreference::ReducedMotion, true);
    one.preferences_file_parts()
        .take_up_other_windows_settings();
    assert_eq!(one.workbench.theme.canvas_contrast, 40);
    assert_eq!(one.platform.autosave_minutes, 30);
    let _ = one
        .preferences_file_parts()
        .persist_preferences_file_at(Instant::now() + Duration::from_secs(1), false);
    assert_eq!(settings_of(&bound(&store)), settings_of(&one));
    assert!(
        one.model
            .preferences
            .toggle(TogglePreference::ReducedMotion)
    );

    let writes = other.settings.preferences_file.writes;
    other.preferences_file_parts().flush_preferences_file();
    assert_eq!(other.settings.preferences_file.writes, writes);
}

/// A file another program leaves unreadable is kept, not written over.
#[test]
fn a_file_broken_while_rspice_runs_is_set_aside() {
    let (path, store) = temp_store("broken-meanwhile");
    let mut state = bound(&store);
    std::fs::write(&path, b"{ half a file").unwrap();
    state.platform.autosave_minutes = 10;
    state.preferences_file_parts().flush_preferences_file();
    assert_eq!(read_json(&path)[AUTOSAVE], 10);
    let kept = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|entry| std::fs::read(entry.ok()?.path()).ok())
        .any(|bytes| bytes == b"{ half a file");
    assert!(kept, "the unreadable file is gone");
}

#[test]
fn an_unbound_state_never_touches_the_disk() {
    let mut state = AppState::default();
    customize(&mut state);
    assert_eq!(
        state
            .preferences_file_parts()
            .persist_preferences_file_at(Instant::now(), true),
        None
    );
    state.preferences_file_parts().flush_preferences_file();
    assert_eq!(state.settings.preferences_file.writes, 0);
}

fn exported(label: &str) -> (AppState, Vec<u8>) {
    let (_path, store) = temp_store(label);
    let mut source = AppState::default();
    customize(&mut source);
    source
        .shortcut_library_parts()
        .enable_volatile_test_shortcut_persistence();
    let mut shortcuts = source.model.preferences.shortcut_profiles().clone();
    shortcuts
        .active_mut()
        .unwrap()
        .policies_mut()
        .set_chord_timeout(rspice_app_state::state::shortcuts::ChordTimeoutPolicy::ThreeSeconds);
    *source.model.preferences.shortcut_profiles_mut() = shortcuts;
    source.preferences_file_parts().bind_preferences_file(store);
    let bytes = source
        .preferences_file_parts()
        .settings_file_bytes()
        .expect("export");
    (source, bytes)
}

#[test]
fn a_settings_file_carries_preferences_and_shortcuts_to_another_machine() {
    let (source, bytes) = exported("export");
    let (path, store) = temp_store("import");
    let mut target = bound(&store);
    target
        .shortcut_library_parts()
        .enable_volatile_test_shortcut_persistence();

    let (shortcuts, staged) = stage_settings_import(&target.model, "rspice-settings.json", &bytes)
        .expect("a file RSpice exported imports");
    assert_eq!(
        settings_of(&target),
        settings_of(&AppState::default()),
        "staging changes nothing"
    );
    assert_eq!(shortcuts.active(), source.model.preferences.shortcuts());
    assert!(shortcuts.revision() > target.model.preferences.shortcut_profiles().revision());

    let ctx = egui::Context::default();
    assert!(matches!(
        target
            .shortcut_library_parts()
            .publish_shortcut_library_candidate(&shortcuts, &ctx),
        Ok(rspice_app_settings::workbench::app_state::session::shortcut_library::ShortcutLibraryPublication::Published)
    ));
    target
        .preferences_file_parts()
        .finish_settings_import(staged, Ok(()));

    assert_eq!(settings_of(&target), settings_of(&source));
    assert_eq!(
        target.model.preferences.shortcuts(),
        source.model.preferences.shortcuts()
    );
    assert_eq!(
        target.prompt_text(),
        Some("Settings imported from rspice-settings.json.")
    );
    assert_eq!(settings_of(&bound(&store)), settings_of(&source));
    assert!(path.exists());
}

/// What an import changes takes effect at once, as the same change made on
/// its page does: the libraries are looked for through the new path
/// variables and folders, the open viewer starts from the new defaults, and
/// the recent files beyond the new count leave the list.
#[test]
fn imported_settings_take_effect_as_they_do_on_their_pages() {
    use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
    use rspice_app_workbench::workbench::framework::requests::{
        ApplyPathVariables, ApplyWaveformDefaults,
    };

    let (_path, store) = temp_store("effect-source");
    let mut source = AppState::default();
    customize(&mut source);
    let variables = [("MODELS".to_owned(), "C:/models".to_owned())];
    let preferences = &mut source.model.preferences;
    preferences.set_path_variables(variables.clone().into());
    preferences
        .set_choice(ChoicePreference::AcPhase, 1)
        .unwrap();
    preferences
        .set_scalar(ScalarPreference::RecentFilesListed, 1)
        .unwrap();
    source.preferences_file_parts().bind_preferences_file(store);
    let bytes = source
        .preferences_file_parts()
        .settings_file_bytes()
        .unwrap();

    let (_path, store) = temp_store("effect-target");
    let mut target = bound(&store);
    target.platform.recent_files = ["C:/work/amplifier.rsproj", "C:/work/filter.rsproj"]
        .map(|path| RecentFile {
            kind: RecentKind::Project,
            path: PathBuf::from(path),
            opened_at_unix_ms: 0,
            pinned: false,
            missing: false,
            project_name: String::new(),
        })
        .to_vec();
    let (_shortcuts, staged) =
        stage_settings_import(&target.model, "rspice-settings.json", &bytes).unwrap();
    target
        .preferences_file_parts()
        .finish_settings_import(staged, Ok(()));

    let outbox = &mut target.workbench.outbox;
    assert_eq!(
        outbox
            .peek::<ApplyPathVariables>()
            .map(|asked| &asked.variables),
        Some(&variables.into())
    );
    assert!(outbox.peek::<ApplyWaveformDefaults>().is_some());
    assert_eq!(target.platform.recent_files.len(), 1);
}

#[test]
fn a_malformed_settings_file_changes_nothing() {
    let (_source, good) = exported("malformed-source");
    let (path, store) = temp_store("malformed");
    let mut state = AppState::default();
    customize(&mut state);
    state.preferences_file_parts().bind_preferences_file(store);
    state
        .shortcut_library_parts()
        .enable_volatile_test_shortcut_persistence();
    let before = settings_of(&state);
    let shortcuts_before = state.model.preferences.shortcut_profiles().clone();
    let file_before = std::fs::read(&path).unwrap();

    let mut wrong_theme: Value = serde_json::from_slice(&good).unwrap();
    wrong_theme[PREFERENCES][THEME]["mode"] = json!("future-mode");
    let mut wrong_shortcuts: Value = serde_json::from_slice(&good).unwrap();
    wrong_shortcuts[SHORTCUTS] = json!("not a library");
    let mut no_preferences: Value = serde_json::from_slice(&good).unwrap();
    no_preferences.as_object_mut().unwrap().remove(PREFERENCES);
    let preferences_file_instead =
        serde_json::from_slice::<Value>(&good).unwrap()[PREFERENCES].clone();

    for (case, bytes, reason) in [
        ("not JSON", b"{ nope".to_vec(), "is not valid JSON"),
        (
            "another format",
            serde_json::to_vec(&preferences_file_instead).unwrap(),
            "not an RSpice settings file",
        ),
        (
            "no preferences",
            serde_json::to_vec(&no_preferences).unwrap(),
            "holds no preferences",
        ),
        (
            "unreadable theme",
            serde_json::to_vec(&wrong_theme).unwrap(),
            "its theme could not be read",
        ),
        (
            "unreadable shortcuts",
            serde_json::to_vec(&wrong_shortcuts).unwrap(),
            "keyboard shortcuts",
        ),
    ] {
        let refusal = stage_settings_import(&state.model, "bad.json", &bytes).expect_err(case);
        assert!(refusal.contains(reason), "{case}: {refusal}");
    }
    assert_eq!(settings_of(&state), before);
    assert_eq!(
        state.model.preferences.shortcut_profiles(),
        &shortcuts_before
    );
    assert_eq!(std::fs::read(&path).unwrap(), file_before);
}

#[test]
fn an_import_whose_shortcuts_cannot_be_saved_changes_nothing() {
    let (_source, bytes) = exported("unsaved-source");
    let (path, store) = temp_store("unsaved");
    let mut state = bound(&store);
    let before = settings_of(&state);
    let file_before = std::fs::read(&path).unwrap();

    let (_shortcuts, staged) =
        stage_settings_import(&state.model, "rspice-settings.json", &bytes).unwrap();
    state
        .preferences_file_parts()
        .finish_settings_import(staged, Err("the shortcut store is unavailable".to_owned()));

    assert_eq!(settings_of(&state), before);
    assert_eq!(std::fs::read(&path).unwrap(), file_before);
    assert_eq!(
        state.raised_notices(),
        vec![(
            "Settings not imported".to_owned(),
            "Settings were not imported from rspice-settings.json: the shortcut store is \
             unavailable. Nothing was changed."
                .to_owned()
        )]
    );
}

#[test]
fn show_file_opens_the_folder_that_holds_it() {
    let (path, store) = temp_store("show");
    let mut state = bound(&store);
    SHOWN_FOLDERS.with_borrow_mut(Vec::clear);
    state.preferences_file_parts().show_preferences_file();
    assert_eq!(
        SHOWN_FOLDERS.with_borrow(Clone::clone),
        vec![path.parent().unwrap().to_path_buf()]
    );

    let mut unbound = AppState::default();
    unbound.preferences_file_parts().show_preferences_file();
    assert_eq!(
        unbound.prompt_text(),
        Some("Preferences are not kept in a file on this machine.")
    );
}
