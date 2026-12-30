//! The keyboard shortcut editor, in the cases that bind the product's own
//! commands.

use crate::feature_tests::settings::preferences_dialogs;
use crate::feature_tests::settings::shortcut_preferences::input;
use crate::workbench::app_state::AppState;
use crate::workbench::commands::vocabulary::CommandRegistry;
use crate::workbench::commands::vocabulary::command_registry;
use egui::Context;
use egui::Key;
use egui::Modifiers;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_settings::workbench::app::dialogs::preferences::shortcut_preferences::capture::*;
use rspice_app_settings::workbench::app::dialogs::preferences::shortcut_preferences::*;
use rspice_app_state::state::command_catalog::CommandPlatform;
use rspice_app_state::state::shortcuts::ProtectedShortcutPolicy;
use rspice_app_state::state::shortcuts::ShortcutBindingSlot;
use rspice_app_state::state::shortcuts::ShortcutPreferences;
use rspice_app_state::state::shortcuts::ShortcutProfileIssueCode;
use rspice_app_state::state::shortcuts::ShortcutProfileIssueSeverity;
use rspice_app_state::state::shortcuts::ShortcutSequence;
use rspice_app_state::state::shortcuts::ShortcutStroke;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn capture_platforms_preserve_defaults_and_protected_alternates() {
    let profile = ShortcutPreferences::default();
    assert_eq!(
        binding_platforms(
            &profile,
            ids::SAVE,
            ShortcutBindingSlot::Alternate,
            CommandPlatform::Desktop,
            command_registry(),
        ),
        CommandPlatform::HOSTED
    );
}

#[test]
fn protected_override_requires_explicit_persisted_draft_acknowledgement() {
    let mut profile = ShortcutPreferences::default();
    profile
        .policies_mut()
        .set_protected_shortcuts(ProtectedShortcutPolicy::AllowWithConfirmation);
    profile
        .set_binding(
            &CommandRegistry,
            ids::SAVE,
            ShortcutBindingSlot::Alternate,
            CommandPlatform::HOSTED.to_vec(),
            None,
        )
        .unwrap();
    assert!(!profile.audit(&CommandRegistry).is_valid());
    assert!(!profile.protected_override_acknowledged(ids::SAVE));

    profile.acknowledge_protected_override(ids::SAVE);

    assert!(profile.audit(&CommandRegistry).is_valid());
    assert!(profile.protected_override_acknowledged(ids::SAVE));
    assert!(
        profile
            .audit(&CommandRegistry)
            .issues()
            .iter()
            .any(|issue| {
                issue.code() == ShortcutProfileIssueCode::MissingBrowserAlternate
                    && issue.severity() == ShortcutProfileIssueSeverity::Warning
            })
    );
}

#[test]
fn search_matches_context_and_binding_text() {
    let mut editor = ShortcutEditorState {
        open: true,
        draft: Some(ShortcutPreferences::default()),
        query: "ctrl+alt+l".to_owned(),
        ..ShortcutEditorState::default()
    };
    let os = egui::os::OperatingSystem::Windows;
    assert!(
        filtered_commands(&editor, CommandPlatform::Desktop, os, command_registry())
            .contains(&SourceCommand::GenerateNetlist.key())
    );
    editor.query = "verification".to_owned();
    assert!(
        filtered_commands(&editor, CommandPlatform::Desktop, os, command_registry())
            .iter()
            .all(|command| {
                editor_context(*command, command_registry()) == ShortcutEditorContext::Verification
                    || command_registry()
                        .label(*command)
                        .to_lowercase()
                        .contains("verification")
            })
    );
}

#[test]
fn ordered_same_frame_keydowns_produce_one_multi_stroke_sequence() {
    let ctx = Context::default();
    // The keys pressed are those of Windows and Linux.
    ctx.set_os(egui::os::OperatingSystem::Nix);
    let mut editor = ShortcutEditorState::default();
    editor.open(&ShortcutPreferences::default());
    editor.recording = Some(ShortcutCaptureTarget {
        command: ids::SAVE,
        slot: ShortcutBindingSlot::Primary,
    });
    let ctrl = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let key_event = |key, modifiers| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    };
    let _ = ctx.run_headless(
        egui::RawInput {
            events: vec![
                key_event(Key::K, ctrl),
                key_event(Key::C, ctrl),
                key_event(Key::Enter, Modifiers::NONE),
            ],
            ..egui::RawInput::default()
        },
        |ctx| process_key_capture(ctx, &mut editor, command_registry()),
    );

    assert!(editor.recording.is_none());
    assert_eq!(
        binding_for_slot(
            editor.draft.as_ref().unwrap(),
            ids::SAVE,
            ShortcutBindingSlot::Primary,
            CommandPlatform::Desktop,
            egui::os::OperatingSystem::Windows,
            command_registry(),
        )
        .as_deref(),
        Some("Ctrl+K Ctrl+C")
    );
}

/// The keys that copy, cut and paste are recorded like any other, though the
/// desktop gives them as Copy, Cut and Paste.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_keys_of_copy_cut_and_paste_can_be_recorded() {
    for (event, chord) in [
        (egui::Event::Copy, "Ctrl+C"),
        (egui::Event::Cut, "Ctrl+X"),
        (egui::Event::Paste("text".to_owned()), "Ctrl+V"),
    ] {
        let ctx = Context::default();
        let mut editor = ShortcutEditorState::default();
        editor.open(&ShortcutPreferences::default());
        editor.recording = Some(ShortcutCaptureTarget {
            command: ids::SAVE,
            slot: ShortcutBindingSlot::Primary,
        });
        let enter = egui::Event::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let _ = ctx.run_headless(
            egui::RawInput {
                events: vec![event, enter],
                ..egui::RawInput::default()
            },
            |ctx| process_key_capture(ctx, &mut editor, command_registry()),
        );

        assert_eq!(
            binding_for_slot(
                editor.draft.as_ref().unwrap(),
                ids::SAVE,
                ShortcutBindingSlot::Primary,
                CommandPlatform::Desktop,
                egui::os::OperatingSystem::Windows,
                command_registry(),
            )
            .as_deref(),
            Some(chord)
        );
    }
}

/// A key the browser keeps for itself is recorded for the other platforms,
/// and the browser keeps the key it had. From then on the slot holds two
/// keys, and recording or clearing one on the desktop changes the desktop's.
#[test]
fn a_recorded_key_the_browser_keeps_leaves_the_browsers_key_as_it_was() {
    let ctx = Context::default();
    ctx.set_os(egui::os::OperatingSystem::Windows);
    let mut editor = ShortcutEditorState::default();
    editor.open(&ShortcutPreferences::default());
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::COMMAND
    };
    let enter = (Key::Enter, Modifiers::NONE);
    for (presses, desktop) in [
        (vec![(Key::T, ctrl), enter], "Ctrl+T"),
        (vec![(Key::U, ctrl), enter], "Ctrl+U"),
        (vec![(Key::Backspace, Modifiers::NONE)], ""),
        (vec![(Key::U, ctrl), enter], "Ctrl+U"),
    ] {
        editor.recording = Some(ShortcutCaptureTarget {
            command: ids::COMMAND_PALETTE,
            slot: ShortcutBindingSlot::Primary,
        });
        let events = presses
            .into_iter()
            .flat_map(|(key, modifiers)| {
                [true, false].map(|pressed| egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                })
            })
            .collect();
        let _ = ctx.run_headless(
            egui::RawInput {
                events,
                ..egui::RawInput::default()
            },
            |ctx| process_key_capture(ctx, &mut editor, command_registry()),
        );

        let label = |platform| {
            editor.draft.as_ref().unwrap().resolved_label(
                &CommandRegistry,
                ids::COMMAND_PALETTE,
                platform,
                egui::os::OperatingSystem::Windows,
            )
        };
        assert_eq!(label(CommandPlatform::Desktop), desktop);
        assert_eq!(label(CommandPlatform::Browser), "Ctrl+K", "{desktop:?}");
    }
}

/// On a Mac Control is recorded as the key it is, beside Command, and only
/// there: the other platforms keep theirs, as they have no such key. A key
/// macOS acts on itself is refused.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn control_is_recorded_on_a_mac_and_a_key_of_the_system_is_refused() {
    let control = Modifiers::CTRL;
    let command = Modifiers {
        mac_cmd: true,
        ..Modifiers::COMMAND
    };
    let record = |key, modifiers| {
        let ctx = Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        let mut editor = ShortcutEditorState::default();
        editor.open(&ShortcutPreferences::default());
        editor.recording = Some(ShortcutCaptureTarget {
            command: ids::COMMAND_PALETTE,
            slot: ShortcutBindingSlot::Primary,
        });
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let _ = ctx.run_headless(
            egui::RawInput {
                events: vec![press(key, modifiers), press(Key::Enter, Modifiers::NONE)],
                ..egui::RawInput::default()
            },
            |ctx| process_key_capture(ctx, &mut editor, command_registry()),
        );
        editor
    };
    let label = |editor: &ShortcutEditorState, platform| {
        editor.draft.as_ref().unwrap().resolved_label(
            &CommandRegistry,
            ids::COMMAND_PALETTE,
            platform,
            egui::os::OperatingSystem::Mac,
        )
    };

    let editor = record(Key::Y, control);
    assert_eq!(label(&editor, CommandPlatform::Mac), "\u{2303}Y");
    assert_eq!(label(&editor, CommandPlatform::MacBrowser), "\u{2303}Y");
    assert_eq!(label(&editor, CommandPlatform::Desktop), "\u{2318}K");
    let stored = serde_json::to_string(editor.draft.as_ref().unwrap()).unwrap();
    let read: ShortcutPreferences = serde_json::from_str(&stored).unwrap();
    assert_eq!(&read, editor.draft.as_ref().unwrap());

    let editor = record(Key::Tab, command);
    assert_eq!(
        editor.error_summary.as_deref(),
        Some("macOS keeps \u{2318}\u{21E5} for itself. Record another key.")
    );
    assert_eq!(label(&editor, CommandPlatform::Mac), "\u{2318}K");
}

/// A key recorded on one computer is another's too, except where it is
/// another command's there: 1 with Control is free on Windows, and with
/// Command it opens Project on a Mac. The editor shows each its own keys.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_key_recorded_on_windows_leaves_a_mac_the_one_it_has_where_the_new_one_is_taken() {
    use egui::os::OperatingSystem::{Mac, Windows};
    let ctx = Context::default();
    ctx.set_os(Windows);
    let mut editor = ShortcutEditorState::default();
    editor.open(&ShortcutPreferences::default());
    editor.recording = Some(ShortcutCaptureTarget {
        command: ids::COMMAND_PALETTE,
        slot: ShortcutBindingSlot::Primary,
    });
    let press = |key, modifiers| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    };
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::COMMAND
    };
    let _ = ctx.run_headless(
        egui::RawInput {
            events: vec![press(Key::Num1, ctrl), press(Key::Enter, Modifiers::NONE)],
            ..egui::RawInput::default()
        },
        |ctx| process_key_capture(ctx, &mut editor, command_registry()),
    );

    let draft = editor.draft.as_ref().unwrap();
    assert!(draft.audit(&CommandRegistry).is_valid());
    let shown = |command, here, os| {
        let slot = ShortcutBindingSlot::Primary;
        binding_for_slot(draft, command, slot, here, os, command_registry()).unwrap_or_default()
    };
    let exit = crate::workbench::commands::vocabulary::ShellCommand::Exit.key();
    let windows = |command| shown(command, CommandPlatform::Desktop, Windows);
    let mac = |command| shown(command, CommandPlatform::Mac, Mac);
    assert_eq!(windows(ids::COMMAND_PALETTE), "Ctrl+1");
    assert_eq!(mac(ids::COMMAND_PALETTE), "\u{2318}K");
    assert_eq!(windows(exit), "Alt+F4");
    assert_eq!(mac(exit), "\u{2318}Q");
}

#[test]
fn editor_draft_cancel_never_mutates_live_profile() {
    let live = ShortcutPreferences::default();
    let mut editor = ShortcutEditorState::default();
    editor.open(&live);
    editor
        .draft
        .as_mut()
        .unwrap()
        .set_binding(
            &CommandRegistry,
            ids::SAVE,
            ShortcutBindingSlot::Primary,
            vec![CommandPlatform::Desktop],
            Some(ShortcutSequence::single(ShortcutStroke::new(
                Key::F13,
                false,
                false,
                false,
            ))),
        )
        .unwrap();
    assert_ne!(editor.draft.as_ref().unwrap(), &live);
    editor.close_and_discard();
    assert_eq!(live, ShortcutPreferences::default());
    assert!(editor.draft.is_none());
}

#[test]
fn valid_save_atomically_replaces_the_live_profile() {
    let mut state = AppState::default();
    state
        .shortcut_library_parts()
        .enable_volatile_test_shortcut_persistence();
    let live = state.model.preferences.shortcuts().clone();
    state.settings.shortcut_editor.open(&live);
    state
        .settings
        .shortcut_editor
        .draft
        .as_mut()
        .unwrap()
        .set_binding(
            &CommandRegistry,
            ids::SAVE,
            ShortcutBindingSlot::Primary,
            vec![CommandPlatform::Desktop],
            Some(ShortcutSequence::single(ShortcutStroke::new(
                Key::F13,
                false,
                false,
                false,
            ))),
        )
        .unwrap();
    state.settings.shortcut_editor.dirty = true;

    commit_editor(&Context::default(), &mut preferences_dialogs(&mut state));

    assert!(!state.settings.shortcut_editor.open);
    assert_eq!(
        binding_for_slot(
            state.model.preferences.shortcuts(),
            ids::SAVE,
            ShortcutBindingSlot::Primary,
            CommandPlatform::Desktop,
            egui::os::OperatingSystem::Windows,
            command_registry(),
        )
        .as_deref(),
        Some("F13")
    );
}

#[test]
fn invalid_save_keeps_the_draft_open_and_focuses_the_first_issue() {
    let mut state = AppState::default();
    let live = state.model.preferences.shortcuts().clone();
    state.settings.shortcut_editor.open(&live);
    state
        .settings
        .shortcut_editor
        .draft
        .as_mut()
        .unwrap()
        .set_binding(
            &CommandRegistry,
            ids::SAVE,
            ShortcutBindingSlot::Primary,
            CommandPlatform::ALL.to_vec(),
            Some(ShortcutSequence::single(ShortcutStroke::new(
                Key::J,
                true,
                false,
                false,
            ))),
        )
        .unwrap();
    state.settings.shortcut_editor.dirty = true;
    state.settings.shortcut_editor.query = "schematic only".to_owned();
    state.settings.shortcut_editor.context = ShortcutEditorContext::Schematic;

    commit_editor(&Context::default(), &mut preferences_dialogs(&mut state));

    assert!(state.settings.shortcut_editor.open);
    assert!(state.settings.shortcut_editor.focus_error.is_some());
    assert!(state.settings.shortcut_editor.query.is_empty());
    assert_eq!(
        state.settings.shortcut_editor.context,
        ShortcutEditorContext::Global
    );
    assert_eq!(state.model.preferences.shortcuts(), &live);
}

#[test]
fn pending_editor_is_immutable_and_exposes_a_disabled_progress_state() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut state = AppState::default();
    let profile = state.model.preferences.shortcuts().clone();
    state.settings.shortcut_editor.open(&profile);
    state.settings.shortcut_editor.query = "save".to_owned();
    state.settings.shortcut_editor.selected_command = Some(ids::SAVE);
    state.settings.shortcut_editor.recording = Some(ShortcutCaptureTarget {
        command: ids::SAVE,
        slot: ShortcutBindingSlot::Primary,
    });
    state
        .settings
        .shortcut_editor
        .capture_strokes
        .push(ShortcutStroke::new(Key::K, true, false, false));
    state.settings.shortcut_editor.capture_last_input_at = Some(1.0);
    state.settings.shortcut_editor.dirty = true;
    state.settings.shortcut_editor.persistence_pending = true;
    let before = state.settings.shortcut_editor.clone();
    // The window's first frame only measures it.
    let _ = ctx.run_headless(input(1_100.0, 900.0), |ctx| {
        render_editor(ctx, &mut preferences_dialogs(&mut state));
    });
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: input(1_100.0, 900.0).screen_rect,
            events: vec![egui::Event::Key {
                key: Key::F13,
                physical_key: Some(Key::F13),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..egui::RawInput::default()
        },
        |ctx| render_editor(ctx, &mut preferences_dialogs(&mut state)),
    );

    let after = &state.settings.shortcut_editor;
    assert_eq!(after.draft, before.draft);
    assert_eq!(after.query, before.query);
    assert_eq!(after.context, before.context);
    assert_eq!(after.selected_command, before.selected_command);
    assert_eq!(after.recording, before.recording);
    assert_eq!(after.capture_strokes, before.capture_strokes);
    assert_eq!(after.capture_last_input_at, before.capture_last_input_at);
    assert_eq!(after.dirty, before.dirty);
    assert_eq!(after.error_summary, before.error_summary);
    assert_eq!(after.focus_error, before.focus_error);
    let nodes = output
        .platform_output
        .accesskit_update
        .expect("AccessKit update")
        .nodes;
    assert!(nodes.iter().any(|(_, node)| {
        node.role() == egui::accesskit::Role::Status && node.label() == Some("Saving")
    }));
    assert!(nodes.iter().any(|(_, node)| {
        node.role() == egui::accesskit::Role::Button
            && node
                .label()
                .is_some_and(|label| label.starts_with("Record the primary key of"))
            && node.is_disabled()
    }));
}

/// The editor drawn over a whole application, frame by frame.
struct DrawnEditor {
    ctx: Context,
    state: AppState,
    nodes: Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
}

impl DrawnEditor {
    fn open(profile: &ShortcutPreferences, os: egui::os::OperatingSystem) -> Self {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.set_os(os);
        ctx.enable_accesskit();
        let mut state = AppState::default();
        state.settings.shortcut_editor.open(profile);
        show_first_error(
            &ctx,
            &mut state.settings.shortcut_editor,
            command_registry(),
        );
        let mut drawn = Self {
            ctx,
            state,
            nodes: Vec::new(),
        };
        drawn.frames(90);
        drawn
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        let raw = egui::RawInput {
            events,
            ..input(1_100.0, 900.0)
        };
        let output = self.ctx.run_headless(raw, |ctx| {
            render_editor(ctx, &mut preferences_dialogs(&mut self.state));
        });
        self.nodes = output
            .platform_output
            .accesskit_update
            .expect("AccessKit update")
            .nodes;
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.frame(Vec::new());
        }
    }

    fn center(&self, label: &str) -> Option<egui::Pos2> {
        let found = |node: &egui::accesskit::Node| {
            matches!(
                node.role(),
                egui::accesskit::Role::Button | egui::accesskit::Role::Link
            ) && node.label() == Some(label)
        };
        let (_, node) = self.nodes.iter().find(|(_, node)| found(node))?;
        let bounds = node.bounds()?;
        Some(egui::pos2(
            ((bounds.x0 + bounds.x1) * 0.5) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        ))
    }

    fn click(&mut self, label: &str) {
        let pos = self
            .center(label)
            .unwrap_or_else(|| panic!("no button {label}"));
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        self.frame(vec![button(false)]);
        self.frames(2);
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        self.frame(vec![event(true), event(false)]);
        self.frames(2);
    }

    fn says(&self, words: &str) -> bool {
        let has = |text: Option<&str>| text.is_some_and(|text| text.contains(words));
        self.nodes
            .iter()
            .any(|(_, node)| has(node.label()) || has(node.value()))
    }

    fn editor(&self) -> &ShortcutEditorState {
        &self.state.settings.shortcut_editor
    }

    fn key_of(&self, command: rspice_app_state::state::command_catalog::CommandKey) -> String {
        binding_for_slot(
            self.editor().draft.as_ref().unwrap(),
            command,
            ShortcutBindingSlot::Primary,
            CommandPlatform::Desktop,
            egui::os::OperatingSystem::Windows,
            command_registry(),
        )
        .unwrap_or_default()
    }
}

/// A key of another command leaves the reader on the row they edited, with
/// their filter, and says whose it is there. One button takes it.
#[test]
fn a_key_of_another_command_is_named_on_the_row_and_can_be_taken() {
    use egui::os::OperatingSystem::Windows;
    use rspice_app_design::workbench::design::commands::DesignCommand;
    let (wire, resistor) = (
        DesignCommand::PlaceWire.key(),
        DesignCommand::PlaceResistor.key(),
    );
    let mut drawn = DrawnEditor::open(&ShortcutPreferences::default(), Windows);
    drawn.state.settings.shortcut_editor.query = "draw wire".to_owned();
    drawn.frames(2);
    drawn.click("Record the primary key of Draw wire");
    assert!(drawn.says("Backspace to clear"));
    drawn.press(Key::R, Modifiers::NONE);
    drawn.press(Key::Enter, Modifiers::NONE);

    assert_eq!(drawn.editor().query, "draw wire");
    assert_eq!(drawn.editor().selected_command, Some(wire));
    assert!(drawn.says("R is used by Place resistor"));
    assert!(drawn.says("1 problem to fix before saving"));
    drawn.click("Take R from Place resistor");
    assert_eq!(
        (drawn.key_of(wire), drawn.key_of(resistor)),
        ("R".to_owned(), String::new())
    );
    let draft = drawn.editor().draft.as_ref().unwrap();
    assert!(draft.audit(&CommandRegistry).is_valid());

    drawn.click("Clear the primary key of Draw wire");
    assert_eq!(drawn.key_of(wire), "");
}

/// Opened over two commands on one key, the editor shows the first of them.
/// A filter that hides both says so, and that line lists them.
#[test]
fn the_editor_opens_on_the_first_key_two_commands_share() {
    use rspice_app_design::workbench::design::commands::DesignCommand;
    let mut profile = ShortcutPreferences::default();
    let wire = DesignCommand::PlaceWire.key();
    profile
        .set_binding(
            &CommandRegistry,
            wire,
            ShortcutBindingSlot::Primary,
            CommandPlatform::ALL.to_vec(),
            Some(ShortcutSequence::single(ShortcutStroke::new(
                Key::R,
                false,
                false,
                false,
            ))),
        )
        .unwrap();
    let mut drawn = DrawnEditor::open(&profile, egui::os::OperatingSystem::Windows);
    let shown = drawn.editor().selected_command.expect("a row is chosen");
    let label = command_registry().label(shown);
    let row = drawn
        .center(&format!("Record the primary key of {label}"))
        .expect("the row is drawn");
    let (_, table) = drawn
        .nodes
        .iter()
        .find(|(_, node)| node.role() == egui::accesskit::Role::Grid)
        .expect("the table is drawn");
    let table = table.bounds().expect("the table's place");
    let shown = table.y0 as f32..table.y1 as f32;
    assert!(shown.contains(&row.y), "{label} at {row:?} of {shown:?}");

    drawn.state.settings.shortcut_editor.query = "about".to_owned();
    drawn.frames(2);
    drawn.click("This filter hides 2 commands with a problem. Show them.");
    assert_eq!(drawn.editor().query, "");
    for command in ["Draw wire", "Place resistor"] {
        let record = format!("Record the primary key of {command}");
        assert!(drawn.center(&record).is_some(), "{command} is listed");
    }
    assert!(!drawn.says("This filter hides"));
}

/// Why a key was not taken stays until the next edit.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_key_the_system_keeps_says_so_until_the_next_edit() {
    let mut drawn = DrawnEditor::open(
        &ShortcutPreferences::default(),
        egui::os::OperatingSystem::Mac,
    );
    drawn.state.settings.shortcut_editor.query = "draw wire".to_owned();
    drawn.frames(2);
    drawn.click("Record the primary key of Draw wire");
    let command = Modifiers {
        mac_cmd: true,
        ..Modifiers::COMMAND
    };
    drawn.press(Key::Tab, command);
    drawn.press(Key::Enter, Modifiers::NONE);
    drawn.frames(10);
    assert!(drawn.says("macOS keeps"));
    drawn.click("Clear the primary key of Draw wire");
    assert!(!drawn.says("macOS keeps"));
}
