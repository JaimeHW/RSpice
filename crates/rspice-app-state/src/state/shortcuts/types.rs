//! Shortcut keys, chords, and profile errors.

use std::fmt;

use egui::{Key, Modifiers, os::OperatingSystem};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use serde_json::Value;

use crate::state::command_catalog::CommandPlatform;

pub const MAX_SHORTCUT_SEQUENCE_STROKES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShortcutProfileError {
    #[error("shortcut sequence must contain at least one stroke")]
    EmptySequence,
    #[error("shortcut sequence exceeds the {MAX_SHORTCUT_SEQUENCE_STROKES}-stroke limit")]
    SequenceTooLong,
    #[error("shortcut binding must target at least one platform")]
    EmptyPlatforms,
    #[error("shortcut binding repeats platform {0}")]
    DuplicatePlatform(&'static str),
    #[error("shortcut binding is structurally invalid: {0}")]
    InvalidBinding(String),
}

/// Stable serde adapter for egui's logical key identity.
///
/// The wire value is the documented key name rather than Rust's debug output
/// or enum layout, so portable profiles do not depend on an implementation
/// detail of the current egui release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShortcutKey(Key);

impl ShortcutKey {
    #[must_use]
    pub const fn new(key: Key) -> Self {
        Self(key)
    }

    #[must_use]
    pub const fn get(self) -> Key {
        self.0
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        self.0.name()
    }
}

impl Serialize for ShortcutKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for ShortcutKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let name = String::deserialize(deserializer)?;
        Key::from_name(&name)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom(format!("unsupported shortcut key '{name}'")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ShortcutStroke {
    key: ShortcutKey,
    /// Control, and Command on a Mac.
    #[serde(default, skip_serializing_if = "is_false")]
    primary: bool,
    /// A Mac's Control, which is a key beside Command there.
    #[serde(default, skip_serializing_if = "is_false")]
    control: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    alt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    shift: bool,
}

const fn is_false(value: &bool) -> bool {
    !*value
}

impl ShortcutStroke {
    #[must_use]
    pub const fn new(key: Key, primary: bool, alt: bool, shift: bool) -> Self {
        Self {
            key: ShortcutKey::new(key),
            primary,
            control: false,
            alt,
            shift,
        }
    }

    /// The stroke with a Mac's Control held too.
    #[must_use]
    pub const fn with_control(mut self) -> Self {
        self.control = true;
        self
    }

    /// The stroke that pressing `key` with `modifiers` held makes on
    /// `platform`. `None` where the modifiers are none a stroke there has:
    /// off a Mac, Control and Command together or Command alone.
    #[must_use]
    pub const fn of_press(
        key: Key,
        modifiers: Modifiers,
        platform: CommandPlatform,
    ) -> Option<Self> {
        let Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd,
            command,
        } = modifiers;
        if platform.is_mac() {
            // A browser gives Control as egui's command as well.
            let stroke = Self::new(key, mac_cmd || (command && !ctrl), alt, shift);
            return Some(if ctrl { stroke.with_control() } else { stroke });
        }
        let named = if command {
            !(ctrl && mac_cmd)
        } else {
            !ctrl && !mac_cmd
        };
        if named {
            Some(Self::new(key, command, alt, shift))
        } else {
            None
        }
    }

    /// Whether RSpice is given this key on `platform`: a browser keeps the
    /// keys of its windows and tabs, and macOS those of its own.
    #[must_use]
    pub fn reaches(self, platform: CommandPlatform) -> bool {
        if !platform.is_mac() {
            return !self.control && !(platform.is_browser() && self.is_kept_by_browsers());
        }
        !(self.is_kept_by_macos() || platform.is_browser() && self.is_kept_by_mac_browsers())
    }

    /// F5 a browser would give, and the page leaves it alone, so that a key
    /// which reloads it always remains.
    fn is_kept_by_browsers(self) -> bool {
        match self.key() {
            Key::N | Key::T | Key::W | Key::Tab => self.primary && !self.alt,
            Key::PageUp | Key::PageDown => self.primary && !self.alt && !self.shift,
            Key::F4 => self.primary || self.alt,
            Key::F5 => !self.alt,
            _ => false,
        }
    }

    fn is_kept_by_mac_browsers(self) -> bool {
        let command_alone = self.primary && !self.control && !self.alt;
        match self.key() {
            Key::N | Key::T | Key::W => command_alone,
            Key::Q => command_alone && !self.shift,
            // The tab before and the tab after.
            Key::OpenBracket | Key::CloseBracket => command_alone && self.shift,
            Key::ArrowLeft | Key::ArrowRight => self.primary && self.alt,
            Key::Tab | Key::PageUp | Key::PageDown => self.control,
            Key::F5 => !self.alt,
            _ => false,
        }
    }

    /// The keys macOS acts on itself: those that change the application or
    /// its window, hide it, open Spotlight and Mission Control, and speak.
    fn is_kept_by_macos(self) -> bool {
        match self.key() {
            Key::Tab | Key::Backtick => self.primary,
            Key::Space => self.primary || self.control,
            Key::H => self.primary && !self.shift && !self.control,
            Key::F5 => self.primary && !self.shift,
            Key::F11 => self.is_bare(),
            Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight => {
                self.control && !self.primary && !self.alt
            }
            _ => false,
        }
    }

    /// Whether no modifier is held.
    #[must_use]
    pub const fn is_bare(self) -> bool {
        !self.primary && !self.control && !self.alt && !self.shift
    }

    /// Whether the stroke writes a character into text that has the
    /// keyboard, as Option and a letter do on a Mac.
    #[must_use]
    pub fn writes_text(self, platform: CommandPlatform) -> bool {
        !self.primary
            && !self.control
            && (!self.alt || platform.is_mac())
            && is_printing_key(self.key())
    }

    #[must_use]
    pub const fn key(self) -> Key {
        self.key.get()
    }

    #[must_use]
    pub const fn primary(self) -> bool {
        self.primary
    }

    #[must_use]
    pub const fn control(self) -> bool {
        self.control
    }

    #[must_use]
    pub const fn alt(self) -> bool {
        self.alt
    }

    #[must_use]
    pub const fn shift(self) -> bool {
        self.shift
    }

    /// The chord as `operating_system` writes it: `Ctrl+Alt+Shift+S` on
    /// Windows and Linux; on Apple platforms the modifiers' glyphs in the
    /// order Apple sets (Control, Option, Shift, Command) with the key's
    /// right after, `⌥⇧⌘S`.
    #[must_use]
    pub fn display_label_for(self, operating_system: OperatingSystem) -> String {
        if operating_system.is_mac() {
            let mut label = String::new();
            if self.control {
                label.push('\u{2303}');
            }
            if self.alt {
                label.push('\u{2325}');
            }
            if self.shift {
                label.push('\u{21E7}');
            }
            if self.primary {
                label.push('\u{2318}');
            }
            label.push_str(apple_key_symbol(self.key.get()));
            return label;
        }
        let mut parts = Vec::with_capacity(4);
        if self.primary || self.control {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(key_name(self.key.get()));
        parts.join("+")
    }
}

/// Whether `key` stands for a character, which a press without Control or
/// Command writes.
fn is_printing_key(key: Key) -> bool {
    matches!(
        key,
        Key::Space
            | Key::Colon
            | Key::Comma
            | Key::Backslash
            | Key::Slash
            | Key::Pipe
            | Key::Questionmark
            | Key::Exclamationmark
            | Key::OpenBracket
            | Key::CloseBracket
            | Key::OpenCurlyBracket
            | Key::CloseCurlyBracket
            | Key::Backtick
            | Key::Minus
            | Key::Period
            | Key::Plus
            | Key::Equals
            | Key::Semicolon
            | Key::Quote
    ) || (Key::Num0..=Key::Num9).contains(&key)
        || (Key::A..=Key::Z).contains(&key)
}

/// The key's name as Windows and Linux menus write it: an arrow by its
/// direction, as egui names it by a triangle the interface fonts do not
/// draw; any other key by its own symbol or name.
fn key_name(key: Key) -> &'static str {
    match key {
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        _ => key.symbol_or_name(),
    }
}

/// The glyph an Apple menu writes for `key`, where it writes one; the key's
/// own symbol or name otherwise.
fn apple_key_symbol(key: Key) -> &'static str {
    match key {
        Key::Backspace => "\u{232B}",
        Key::Delete => "\u{2326}",
        Key::Escape => "\u{238B}",
        Key::Tab => "\u{21E5}",
        Key::Enter => "\u{21A9}",
        Key::ArrowUp => "\u{2191}",
        Key::ArrowDown => "\u{2193}",
        Key::ArrowLeft => "\u{2190}",
        Key::ArrowRight => "\u{2192}",
        _ => key.symbol_or_name(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShortcutSequence(Vec<ShortcutStroke>);

impl ShortcutSequence {
    pub fn new(strokes: Vec<ShortcutStroke>) -> Result<Self, ShortcutProfileError> {
        match strokes.len() {
            0 => Err(ShortcutProfileError::EmptySequence),
            1..=MAX_SHORTCUT_SEQUENCE_STROKES => Ok(Self(strokes)),
            _ => Err(ShortcutProfileError::SequenceTooLong),
        }
    }

    #[must_use]
    pub fn single(stroke: ShortcutStroke) -> Self {
        Self(vec![stroke])
    }

    #[must_use]
    pub fn strokes(&self) -> &[ShortcutStroke] {
        &self.0
    }

    #[must_use]
    pub fn display_label(&self) -> String {
        self.display_label_for(OperatingSystem::default())
    }

    #[must_use]
    pub fn display_label_for(&self, operating_system: OperatingSystem) -> String {
        self.0
            .iter()
            .map(|stroke| stroke.display_label_for(operating_system))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(crate) fn validate(&self) -> Result<(), ShortcutProfileError> {
        match self.0.len() {
            0 => Err(ShortcutProfileError::EmptySequence),
            1..=MAX_SHORTCUT_SEQUENCE_STROKES => Ok(()),
            _ => Err(ShortcutProfileError::SequenceTooLong),
        }
    }

    /// Whether RSpice is given every key of the sequence on `platform`.
    #[must_use]
    pub fn reaches(&self, platform: CommandPlatform) -> bool {
        self.0.iter().all(|stroke| stroke.reaches(platform))
    }

    pub fn is_prefix_of(&self, other: &Self) -> bool {
        self.0.len() < other.0.len() && other.0.starts_with(&self.0)
    }
}

impl fmt::Display for ShortcutSequence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.display_label().fmt(formatter)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutBindingSlot {
    Primary,
    Alternate,
}

impl ShortcutBindingSlot {
    pub const ALL: [Self; 2] = [Self::Primary, Self::Alternate];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Primary => "Primary",
            Self::Alternate => "Alternate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ProfileShortcutBinding {
    slot: ShortcutBindingSlot,
    platforms: Vec<CommandPlatform>,
    sequence: ShortcutSequence,
}

impl ProfileShortcutBinding {
    pub fn new(
        slot: ShortcutBindingSlot,
        mut platforms: Vec<CommandPlatform>,
        sequence: ShortcutSequence,
    ) -> Result<Self, ShortcutProfileError> {
        if platforms.is_empty() {
            return Err(ShortcutProfileError::EmptyPlatforms);
        }
        platforms.sort_unstable();
        if let Some(duplicate) = platforms.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(ShortcutProfileError::DuplicatePlatform(
                duplicate[0].label(),
            ));
        }
        sequence.validate()?;
        Ok(Self {
            slot,
            platforms,
            sequence,
        })
    }

    #[must_use]
    pub const fn slot(&self) -> ShortcutBindingSlot {
        self.slot
    }

    #[must_use]
    pub fn platforms(&self) -> &[CommandPlatform] {
        &self.platforms
    }

    #[must_use]
    pub const fn sequence(&self) -> &ShortcutSequence {
        &self.sequence
    }

    pub(crate) fn validate(&self) -> Result<(), ShortcutProfileError> {
        if self.platforms.is_empty() {
            return Err(ShortcutProfileError::EmptyPlatforms);
        }
        let mut platforms = self.platforms.clone();
        platforms.sort_unstable();
        if let Some(duplicate) = platforms.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(ShortcutProfileError::DuplicatePlatform(
                duplicate[0].label(),
            ));
        }
        self.sequence.validate()
    }

    pub(crate) fn supports(&self, platform: CommandPlatform) -> bool {
        self.platforms.contains(&platform)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct CommandShortcutOverride {
    bindings: Vec<ProfileShortcutBinding>,
}

impl CommandShortcutOverride {
    pub fn new(bindings: Vec<ProfileShortcutBinding>) -> Result<Self, ShortcutProfileError> {
        let value = Self { bindings };
        value.validate()?;
        Ok(value)
    }

    #[must_use]
    pub fn bindings(&self) -> &[ProfileShortcutBinding] {
        &self.bindings
    }

    pub(crate) fn validate(&self) -> Result<(), ShortcutProfileError> {
        for binding in &self.bindings {
            binding.validate()?;
        }
        for left_index in 0..self.bindings.len() {
            for right in &self.bindings[(left_index + 1)..] {
                let left = &self.bindings[left_index];
                if left.slot == right.slot
                    && let Some(platform) = CommandPlatform::ALL
                        .into_iter()
                        .find(|platform| left.supports(*platform) && right.supports(*platform))
                {
                    return Err(ShortcutProfileError::InvalidBinding(format!(
                        "multiple {} bindings target {}",
                        left.slot.label(),
                        platform.label()
                    )));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutBindingSource {
    Default,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedShortcutBinding {
    slot: ShortcutBindingSlot,
    platforms: Vec<CommandPlatform>,
    sequence: ShortcutSequence,
    source: ShortcutBindingSource,
}

impl ResolvedShortcutBinding {
    /// `binding` on the platforms that give RSpice its keys. `None` where
    /// none does.
    pub(crate) fn from_profile(binding: &ProfileShortcutBinding) -> Option<Self> {
        let platforms = binding
            .platforms
            .iter()
            .copied()
            .filter(|platform| binding.sequence.reaches(*platform))
            .collect::<Vec<_>>();
        (!platforms.is_empty()).then(|| Self {
            slot: binding.slot,
            platforms,
            sequence: binding.sequence.clone(),
            source: ShortcutBindingSource::User,
        })
    }

    pub(crate) fn from_default(
        slot: ShortcutBindingSlot,
        platforms: Vec<CommandPlatform>,
        sequence: ShortcutSequence,
    ) -> Self {
        Self {
            slot,
            platforms,
            sequence,
            source: ShortcutBindingSource::Default,
        }
    }

    /// The binding on its platforms but those `lost`; `None` where none is
    /// left.
    pub(crate) fn without(mut self, lost: &[CommandPlatform]) -> Option<Self> {
        self.platforms.retain(|platform| !lost.contains(platform));
        (!self.platforms.is_empty()).then_some(self)
    }

    #[must_use]
    pub const fn slot(&self) -> ShortcutBindingSlot {
        self.slot
    }

    #[must_use]
    pub fn platforms(&self) -> &[CommandPlatform] {
        &self.platforms
    }

    #[must_use]
    pub const fn sequence(&self) -> &ShortcutSequence {
        &self.sequence
    }

    #[must_use]
    pub const fn source(&self) -> ShortcutBindingSource {
        self.source
    }

    #[must_use]
    pub fn display_label(&self) -> String {
        self.sequence.display_label()
    }

    pub fn supports(&self, platform: CommandPlatform) -> bool {
        self.platforms.contains(&platform)
    }

    pub fn with_sequence(mut self, sequence: ShortcutSequence) -> Self {
        self.sequence = sequence;
        self
    }
}

/// A binding policy stored in the shortcut file. One written with labels is
/// a choice Preferences offers; one without is kept at its shipped value for
/// files that carry it, and has no control.
macro_rules! policy_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $default:ident
            $(, $variant:ident)* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name {
            $default,
            $($variant),*
        }

        impl Default for $name {
            fn default() -> Self { Self::$default }
        }
    };
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $default:ident => $default_label:literal
            $(, $variant:ident => $label:literal)* $(,)?
        }
    ) => {
        policy_enum! {
            $(#[$meta])*
            pub enum $name {
                $default
                $(, $variant)*
            }
        }

        impl $name {
            pub const ALL: &'static [Self] = &[Self::$default, $(Self::$variant),*];

            #[must_use]
            pub const fn label(self) -> &'static str {
                match self {
                    Self::$default => $default_label,
                    $(Self::$variant => $label),*
                }
            }
        }
    };
}

policy_enum! {
    pub enum SingleKeyCanvasPolicy {
        CanvasFocusOnly => "Enabled only while canvas has focus",
        RequireAlt => "Require Alt modifier",
        Disabled => "Disabled"
    }
}

policy_enum! {
    pub enum ChordTimeoutPolicy {
        OnePointFiveSeconds => "1.5 seconds",
        ThreeSeconds => "3 seconds",
        NoTimeout => "No timeout"
    }
}

impl ChordTimeoutPolicy {
    #[must_use]
    pub const fn seconds(self) -> Option<f64> {
        match self {
            Self::OnePointFiveSeconds => Some(1.5),
            Self::ThreeSeconds => Some(3.0),
            Self::NoTimeout => None,
        }
    }
}

policy_enum! {
    pub enum ProtectedShortcutPolicy {
        RequireConflictFreeAlternate,
        AllowWithConfirmation
    }
}

policy_enum! {
    pub enum ContextPrecedencePolicy {
        ModalEditorWorkspaceGlobal,
        EditorModalWorkspaceGlobal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct StoredPolicy<T>(T);

impl<T: Copy> StoredPolicy<T> {
    const fn get(&self) -> T {
        self.0
    }

    fn set(&mut self, value: T) {
        self.0 = value;
    }
}

/// A policy is written as the JSON value it reads back through, so every
/// format stores its kebab-case name as a string. Written as an enum, RON
/// stores a bare identifier, which an untyped reader takes for unit.
impl<T: Serialize> Serialize for StoredPolicy<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serde_json::to_value(&self.0)
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

/// A policy that cannot be read takes the shipped value, without taking the
/// rest of the profile with it.
impl<'de, T> Deserialize<'de> for StoredPolicy<T>
where
    T: Default + DeserializeOwned,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Value::deserialize(deserializer)?;
        Ok(Self(serde_json::from_value(raw).unwrap_or_default()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ShortcutPolicies {
    single_key_canvas: StoredPolicy<SingleKeyCanvasPolicy>,
    chord_timeout: StoredPolicy<ChordTimeoutPolicy>,
    protected_shortcuts: StoredPolicy<ProtectedShortcutPolicy>,
    context_precedence: StoredPolicy<ContextPrecedencePolicy>,
}

/// Written as a map of names, so the RON session stores the same text the
/// JSON files do.
impl Serialize for ShortcutPolicies {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(Some(4))?;
        map.serialize_entry("single-key-canvas", &self.single_key_canvas)?;
        map.serialize_entry("chord-timeout", &self.chord_timeout)?;
        map.serialize_entry("protected-shortcuts", &self.protected_shortcuts)?;
        map.serialize_entry("context-precedence", &self.context_precedence)?;
        map.end()
    }
}

impl ShortcutPolicies {
    /// Every policy back on its shipped value.
    pub fn restore_shipped(&mut self) {
        self.single_key_canvas = StoredPolicy::default();
        self.chord_timeout = StoredPolicy::default();
        self.protected_shortcuts = StoredPolicy::default();
        self.context_precedence = StoredPolicy::default();
    }

    #[must_use]
    pub const fn single_key_canvas(&self) -> SingleKeyCanvasPolicy {
        self.single_key_canvas.get()
    }

    pub fn set_single_key_canvas(&mut self, value: SingleKeyCanvasPolicy) {
        self.single_key_canvas.set(value);
    }

    #[must_use]
    pub const fn chord_timeout(&self) -> ChordTimeoutPolicy {
        self.chord_timeout.get()
    }

    pub fn set_chord_timeout(&mut self, value: ChordTimeoutPolicy) {
        self.chord_timeout.set(value);
    }

    #[must_use]
    pub const fn protected_shortcuts(&self) -> ProtectedShortcutPolicy {
        self.protected_shortcuts.get()
    }

    /// No control sets this any more; the shipped value applies.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_protected_shortcuts(&mut self, value: ProtectedShortcutPolicy) {
        self.protected_shortcuts.set(value);
    }

    #[must_use]
    pub const fn context_precedence(&self) -> ContextPrecedencePolicy {
        self.context_precedence.get()
    }

    /// No control sets this any more; the shipped ordering applies.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_context_precedence(&mut self, value: ContextPrecedencePolicy) {
        self.context_precedence.set(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_labels_use_product_key_symbols_but_wire_keys_use_stable_names() {
        let labels = [
            (Key::Plus, "Ctrl++", "\u{2318}+", "Plus"),
            (Key::Minus, "Ctrl+\u{2212}", "\u{2318}\u{2212}", "Minus"),
            (Key::OpenBracket, "Ctrl+[", "\u{2318}[", "OpenBracket"),
            (Key::CloseBracket, "Ctrl+]", "\u{2318}]", "CloseBracket"),
        ];
        for (key, windows_label, mac_label, wire_name) in labels {
            let stroke = ShortcutStroke::new(key, true, false, false);
            assert_eq!(
                stroke.display_label_for(OperatingSystem::Windows),
                windows_label
            );
            assert_eq!(stroke.display_label_for(OperatingSystem::Mac), mac_label);
            assert_eq!(serde_json::to_value(stroke).unwrap()["key"], wire_name);
        }
    }

    #[test]
    fn primary_modifier_uses_command_on_apple_platforms() {
        let stroke = ShortcutStroke::new(Key::S, true, false, true);
        assert_eq!(
            stroke.display_label_for(OperatingSystem::Mac),
            "\u{21E7}\u{2318}S"
        );
        assert_eq!(
            stroke.display_label_for(OperatingSystem::IOS),
            "\u{21E7}\u{2318}S"
        );
        assert_eq!(
            stroke.display_label_for(OperatingSystem::Windows),
            "Ctrl+Shift+S"
        );
    }

    /// An Apple menu writes a chord as glyphs, Control then Option then Shift
    /// then Command, with the key straight after and its own glyph where it
    /// has one: ⌥⇧⌘S, ⇧⌘⌫, ⌃⌘F.
    #[test]
    fn apple_labels_write_the_modifiers_as_glyphs_in_apples_order() {
        assert_eq!(
            ShortcutStroke::new(Key::S, true, true, true).display_label_for(OperatingSystem::Mac),
            "\u{2325}\u{21E7}\u{2318}S"
        );
        assert_eq!(
            ShortcutStroke::new(Key::Backspace, true, false, true)
                .display_label_for(OperatingSystem::Mac),
            "\u{21E7}\u{2318}\u{232B}"
        );
        assert_eq!(
            ShortcutStroke::new(Key::F4, false, true, false)
                .display_label_for(OperatingSystem::Mac),
            "\u{2325}F4"
        );
        assert_eq!(
            ShortcutStroke::new(Key::F, true, false, false)
                .with_control()
                .display_label_for(OperatingSystem::Mac),
            "\u{2303}\u{2318}F"
        );
        assert_eq!(
            ShortcutStroke::new(Key::Backspace, true, false, true)
                .display_label_for(OperatingSystem::Windows),
            "Ctrl+Shift+Backspace"
        );
    }

    #[test]
    fn one_slot_cannot_have_overlapping_platform_coverage() {
        let first = ProfileShortcutBinding::new(
            ShortcutBindingSlot::Primary,
            vec![CommandPlatform::Desktop, CommandPlatform::Browser],
            ShortcutSequence::single(ShortcutStroke::new(Key::S, true, false, false)),
        )
        .unwrap();
        let second = ProfileShortcutBinding::new(
            ShortcutBindingSlot::Primary,
            vec![CommandPlatform::Browser],
            ShortcutSequence::single(ShortcutStroke::new(Key::F6, false, false, false)),
        )
        .unwrap();
        assert!(matches!(
            CommandShortcutOverride::new(vec![first, second]),
            Err(ShortcutProfileError::InvalidBinding(message))
                if message.contains("Primary") && message.contains("Browser")
        ));
    }

    /// The options `AppState::from_session_ron` reads the eframe session
    /// with. The session is written by `ron::ser::to_string`.
    fn session_ron_options() -> ron::Options {
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
    }

    fn non_default_policies() -> ShortcutPolicies {
        let mut policies = ShortcutPolicies::default();
        policies.set_single_key_canvas(SingleKeyCanvasPolicy::RequireAlt);
        policies.set_chord_timeout(ChordTimeoutPolicy::NoTimeout);
        policies.set_protected_shortcuts(ProtectedShortcutPolicy::AllowWithConfirmation);
        policies.set_context_precedence(ContextPrecedencePolicy::EditorModalWorkspaceGlobal);
        policies
    }

    /// The session carries the shortcut library, which reads its policies
    /// through an untyped value. Each must come back as it was chosen, and
    /// save again as it was written.
    #[test]
    fn non_default_policies_survive_the_ron_session() {
        let mut library = super::super::ShortcutProfileLibrary::default();
        library
            .replace_active({
                let mut profile = super::super::ShortcutPreferences::default();
                *profile.policies_mut() = non_default_policies();
                profile
            })
            .expect("a new library is compatible");

        let written = ron::ser::to_string(&library).expect("the library encodes as RON");
        let read: super::super::ShortcutProfileLibrary = session_ron_options()
            .from_str(&written)
            .expect("the session reads the library back");

        assert!(
            written.contains(r#""require-alt""#),
            "a policy is written as its name: {written}"
        );
        assert_eq!(read.active().policies(), &non_default_policies());
        assert_eq!(
            ron::ser::to_string(&read).expect("the library encodes as RON"),
            written
        );
    }

    /// The shortcut store and the settings file are JSON, and keep the bytes
    /// they had before policies were written as JSON values.
    #[test]
    fn policies_write_the_json_they_always_wrote() {
        assert_eq!(
            serde_json::to_string(&non_default_policies()).expect("policies encode as JSON"),
            r#"{"single-key-canvas":"require-alt","chord-timeout":"no-timeout","protected-shortcuts":"allow-with-confirmation","context-precedence":"editor-modal-workspace-global"}"#
        );
        assert_eq!(
            serde_json::to_string(&ShortcutPolicies::default()).expect("policies encode as JSON"),
            r#"{"single-key-canvas":"canvas-focus-only","chord-timeout":"one-point-five-seconds","protected-shortcuts":"require-conflict-free-alternate","context-precedence":"modal-editor-workspace-global"}"#
        );
    }
}
