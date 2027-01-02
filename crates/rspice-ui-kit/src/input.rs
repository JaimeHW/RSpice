//! Ordered input transfer when a command changes the focused surface.

use egui::{Context, Event, Id, InputState, Key, KeyboardShortcut, Modifiers};

pub mod paste;
pub mod pinch;

/// Input on either side of an activating command, excluding its key strokes.
pub struct InputTransition {
    before: Vec<Event>,
    following: Vec<Event>,
}

impl InputTransition {
    pub fn after_keys(input: &InputState, keys: &[(Key, Modifiers)]) -> Option<Self> {
        Self::after_keys_with_order(input, keys, TextEventOrder::infer(&input.events))
    }

    fn after_keys_with_order(
        input: &InputState,
        keys: &[(Key, Modifiers)],
        order: TextEventOrder,
    ) -> Option<Self> {
        let indices =
            command_event_indices(&input.events, input.modifiers, keys, keys.len(), order)?;
        let end = indices.last().map_or(0, |index| index + 1);
        let mut before = input.events[..end].to_vec();
        remove_events_at_indices(&mut before, indices);
        Some(Self {
            before,
            following: input.events[end..].to_vec(),
        })
    }

    pub fn after_shortcut(input: &InputState, shortcut: KeyboardShortcut) -> Option<Self> {
        let modifiers = input.events.iter().find_map(|event| match event {
            Event::Key {
                key,
                modifiers,
                pressed: true,
                repeat: false,
                ..
            } if *key == shortcut.logical_key
                && modifiers.matches_logically(shortcut.modifiers) =>
            {
                Some(*modifiers)
            }
            _ => None,
        })?;
        Self::after_keys(input, &[(shortcut.logical_key, modifiers)])
    }

    /// A request already accepted by a menu owns the remaining input.
    pub fn remaining(input: &InputState) -> Self {
        Self {
            before: Vec::new(),
            following: input.events.clone(),
        }
    }

    /// Render and commit preceding edits before binding the new surface's state.
    pub fn preceding_scope(&self, ctx: &Context) -> InputScope {
        InputScope::replace(ctx, Some(self.before.clone()))
    }

    pub fn route(self, ctx: &Context, owner: Id) {
        ctx.input_mut(|input| input.events = self.before);
        hand_opening_input(ctx, owner, self.following);
    }
}

/// Send a keystroke to the filter wherever the reader's focus happens to be.
///
/// Typing into a list means one thing: narrow it. Call it before the filter
/// field is added: focus granted earlier in the same frame keeps the character.
pub fn focus_filter_on_typing(ui: &egui::Ui, filter_id: Id) {
    let typed = ui.input(|input| {
        input
            .events
            .iter()
            .any(|event| matches!(event, Event::Text(_)))
    });
    if typed && !ui.memory(|memory| memory.has_focus(filter_id)) {
        ui.memory_mut(|memory| memory.request_focus(filter_id));
    }
}

/// Give a surface the input that follows the command opening it, when the
/// caller already holds those events instead of splitting them out of the
/// current batch. The surface collects them with [`InputScope::enter`].
pub fn hand_opening_input(ctx: &Context, owner: Id, events: Vec<Event>) {
    ctx.data_mut(|data| data.insert_temp(owner.with("opening-input"), events));
}

/// Give one surface its continuation without replaying it into later controls.
pub struct InputScope {
    ctx: Context,
    previous: Option<Vec<Event>>,
}

impl InputScope {
    pub fn enter(ctx: &Context, owner: Id) -> Self {
        let following =
            ctx.data_mut(|data| data.remove_temp::<Vec<Event>>(owner.with("opening-input")));
        Self::replace(ctx, following)
    }

    pub fn discard(ctx: &Context, owner: Id) {
        ctx.data_mut(|data| data.remove_temp::<Vec<Event>>(owner.with("opening-input")));
    }

    fn replace(ctx: &Context, events: Option<Vec<Event>>) -> Self {
        Self {
            ctx: ctx.clone(),
            previous: events
                .map(|events| ctx.input_mut(|input| std::mem::replace(&mut input.events, events))),
        }
    }
}

impl Drop for InputScope {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            self.ctx.input_mut(|input| input.events = previous);
        }
    }
}

/// The key press `event` stands for, with `held` the modifier keys of its
/// frame.
///
/// On the desktop the window layer gives Copy, Cut and Paste in place of the
/// presses of their keys, Windows' older Ctrl+Insert, Shift+Delete and
/// Shift+Insert among them, so each stands for the platform's own chord, or
/// for the exact one where more was held with Command. A browser gives the
/// press as well, so there the three stand for nothing.
#[must_use]
pub fn key_press(event: &Event, held: Modifiers) -> Option<(Key, Modifiers)> {
    let key = match event {
        Event::Key {
            key,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } => return Some((*key, *modifiers)),
        Event::Copy => Key::C,
        Event::Cut => Key::X,
        Event::Paste(_) => Key::V,
        _ => return None,
    };
    let chord = if held.command {
        held
    } else {
        Modifiers::COMMAND
    };
    (!cfg!(target_arch = "wasm32")).then_some((key, chord))
}

/// Remove exact presses atomically, including text generated by the command's
/// prefix. Deferred presses retain their text for the newly focused surface.
pub fn consume_keys(
    input: &mut InputState,
    keys: &[(Key, Modifiers)],
    command_key_count: usize,
) -> bool {
    let order = TextEventOrder::infer(&input.events);
    let Some(indices) = command_event_indices(
        &input.events,
        input.modifiers,
        keys,
        command_key_count,
        order,
    ) else {
        return false;
    };
    remove_events_at_indices(&mut input.events, indices);
    true
}

/// Which side of its [`Event::Key`] a keystroke's generated text sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextEventOrder {
    BeforeKey,
    AfterKey,
}

impl TextEventOrder {
    /// Read the order off the batch itself, because the host does not answer
    /// it once and for all.
    ///
    /// egui-winit always emits the key before its text. eframe's web keydown
    /// callback emits the text first, but only while the canvas holds DOM
    /// focus: with the hidden text agent focused — which is exactly while a
    /// text field is being edited — keydown pushes the key alone and the
    /// character arrives afterwards from the agent's own `input` event. So on
    /// the web both orders occur, and the build target cannot decide.
    ///
    /// The first printable key whose own character sits on exactly one side
    /// settles the whole batch. A key whose character sits on neither side
    /// (`ab`: the text before `Key(b)` is the previous key's) and one whose
    /// character sits on both (`aa` typed in one frame) are skipped, so an
    /// ambiguous key never decides the order and a later unambiguous one
    /// still can.
    fn infer(events: &[Event]) -> Self {
        for (index, event) in events.iter().enumerate() {
            let Event::Key {
                key,
                modifiers,
                pressed: true,
                ..
            } = event
            else {
                continue;
            };
            if !owns_generated_text(*key, *modifiers) {
                continue;
            }
            let generated_at = |index: Option<usize>| {
                index.and_then(|index| events.get(index)).is_some_and(
                    |event| matches!(event, Event::Text(text) if is_generated_text(text, *key)),
                )
            };
            match (
                generated_at(index.checked_sub(1)),
                generated_at(index.checked_add(1)),
            ) {
                (true, false) => return Self::BeforeKey,
                (false, true) => return Self::AfterKey,
                _ => {}
            }
        }
        Self::host_default()
    }

    /// A batch with no key-generated text to claim makes both answers
    /// equivalent, so keep the host's usual order rather than invent a third
    /// state.
    fn host_default() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self::BeforeKey
        } else {
            Self::AfterKey
        }
    }
}

/// Whether this keystroke generates text of its own: a command chord does
/// not, and neither does a key that is not a single character or Space.
fn owns_generated_text(key: Key, modifiers: Modifiers) -> bool {
    !modifiers.command
        && !modifiers.ctrl
        && !modifiers.mac_cmd
        && (key.name().chars().count() == 1 || key == Key::Space)
}

/// Whether `text` is the character this key generates. [`Key::name`] is the
/// character itself for the letters and digits, in upper case, and shift
/// decides the case of what the host sends.
fn is_generated_text(text: &str, key: Key) -> bool {
    let mut characters = text.chars();
    let Some(character) = characters.next() else {
        return false;
    };
    if characters.next().is_some() {
        return false;
    }
    if key == Key::Space {
        return character == ' ';
    }
    let mut name = key.name().chars();
    name.next()
        .is_some_and(|named| name.next().is_none() && named.eq_ignore_ascii_case(&character))
}

fn command_event_indices(
    events: &[Event],
    held: Modifiers,
    keys: &[(Key, Modifiers)],
    command_key_count: usize,
    order: TextEventOrder,
) -> Option<Vec<usize>> {
    let command_keys = keys.get(..command_key_count)?;
    let mut indices = matching_key_indices(events, held, keys)?;
    for (position, (key, modifiers)) in command_keys.iter().enumerate() {
        if !owns_generated_text(*key, *modifiers) {
            continue;
        }
        let text_index = match order {
            TextEventOrder::BeforeKey => indices[position].checked_sub(1),
            TextEventOrder::AfterKey => indices[position].checked_add(1),
        };
        if let Some(index) = text_index
            && matches!(events.get(index), Some(Event::Text(_)))
        {
            indices.push(index);
        }
    }
    indices.sort_unstable();
    Some(indices)
}

fn matching_key_indices(
    events: &[Event],
    held: Modifiers,
    keys: &[(Key, Modifiers)],
) -> Option<Vec<usize>> {
    let mut events = events.iter().enumerate();
    let mut indices = Vec::with_capacity(keys.len());
    for press in keys {
        let (index, _) =
            events.find(|(_, event)| key_press(event, held).as_ref() == Some(press))?;
        indices.push(index);
    }
    Some(indices)
}

fn remove_events_at_indices(events: &mut Vec<Event>, indices: Vec<usize>) {
    let mut indices = indices.into_iter().peekable();
    let mut index = 0;
    events.retain(|_| {
        let consume = indices.peek() == Some(&index);
        if consume {
            indices.next();
        }
        index += 1;
        !consume
    });
}

/// The keys held with Command that a widget takes itself while it holds the
/// keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKeys {
    /// Every one, as a text editor takes them.
    All,
    /// These keys, each held with Command alone: a table's Copy and Select
    /// all.
    Only(&'static [Key]),
}

/// Record that `owner` takes `keys` itself while it holds the keyboard.
///
/// The shell resolves its shortcuts before any widget is drawn, so a widget
/// that acts on a key held with Command says so here, each pass it holds the
/// keyboard, for the shortcut to stand down the next pass. A focused widget
/// that records nothing, a button or a switch, keeps only the keys pressed
/// without Command or Option.
pub fn claim_command_keys(ctx: &Context, owner: Id, keys: CommandKeys) {
    if ctx.memory(|memory| memory.has_focus(owner)) {
        ctx.data_mut(|data| data.insert_temp(command_keys_id(), (owner, keys)));
    }
}

/// The keys held with Command the widget holding the keyboard took for
/// itself when last drawn, `None` when it took none.
pub fn command_keys_claimed(ctx: &Context) -> Option<CommandKeys> {
    let (owner, keys) = ctx.data(|data| data.get_temp::<(Id, CommandKeys)>(command_keys_id()))?;
    ctx.memory(|memory| memory.has_focus(owner)).then_some(keys)
}

/// Ask the platform's clipboard for its text, as a Paste in a menu does. The
/// desktop gives it as a Paste event of the next frame, for the part that
/// asked and not for the key that pastes.
pub fn request_paste(ctx: &Context) {
    let (asked, frame) = (paste_request_id(ctx), ctx.cumulative_frame_nr());
    ctx.data_mut(|data| data.insert_temp(asked, frame));
    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    ctx.request_repaint();
}

/// Whether a Paste event of this frame answers [`request_paste`].
#[must_use]
pub fn paste_was_requested(ctx: &Context) -> bool {
    let id = paste_request_id(ctx);
    let asked = ctx.data(|data| data.get_temp::<u64>(id));
    asked.is_some_and(|frame| frame + 1 == ctx.cumulative_frame_nr())
}

/// Where [`request_paste`] keeps the frame each window asked in.
fn paste_request_id(ctx: &Context) -> Id {
    Id::new("rspice_ui_kit.paste-request").with(ctx.viewport_id())
}

/// Where [`claim_command_keys`] keeps the last claim.
fn command_keys_id() -> Id {
    Id::new("rspice_ui_kit.command-keys")
}

/// Take the press that deletes a row of a table or a list: Delete, and on a
/// Mac also Backspace, which its keyboard calls Delete.
pub fn take_delete_key(ctx: &Context) -> bool {
    let mac = ctx.os().is_mac();
    ctx.input_mut(|input| {
        let delete = input.consume_key(Modifiers::NONE, Key::Delete);
        (mac && input.consume_key(Modifiers::NONE, Key::Backspace)) || delete
    })
}

/// Whether the Menu key went down this pass, while the window has the
/// keyboard. egui has no name for the Menu key, so the keyboard's own state
/// is read, once a pass however many controls ask; a press wakes the frame
/// as any other key does. A key held from the pass before was answered then.
///
/// A control that opens its menu on Shift+F10 opens it on this as well.
pub fn menu_key_pressed(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let last = ctx.data(|data| data.get_temp::<(u64, bool, bool)>(menu_key_id()));
    if let Some((seen, _, pressed)) = last
        && seen == pass
    {
        return pressed;
    }
    let down = menu_key_down(ctx);
    let held = last.is_some_and(|(seen, down, _)| down && seen + 1 == pass);
    let pressed = down && !held;
    ctx.data_mut(|data| data.insert_temp(menu_key_id(), (pass, down, pressed)));
    pressed
}

/// Press the Menu key for the pass `ctx` runs next, as the reader would: the
/// keyboard's own state is not something a test can set.
#[cfg(any(test, feature = "test-support"))]
pub fn press_menu_key(ctx: &Context) {
    // The pass number counts the passes finished, so the next pass reads the
    // number read now.
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.insert_temp(menu_key_id(), (pass, true, true)));
}

/// Where [`menu_key_pressed`] keeps what it read this pass.
fn menu_key_id() -> Id {
    Id::new("rspice_ui_kit.menu-key")
}

/// Whether the Menu key is down while the window has the keyboard.
#[cfg(windows)]
fn menu_key_down(ctx: &Context) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_APPS};
    // SAFETY: takes a virtual-key code and returns a value; nothing is borrowed.
    let state = unsafe { GetAsyncKeyState(i32::from(VK_APPS)) };
    state < 0 && ctx.input(|input| input.focused)
}

/// Whether the Menu key is down: never, where the keyboard's state is not
/// read.
#[cfg(not(windows))]
const fn menu_key_down(_ctx: &Context) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn typed(key: Key, text: &str, modifiers: Modifiers, order: TextEventOrder) -> Vec<Event> {
        let key = press(key, modifiers);
        let text = Event::Text(text.to_owned());
        match order {
            TextEventOrder::BeforeKey => vec![text, key],
            TextEventOrder::AfterKey => vec![key, text],
        }
    }

    /// Backspace is the key a Mac's keyboard calls Delete, and nowhere else
    /// a row's.
    #[test]
    fn the_delete_key_of_a_row_is_backspace_too_on_a_mac() {
        use crate::raster::HeadlessContext as _;
        use egui::os::OperatingSystem;
        for (os, key, deletes) in [
            (OperatingSystem::Windows, Key::Delete, true),
            (OperatingSystem::Windows, Key::Backspace, false),
            (OperatingSystem::Mac, Key::Delete, true),
            (OperatingSystem::Mac, Key::Backspace, true),
        ] {
            let ctx = Context::default();
            ctx.set_os(os);
            let mut taken = Vec::new();
            let _ = ctx.run_headless(
                egui::RawInput {
                    events: vec![Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    }],
                    ..egui::RawInput::default()
                },
                |ui| taken.push(take_delete_key(ui.ctx())),
            );
            assert_eq!(taken.first(), Some(&deletes), "{key:?} on {os:?}");
        }
    }

    /// The desktop gives Copy, Cut and Paste in place of their keys: each is
    /// the chord that was held, or the platform's own where Windows' older
    /// keys gave it, and is consumed as that press.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn copy_cut_and_paste_stand_for_the_keys_that_gave_them() {
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::COMMAND
        };
        let shifted = ctrl | Modifiers::SHIFT;
        for (event, held, expected) in [
            (Event::Copy, ctrl, (Key::C, ctrl)),
            (Event::Copy, shifted, (Key::C, shifted)),
            (Event::Cut, Modifiers::SHIFT, (Key::X, Modifiers::COMMAND)),
            (Event::Paste("5".to_owned()), ctrl, (Key::V, ctrl)),
        ] {
            assert_eq!(key_press(&event, held), Some(expected), "{event:?}");
            let mut input = InputState::default();
            input.modifiers = held;
            input.events = vec![Event::PointerGone, event];
            assert!(consume_keys(&mut input, &[expected], 1));
            assert_eq!(input.events, [Event::PointerGone]);
        }
    }

    #[test]
    fn the_inferred_order_is_the_order_the_batch_was_built_in() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            for (key, text, modifiers) in [
                (Key::R, "r", Modifiers::NONE),
                (Key::I, "I", Modifiers::SHIFT),
                (Key::Space, " ", Modifiers::NONE),
            ] {
                assert_eq!(
                    TextEventOrder::infer(&typed(key, text, modifiers, order)),
                    order
                );
            }
        }
    }

    /// The web emits both orders: the text first while the canvas has DOM
    /// focus, the key first while the hidden text agent is focused for a text
    /// field. Neither is the build target's business.
    #[test]
    fn both_web_orders_are_recognised_whatever_the_build_target() {
        let text_agent_focused = vec![press(Key::X, Modifiers::NONE), Event::Text("x".to_owned())];
        assert_eq!(
            TextEventOrder::infer(&text_agent_focused),
            TextEventOrder::AfterKey
        );
        let canvas_focused = vec![Event::Text("x".to_owned()), press(Key::X, Modifiers::NONE)];
        assert_eq!(
            TextEventOrder::infer(&canvas_focused),
            TextEventOrder::BeforeKey
        );
    }

    /// `ab`: the text beside the command key on one side is its own and on the
    /// other side the previous keystroke's. Taking either neighbour would
    /// swallow the earlier character.
    #[test]
    fn a_command_key_takes_its_own_text_and_leaves_the_previous_keystrokes() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            let preceding = typed(Key::A, "a", Modifiers::NONE, order);
            let mut input = InputState::default();
            input.events = preceding.clone();
            input
                .events
                .extend(typed(Key::B, "b", Modifiers::NONE, order));
            assert!(consume_keys(&mut input, &[(Key::B, Modifiers::NONE)], 1));
            assert_eq!(input.events, preceding);
        }
    }

    /// `aa`: both neighbours of the second key hold the same character, so
    /// only the batch as a whole says which one it generated.
    #[test]
    fn a_repeated_character_consumes_its_own_text_in_both_orders() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            let mut input = InputState::default();
            input.events = typed(Key::A, "a", Modifiers::NONE, order);
            input
                .events
                .extend(typed(Key::A, "a", Modifiers::NONE, order));
            assert!(consume_keys(
                &mut input,
                &[(Key::A, Modifiers::NONE), (Key::A, Modifiers::NONE)],
                2,
            ));
            assert!(input.events.is_empty());
        }
    }

    #[test]
    fn a_batch_that_generates_no_text_keeps_the_hosts_order_and_its_events() {
        let escape = vec![press(Key::Escape, Modifiers::NONE)];
        assert_eq!(
            TextEventOrder::infer(&escape),
            TextEventOrder::host_default()
        );
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            let chord = typed(Key::K, "k", Modifiers::CTRL, order);
            assert_eq!(
                TextEventOrder::infer(&chord),
                TextEventOrder::host_default()
            );
            let mut input = InputState::default();
            input.events = chord.clone();
            assert!(consume_keys(&mut input, &[(Key::K, Modifiers::CTRL)], 1));
            assert_eq!(input.events, vec![Event::Text("k".to_owned())]);
        }
        let mut input = InputState::default();
        input.events = escape;
        assert!(consume_keys(
            &mut input,
            &[(Key::Escape, Modifiers::NONE)],
            1
        ));
        assert!(input.events.is_empty());
    }

    #[test]
    fn command_text_is_consumed_in_both_host_orders_without_eating_continuation() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            let mut events = typed(Key::I, "I", Modifiers::SHIFT, order);
            events.extend(typed(Key::R, "r", Modifiers::NONE, order));
            events.push(Event::Paste("esistor".to_owned()));
            let indices = command_event_indices(
                &events,
                Modifiers::NONE,
                &[(Key::I, Modifiers::SHIFT), (Key::R, Modifiers::NONE)],
                1,
                order,
            )
            .unwrap();
            remove_events_at_indices(&mut events, indices);
            assert_eq!(
                events,
                vec![
                    Event::Text("r".to_owned()),
                    Event::Paste("esistor".to_owned())
                ]
            );
        }
    }

    #[test]
    fn printable_palette_chord_preserves_preceding_edits_and_following_input() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            let preceding = typed(Key::I, "i", Modifiers::NONE, order);
            let following = typed(Key::R, "r", Modifiers::NONE, order);
            let mut input = InputState::default();
            input.events = preceding.clone();
            input
                .events
                .extend(typed(Key::I, "I", Modifiers::SHIFT, order));
            input
                .events
                .extend(typed(Key::K, "K", Modifiers::SHIFT, order));
            input.events.extend(following.clone());
            let transition = InputTransition::after_keys_with_order(
                &input,
                &[(Key::I, Modifiers::SHIFT), (Key::K, Modifiers::SHIFT)],
                order,
            )
            .unwrap();
            assert_eq!(transition.before, preceding);
            assert_eq!(transition.following, following);
        }
    }

    #[test]
    fn native_shortcut_without_text_preserves_the_previous_keystrokes_text() {
        let events = vec![
            press(Key::I, Modifiers::NONE),
            Event::Text("i".to_owned()),
            press(Key::I, Modifiers::SHIFT),
        ];
        assert_eq!(
            command_event_indices(
                &events,
                Modifiers::NONE,
                &[(Key::I, Modifiers::SHIFT)],
                1,
                TextEventOrder::AfterKey,
            ),
            Some(vec![2])
        );
    }

    #[test]
    fn command_modifiers_and_nonprintable_keys_do_not_own_adjacent_text() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            for (key, modifiers) in [
                (Key::K, Modifiers::COMMAND),
                (Key::K, Modifiers::CTRL),
                (Key::K, Modifiers::MAC_CMD),
                (Key::F1, Modifiers::NONE),
            ] {
                let mut events = typed(key, "query", modifiers, order);
                let indices =
                    command_event_indices(&events, Modifiers::NONE, &[(key, modifiers)], 1, order)
                        .unwrap();
                remove_events_at_indices(&mut events, indices);
                assert_eq!(events, vec![Event::Text("query".to_owned())]);
            }
        }
    }

    #[test]
    fn incomplete_printable_chords_do_not_consume_any_input() {
        for order in [TextEventOrder::BeforeKey, TextEventOrder::AfterKey] {
            let events = typed(Key::I, "I", Modifiers::SHIFT, order);
            assert!(
                command_event_indices(
                    &events,
                    Modifiers::NONE,
                    &[(Key::I, Modifiers::SHIFT), (Key::K, Modifiers::SHIFT)],
                    2,
                    order,
                )
                .is_none()
            );
        }
    }
}
