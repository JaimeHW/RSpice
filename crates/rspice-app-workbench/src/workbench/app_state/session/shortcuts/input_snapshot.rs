//! A frame of keyboard input.
//!
//! Captured once per frame so every resolution step sees the same input,
//! and consumed keys are reported back to egui exactly once.

use egui::Event;

use super::{InputState, Key, Modifiers};

/// One non-repeating key-down event in exact egui event order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutKeyPress {
    key: Key,
    modifiers: Modifiers,
}

impl ShortcutKeyPress {
    pub const fn key(self) -> Key {
        self.key
    }

    pub const fn modifiers(self) -> Modifiers {
        self.modifiers
    }

    pub fn matches(self, key: Key, primary: bool, alt: bool, shift: bool) -> bool {
        self.key == key && modifiers_match(self.modifiers, primary, alt, shift)
    }
}

/// What holds the keyboard outside the drawing canvas, as the resolver asks
/// before it lets a context's keys act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyFocus {
    /// Nothing does, or the canvas does: every key is the shell's.
    #[default]
    None,
    /// A button, a table row or a switch does. The keys pressed without
    /// Command or Option are its own, Space, Enter, the arrows and Delete
    /// among them, and so are the keys it `takes` held with Command alone, a
    /// table's Copy and Select all. The other keys held with Command or
    /// Option are still the shell's, so Undo after a click on a row undoes,
    /// as in KiCad and Virtuoso.
    Widget { takes: &'static [Key] },
    /// A text field does, or a widget that takes every key held with Command
    /// itself: only the keys that act everywhere are the shell's.
    Owner,
}

#[derive(Debug, Clone)]
pub struct ShortcutInputSnapshot {
    key_presses: Vec<ShortcutKeyPress>,
    focus: KeyFocus,
}

impl ShortcutInputSnapshot {
    pub fn from_input_state(input: &InputState, focus: KeyFocus) -> Self {
        Self {
            key_presses: collect_key_presses(&input.events, input.modifiers, focus),
            focus,
        }
    }

    /// Remove the exact non-repeating presses reported by the resolver in
    /// event order. `InputState::consume_key` removes every logical match, so
    /// calling it once per press loses repeated strokes and can also consume
    /// a different Shift/Alt binding. Validate the whole batch before removal.
    pub fn consume_keys(
        input: &mut InputState,
        keys: &[(Key, Modifiers)],
        command_key_count: usize,
    ) -> bool {
        crate::ui::input::consume_keys(input, keys, command_key_count)
    }

    pub fn key_presses(&self) -> &[ShortcutKeyPress] {
        &self.key_presses
    }

    pub const fn focus(&self) -> KeyFocus {
        self.focus
    }

    /// `events`, with a text field holding the keyboard when
    /// `non_canvas_focus`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_events_for_test(events: &[Event], non_canvas_focus: bool) -> Self {
        Self::held_for_test(
            events,
            if non_canvas_focus {
                KeyFocus::Owner
            } else {
                KeyFocus::None
            },
        )
    }

    /// Leave the presses of `key` held with Command to what acts on them
    /// itself this frame.
    pub fn leave(&mut self, key: Key) {
        self.key_presses
            .retain(|press| press.key != key || !press.modifiers.command);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn held_for_test(events: &[Event], focus: KeyFocus) -> Self {
        Self {
            key_presses: collect_key_presses(events, Modifiers::NONE, focus),
            focus,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn empty_for_test(non_canvas_focus: bool) -> Self {
        Self::from_events_for_test(&[], non_canvas_focus)
    }
}

/// The presses in `events`. Copy, Cut and Paste stand for their keys, except
/// where a field that holds the keyboard acts on them itself.
fn collect_key_presses(
    events: &[Event],
    held: Modifiers,
    focus: KeyFocus,
) -> Vec<ShortcutKeyPress> {
    events
        .iter()
        .filter(|event| focus != KeyFocus::Owner || matches!(event, Event::Key { .. }))
        .filter_map(|event| crate::ui::input::key_press(event, held))
        .map(|(key, modifiers)| ShortcutKeyPress { key, modifiers })
        .collect()
}

fn modifiers_match(actual: Modifiers, primary: bool, alt: bool, shift: bool) -> bool {
    if actual.alt != alt || actual.shift != shift {
        return false;
    }
    if primary {
        // `command` is egui's portable primary modifier. Reject the only
        // ambiguous physical state: Control held together with macOS Command.
        actual.command && !(actual.ctrl && actual.mac_cmd)
    } else {
        // Physical macOS Control does not set `command`; include every source
        // so Ctrl+W cannot accidentally become the plain W canvas tool.
        !actual.command && !actual.ctrl && !actual.mac_cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(key: Key, modifiers: Modifiers, pressed: bool, repeat: bool) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers,
        }
    }

    #[test]
    fn snapshot_preserves_order_and_ignores_repeat_and_release() {
        let events = [
            key_event(Key::K, Modifiers::COMMAND, true, false),
            key_event(Key::C, Modifiers::COMMAND, true, true),
            key_event(Key::V, Modifiers::COMMAND, false, false),
            key_event(Key::S, Modifiers::COMMAND, true, false),
        ];
        let snapshot = ShortcutInputSnapshot::from_events_for_test(&events, false);
        assert_eq!(
            snapshot
                .key_presses()
                .iter()
                .map(|press| press.key())
                .collect::<Vec<_>>(),
            vec![Key::K, Key::S]
        );
    }

    #[test]
    fn consumption_preserves_text_releases_repeats_and_other_bindings() {
        let plain = key_event(Key::S, Modifiers::COMMAND, true, false);
        let shifted = key_event(Key::S, Modifiers::COMMAND | Modifiers::SHIFT, true, false);
        let release = key_event(Key::S, Modifiers::COMMAND, false, false);
        let repeat = key_event(Key::S, Modifiers::COMMAND, true, true);
        let text = Event::Text("s".to_owned());
        let mut input = InputState::default();
        input.events = vec![
            plain.clone(),
            text.clone(),
            release.clone(),
            shifted.clone(),
            repeat.clone(),
            plain,
        ];

        assert!(ShortcutInputSnapshot::consume_keys(
            &mut input,
            &[(Key::S, Modifiers::COMMAND), (Key::S, Modifiers::COMMAND)],
            2,
        ));
        assert_eq!(input.events, vec![text, release, shifted, repeat]);
    }

    #[test]
    fn incomplete_consumption_preserves_the_entire_input_queue() {
        let events = vec![
            key_event(Key::K, Modifiers::COMMAND, true, false),
            Event::Text("query".to_owned()),
        ];
        let mut input = InputState::default();
        input.events = events.clone();

        assert!(!ShortcutInputSnapshot::consume_keys(
            &mut input,
            &[(Key::K, Modifiers::COMMAND), (Key::S, Modifiers::COMMAND)],
            2,
        ));
        assert_eq!(input.events, events);
    }

    #[test]
    fn primary_modifier_accepts_ctrl_or_command_but_not_both() {
        for modifiers in [
            Modifiers {
                ctrl: true,
                command: true,
                ..Modifiers::NONE
            },
            Modifiers {
                mac_cmd: true,
                command: true,
                ..Modifiers::NONE
            },
        ] {
            assert!(
                ShortcutKeyPress {
                    key: Key::K,
                    modifiers
                }
                .matches(Key::K, true, false, false)
            );
        }
        assert!(
            !ShortcutKeyPress {
                key: Key::K,
                modifiers: Modifiers {
                    ctrl: true,
                    mac_cmd: true,
                    command: true,
                    ..Modifiers::NONE
                },
            }
            .matches(Key::K, true, false, false)
        );
        assert!(
            !ShortcutKeyPress {
                key: Key::W,
                modifiers: Modifiers {
                    ctrl: true,
                    ..Modifiers::NONE
                },
            }
            .matches(Key::W, false, false, false)
        );
    }
}
