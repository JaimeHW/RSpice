//! The keys the page takes from the browser.
//!
//! A browser acts on a key press unless the page says that the press is its
//! own: Ctrl+R reloads the page, Ctrl+F opens the browser's find bar and F1
//! its help, whatever RSpice does with them. The page takes the keys bound in
//! the live shortcut profile, so a rebound key is taken too, and leaves every
//! other one to the browser.

use std::collections::HashSet;

use egui::{Key, Modifiers};

use crate::state::command_catalog::{CommandCatalog, CommandPlatform};
use crate::state::shortcuts::{ShortcutPreferences, ShortcutStroke};

/// A key press as the browser reports it to the page.
#[derive(Debug, Clone, Copy)]
pub struct PagePress<'a> {
    /// What the press gives: one character, or the name of the key.
    pub key: &'a str,
    /// The key on the keyboard, whatever it gives.
    pub code: &'a str,
    pub modifiers: Modifiers,
    pub alt_graph: bool,
    /// The press is part of a character an input method is composing.
    pub composing: bool,
    /// The input eframe keeps for typing has the keyboard, not the canvas.
    pub in_text: bool,
}

/// The keys bound in one profile on one platform.
#[derive(Debug, Clone)]
pub struct BoundKeys {
    platform: CommandPlatform,
    /// A shortcut is being recorded, so every key is the recorder's.
    recording: bool,
    strokes: HashSet<ShortcutStroke>,
}

impl BoundKeys {
    #[must_use]
    pub fn of(
        profile: &ShortcutPreferences,
        catalog: &dyn CommandCatalog,
        platform: CommandPlatform,
        recording: bool,
    ) -> Self {
        let strokes = catalog
            .commands()
            .iter()
            .flat_map(|command| profile.effective_bindings(catalog, *command))
            .filter(|binding| binding.supports(platform))
            .flat_map(|binding| binding.sequence().strokes().to_vec())
            .collect();
        Self {
            platform,
            recording,
            strokes,
        }
    }

    /// Whether the page takes `press`, so that the browser does nothing with
    /// it. A press that writes text is left alone where text has the
    /// keyboard: taken, it would write nothing. The keys of Copy, Cut and
    /// Paste are left alone too, as the browser answers them with the
    /// clipboard.
    #[must_use]
    pub fn takes(&self, press: &PagePress<'_>) -> bool {
        let mac = self.platform.is_mac();
        // A dead key writes the accent of the character after it.
        let character = press.key.chars().count() == 1 || press.key == "Dead";
        // The third character of a key: held with AltGr, which is reported as
        // Control and Alt, and on a Mac with Option.
        let third = if mac {
            press.modifiers.alt && !press.modifiers.ctrl && !press.modifiers.mac_cmd
        } else {
            press.alt_graph
        };
        if press.composing || (character && third && (press.in_text || !mac)) {
            return false;
        }
        // The key eframe reads from the press.
        let Some(stroke) = Key::from_name(press.key)
            .or_else(|| Key::from_name(press.code))
            .and_then(|key| ShortcutStroke::of_press(key, press.modifiers, self.platform))
        else {
            return false;
        };
        stroke.reaches(self.platform)
            && !is_clipboard_key(stroke)
            && !(press.in_text && edits_text(stroke))
            && (self.recording || self.strokes.contains(&stroke))
    }
}

/// Whether the browser copies, cuts or pastes on `stroke`, by the keys every
/// system has or by Windows' older ones.
fn is_clipboard_key(stroke: ShortcutStroke) -> bool {
    let (primary, shift) = (stroke.primary(), stroke.shift());
    !stroke.alt()
        && !stroke.control()
        && match stroke.key() {
            Key::C | Key::X => primary && !shift,
            Key::V => primary,
            Key::Insert => primary != shift,
            Key::Delete => shift && !primary,
            _ => false,
        }
}

/// Whether `stroke` writes, erases or moves in the text that has the
/// keyboard.
fn edits_text(stroke: ShortcutStroke) -> bool {
    !stroke.primary()
        && !stroke.control()
        && !stroke.alt()
        && !(Key::F1..=Key::F35).contains(&stroke.key())
}

#[cfg(target_arch = "wasm32")]
pub use page::publish;

#[cfg(target_arch = "wasm32")]
mod page {
    use std::cell::RefCell;

    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;

    use super::{
        BoundKeys, CommandCatalog, CommandPlatform, Modifiers, PagePress, ShortcutPreferences,
    };

    type KeyListener = Closure<dyn FnMut(web_sys::KeyboardEvent)>;

    /// The keys the page takes, and the profile they were gathered from.
    struct Published {
        profile: ShortcutPreferences,
        keys: BoundKeys,
    }

    thread_local! {
        static PUBLISHED: RefCell<Option<Published>> = const { RefCell::new(None) };
        static LISTENER: RefCell<Option<KeyListener>> = const { RefCell::new(None) };
    }

    /// Have the page take the keys `profile` binds from now on, and every key
    /// while a shortcut is `recording`. Called each frame: the keys are
    /// gathered again only when one of the three has changed.
    pub fn publish(
        profile: &ShortcutPreferences,
        catalog: &dyn CommandCatalog,
        platform: CommandPlatform,
        recording: bool,
    ) {
        PUBLISHED.with(|published| {
            let mut published = published.borrow_mut();
            let unchanged = published.as_ref().is_some_and(|published| {
                published.keys.platform == platform
                    && published.keys.recording == recording
                    && published.profile == *profile
            });
            if !unchanged {
                *published = Some(Published {
                    profile: profile.clone(),
                    keys: BoundKeys::of(profile, catalog, platform, recording),
                });
            }
        });
        LISTENER.with(|listener| {
            let mut listener = listener.borrow_mut();
            if listener.is_none() {
                *listener = listen();
            }
        });
    }

    /// Hear each press before eframe does, which keeps it from bubbling. The
    /// press still reaches eframe.
    fn listen() -> Option<KeyListener> {
        let document = web_sys::window()?.document()?;
        let listener = KeyListener::new(|event: web_sys::KeyboardEvent| {
            let taken = in_text().is_some_and(|in_text| {
                let (key, code) = (event.key(), event.code());
                let press = PagePress {
                    key: &key,
                    code: &code,
                    modifiers: Modifiers {
                        alt: event.alt_key(),
                        ctrl: event.ctrl_key(),
                        shift: event.shift_key(),
                        mac_cmd: event.meta_key(),
                        command: event.ctrl_key() || event.meta_key(),
                    },
                    alt_graph: event.get_modifier_state("AltGraph"),
                    composing: event.is_composing() || event.key_code() == COMPOSING_KEY_CODE,
                    in_text,
                };
                PUBLISHED.with(|published| {
                    published
                        .borrow()
                        .as_ref()
                        .is_some_and(|published| published.keys.takes(&press))
                })
            });
            if taken {
                event.prevent_default();
            }
        });
        document
            .add_event_listener_with_callback_and_bool(
                "keydown",
                listener.as_ref().unchecked_ref(),
                true,
            )
            .ok()?;
        Some(listener)
    }

    /// The code every browser gives a press an input method takes.
    const COMPOSING_KEY_CODE: u32 = 229;

    /// Whether the input eframe keeps for typing has the keyboard. `None`
    /// where neither it nor the canvas does, and the press is not RSpice's.
    fn in_text() -> Option<bool> {
        let active = web_sys::window()?.document()?.active_element()?;
        if active.is_instance_of::<web_sys::HtmlInputElement>() {
            Some(true)
        } else {
            (active.id() == "rspice_canvas").then_some(false)
        }
    }
}
