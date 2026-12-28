//! Which key presses the page takes from the browser.

use egui::{Key, Modifiers};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::command_catalog::CommandPlatform;
use rspice_app_state::state::shortcuts::{
    ShortcutBindingSlot, ShortcutPreferences, ShortcutSequence, ShortcutStroke,
};
use rspice_app_workbench::workbench::browser::bound_keys::{BoundKeys, PagePress};
use rspice_app_workbench::workbench::framework::command_registry::ids;

use crate::workbench::commands::vocabulary::CommandRegistry;

/// Control, as a browser on Windows and Linux reports it.
const CTRL: Modifiers = Modifiers {
    ctrl: true,
    command: true,
    ..Modifiers::NONE
};
const CTRL_SHIFT: Modifiers = Modifiers {
    shift: true,
    ..CTRL
};
const CTRL_ALT: Modifiers = Modifiers { alt: true, ..CTRL };

fn press<'a>(key: &'a str, code: &'a str, modifiers: Modifiers) -> PagePress<'a> {
    PagePress {
        key,
        code,
        modifiers,
        alt_graph: false,
        composing: false,
        in_text: false,
    }
}

fn bound(profile: &ShortcutPreferences, recording: bool) -> BoundKeys {
    BoundKeys::of(
        profile,
        &CommandRegistry,
        CommandPlatform::Browser,
        recording,
    )
}

fn bind(profile: &mut ShortcutPreferences, strokes: Vec<ShortcutStroke>) {
    profile
        .set_binding(
            &CommandRegistry,
            DesignCommand::RotateSelection.key(),
            ShortcutBindingSlot::Primary,
            CommandPlatform::ALL.to_vec(),
            Some(ShortcutSequence::new(strokes).unwrap()),
        )
        .unwrap();
}

/// A bound key does only what RSpice does with it, on the sheet and in a
/// field; the browser keeps the keys RSpice does not bind, those it never
/// gives away, and F5.
#[test]
fn the_page_takes_bound_keys_and_leaves_the_browser_its_own() {
    let keys = bound(&ShortcutPreferences::default(), false);
    for (key, code, modifiers) in [
        ("r", "KeyR", CTRL),
        ("R", "KeyR", CTRL_SHIFT),
        ("f", "KeyF", CTRL),
        ("k", "KeyK", CTRL),
        ("K", "KeyK", CTRL_SHIFT),
        ("e", "KeyE", CTRL),
        ("d", "KeyD", CTRL),
        ("g", "KeyG", CTRL),
        ("b", "KeyB", CTRL),
        ("i", "KeyI", CTRL),
        ("m", "KeyM", CTRL),
        ("Enter", "Enter", CTRL),
        ("1", "Digit1", Modifiers::ALT),
        ("8", "Digit8", Modifiers::ALT),
        ("F1", "F1", Modifiers::NONE),
        ("F3", "F3", Modifiers::NONE),
        ("F6", "F6", Modifiers::NONE),
        ("F6", "F6", Modifiers::SHIFT),
        ("F7", "F7", Modifiers::NONE),
        // A Cyrillic layout gives another letter on the same key.
        ("\u{43a}", "KeyR", CTRL),
    ] {
        for in_text in [false, true] {
            let press = PagePress {
                in_text,
                ..press(key, code, modifiers)
            };
            assert!(keys.takes(&press), "{press:?}");
        }
    }
    for (key, code, modifiers) in [
        ("F5", "F5", Modifiers::NONE),
        ("F5", "F5", CTRL),
        ("t", "KeyT", CTRL),
        ("n", "KeyN", CTRL),
        ("w", "KeyW", CTRL),
        ("W", "KeyW", CTRL_SHIFT),
        ("Tab", "Tab", CTRL),
        ("l", "KeyL", CTRL),
        ("u", "KeyU", CTRL),
        ("0", "Digit0", CTRL),
        ("F12", "F12", Modifiers::NONE),
        ("Control", "ControlLeft", CTRL),
    ] {
        let press = press(key, code, modifiers);
        assert!(!keys.takes(&press), "{press:?}");
    }
}

/// Where text has the keyboard, a press that writes or edits it is the
/// text's, although the same key is bound on the sheet.
#[test]
fn a_press_that_writes_text_is_left_to_the_text() {
    let keys = bound(&ShortcutPreferences::default(), false);
    for (key, code, modifiers) in [
        ("w", "KeyW", Modifiers::NONE),
        ("W", "KeyW", Modifiers::SHIFT),
        (".", "Period", Modifiers::NONE),
        ("Delete", "Delete", Modifiers::NONE),
        ("Enter", "Enter", Modifiers::NONE),
    ] {
        let on_sheet = press(key, code, modifiers);
        assert!(keys.takes(&on_sheet), "{on_sheet:?}");
        let in_text = PagePress {
            in_text: true,
            ..on_sheet
        };
        assert!(!keys.takes(&in_text), "{in_text:?}");
    }

    // AltGr is reported as Ctrl and Alt: F gives [ on a Hungarian keyboard,
    // where Ctrl+Alt+F is Full screen.
    let full_screen = press("f", "KeyF", CTRL_ALT);
    assert!(keys.takes(&full_screen));
    for in_text in [false, true] {
        let bracket = PagePress {
            key: "[",
            alt_graph: true,
            in_text,
            ..full_screen
        };
        assert!(!keys.takes(&bracket), "{bracket:?}");
        let lettered = PagePress {
            alt_graph: true,
            in_text,
            ..full_screen
        };
        assert!(!keys.takes(&lettered), "{lettered:?}");
    }

    let composing = PagePress {
        composing: true,
        ..press("Process", "KeyR", CTRL)
    };
    assert!(!keys.takes(&composing));
}

/// On a Mac a browser reports Option and a character without AltGraph. In a
/// field the character is the text's; Command or Control with it is a chord.
/// Command and Control are told apart.
#[test]
fn option_and_a_character_is_left_to_the_text_on_a_mac() {
    let keys = BoundKeys::of(
        &ShortcutPreferences::default(),
        &CommandRegistry,
        CommandPlatform::MacBrowser,
        false,
    );
    let option = Modifiers::ALT;
    let command = Modifiers {
        mac_cmd: true,
        ..Modifiers::COMMAND
    };
    let in_text = |press| PagePress {
        in_text: true,
        ..press
    };
    // # is Option+3 on a British keyboard, and Option+3 opens Simulate.
    let hash = press("#", "Digit3", option);
    assert!(keys.takes(&hash));
    assert!(!keys.takes(&in_text(hash)));
    let dead = press("Dead", "Digit4", option);
    assert!(!keys.takes(&in_text(dead)));
    for full_screen in [
        press("f", "KeyF", command | option),
        press("\u{192}", "KeyF", command | option),
    ] {
        assert!(keys.takes(&full_screen));
        assert!(keys.takes(&in_text(full_screen)));
    }
    let palette = press("k", "KeyK", command);
    assert!(keys.takes(&palette));
    assert!(keys.takes(&in_text(palette)));
    // Control+K ends a line in a Mac's text; it is not Command+K.
    assert!(!keys.takes(&press("k", "KeyK", CTRL)));
    // The browser's own: its tabs, quitting it and hiding it.
    for (key, code, modifiers) in [
        ("t", "KeyT", command),
        ("w", "KeyW", command),
        ("q", "KeyQ", command),
        ("h", "KeyH", command),
        ("{", "BracketLeft", command | Modifiers::SHIFT),
        ("Tab", "Tab", CTRL),
        ("c", "KeyC", command),
        ("v", "KeyV", command),
    ] {
        let press = press(key, code, modifiers);
        assert!(!keys.takes(&press), "{press:?}");
    }
}

/// The browser answers these with the clipboard, which it does not do for a
/// press the page takes, whatever they are bound to.
#[test]
fn copy_cut_and_paste_stay_with_the_browser() {
    let clipboard = [
        press("c", "KeyC", CTRL),
        press("x", "KeyX", CTRL),
        press("v", "KeyV", CTRL),
        press("V", "KeyV", CTRL_SHIFT),
        press("Insert", "Insert", CTRL),
        press("Insert", "Insert", Modifiers::SHIFT),
        press("Delete", "Delete", Modifiers::SHIFT),
    ];
    for key in [Key::C, Key::X, Key::V] {
        let mut profile = ShortcutPreferences::default();
        bind(
            &mut profile,
            vec![ShortcutStroke::new(key, true, false, false)],
        );
        for recording in [false, true] {
            let keys = bound(&profile, recording);
            for press in clipboard {
                assert!(!keys.takes(&press), "{press:?}");
            }
        }
    }
}

/// A key bound anew is taken and the one it replaced is the browser's again;
/// each key of a sequence is taken; and while a shortcut is recorded every
/// key is the recorder's.
#[test]
fn the_page_follows_the_live_profile() {
    let rotate = press("r", "KeyR", CTRL);
    let source = press("u", "KeyU", CTRL);
    let downloads = press("l", "KeyL", CTRL);
    let mut profile = ShortcutPreferences::default();
    bind(
        &mut profile,
        vec![
            ShortcutStroke::new(Key::U, true, false, false),
            ShortcutStroke::new(Key::L, true, false, false),
        ],
    );
    let keys = bound(&profile, false);
    assert!(keys.takes(&source));
    assert!(keys.takes(&downloads));
    assert!(!keys.takes(&rotate));

    let recording = bound(&ShortcutPreferences::default(), true);
    assert!(recording.takes(&source));
    assert!(!recording.takes(&press("F5", "F5", Modifiers::NONE)));
}

/// No key RSpice ships for a browser is one the browser keeps for itself,
/// and a profile that binds one shows and answers it only elsewhere.
#[test]
fn a_key_the_browser_keeps_is_not_bound_there() {
    let shipped = ShortcutPreferences::default();
    for spec in crate::workbench::commands::vocabulary::command_registry().ordered() {
        for binding in shipped.resolved_bindings(&CommandRegistry, spec.key) {
            for platform in binding.platforms() {
                assert!(
                    binding.sequence().reaches(*platform),
                    "{} on {platform:?}",
                    spec.label
                );
            }
        }
    }

    let file = |key: &str| {
        serde_json::from_value::<ShortcutPreferences>(serde_json::json!({
            "commands": {"command-palette": {"bindings": [{
                "slot": "primary",
                "platforms": ["desktop", "browser", "tablet", "phone"],
                "sequence": [{"key": key, "primary": true}],
            }]}}
        }))
        .unwrap()
    };
    let label = |profile: &ShortcutPreferences, platform| {
        profile.resolved_label(
            &CommandRegistry,
            ids::COMMAND_PALETTE,
            platform,
            egui::os::OperatingSystem::Windows,
        )
    };
    let unbound = file("T");
    assert_eq!(label(&unbound, CommandPlatform::Desktop), "Ctrl+T");
    assert_eq!(label(&unbound, CommandPlatform::Browser), "");
    assert_eq!(label(&file("U"), CommandPlatform::Browser), "Ctrl+U");
}
