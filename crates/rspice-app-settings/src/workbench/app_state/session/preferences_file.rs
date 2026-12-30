//! The personal preferences file.
//!
//! Preferences used to live only inside the working session eframe writes on
//! its autosave cadence. A change was durable only at the next such save, a
//! session that would not decode took every setting down with it, and nothing
//! was saved at all while a live session was mirrored. They now have a file of
//! their own, the way a `.cdsenv` or an LTspice ini sits apart from a design:
//!
//! - desktop: `<config>/rspice/preferences.json`, published atomically;
//! - browser: a local-storage key of its own, apart from eframe's session.
//!
//! The file is read before anything consults a preference and wins over the
//! copy the session still carries. That copy keeps them on a machine with no
//! settings folder, serves a session whose file cannot be read, and is what
//! the shortcut store's first-run seeding reads. The file
//! is written shortly after a change settles, whatever the session is doing,
//! because preferences belong to the device rather than to the session.
//!
//! Every RSpice window on the machine has the same file. A write puts only
//! the settings changed in this window on top of what the file holds, and
//! what another window changed since is taken up here: before each write, and
//! when the reader comes back to this window. Of two windows that change one
//! setting, the later write stands.
//!
//! The keyboard shortcut library is not in it: that has its own store, which
//! saves a change before the change goes live. A settings file, the one
//! Import… and Export… exchange, carries both, so a person moves their whole
//! setup to another machine in one step.
//!
//! A preferences file that cannot be read is set aside under a dated name
//! rather than overwritten, and the defaults are used. One setting in it that
//! cannot be read takes its default without taking the others with it, and
//! the Console says which.

use std::hash::Hasher as _;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::shortcuts::ShortcutProfileLibrary;
use crate::time_compat::Instant;
use crate::ui::Theme;
use crate::workbench::app_state::session::preferences_in_use::PreferencesInUse;
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::{UserPreferences, WorkbenchSession};

pub const FORMAT: &str = "rspice-preferences";
const VERSION: u64 = 1;
const SETTINGS_FORMAT: &str = "rspice-settings";
const SETTINGS_VERSION: u64 = 1;
#[cfg(not(target_arch = "wasm32"))]
pub const FILE_NAME: &str = "preferences.json";
#[cfg(target_arch = "wasm32")]
const BROWSER_KEY: &str = "rspice.preferences.v1";
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// The ceiling on a settings file Import… will read.
pub(in crate::workbench) const MAX_SETTINGS_FILE_BYTES: usize = 8 * 1024 * 1024;

/// What the settings-file picker offers and how its messages name the file.
pub const SETTINGS_FILE: crate::io::file_exchange::FileKind = crate::io::file_exchange::FileKind {
    label: "RSpice settings",
    extensions: &["json"],
    subject: "The settings file",
    fallback_name: "rspice-settings.json",
};

/// How long a change has to settle before it is written. A dragged control
/// changes its value every frame; the file is written once, after it stops.
const WRITE_DELAY: Duration = Duration::from_millis(500);

/// How often the settings are looked at on frames that carried no input,
/// which is how a change made by something other than the reader is seen.
const IDLE_LOOK: Duration = Duration::from_secs(1);

pub const THEME: &str = "theme";
pub const AUTOSAVE: &str = "autosave-minutes";
const SPOKEN_FEEDBACK: &str = "browser-spoken-feedback";
pub const PREFERENCES: &str = "preferences";
pub const SHORTCUTS: &str = "shortcuts";

/// What a preferences file holds, decoded.
#[derive(Debug, Clone)]
pub(crate) struct PersonalSettings {
    theme: Theme,
    autosave_minutes: u8,
    browser_spoken_feedback: bool,
    /// Every preference but the shortcut library, which keeps its own store.
    preferences: UserPreferences,
}

impl PersonalSettings {
    fn values(&self) -> Values<'_> {
        Values {
            theme: self.theme,
            autosave_minutes: self.autosave_minutes,
            browser_spoken_feedback: self.browser_spoken_feedback,
            preferences: &self.preferences,
        }
    }
}

/// The settings the file holds, borrowed from the running session. The
/// change check hashes this same struct, so the two cannot disagree on what
/// the file holds.
#[derive(serde::Serialize)]
struct Values<'a> {
    theme: Theme,
    autosave_minutes: u8,
    browser_spoken_feedback: bool,
    preferences: &'a UserPreferences,
}

impl<'a> Values<'a> {
    fn of(
        workbench: &WorkbenchSession,
        platform: &PlatformState,
        browser_spoken_feedback: bool,
        preferences: &'a UserPreferences,
    ) -> Self {
        Self {
            theme: workbench.theme,
            autosave_minutes: platform.autosave_minutes,
            browser_spoken_feedback,
            preferences,
        }
    }

    fn encoded(&self) -> Result<[(&'static str, Value); 4], String> {
        let mut preferences = serde_json::to_value(self.preferences)
            .map_err(|error| format!("the preferences could not be encoded: {error}"))?;
        if let Some(object) = preferences.as_object_mut() {
            object.remove(SHORTCUTS);
        }
        let theme = serde_json::to_value(self.theme)
            .map_err(|error| format!("the theme could not be encoded: {error}"))?;
        Ok([
            (THEME, theme),
            (AUTOSAVE, Value::from(self.autosave_minutes)),
            (SPOKEN_FEEDBACK, Value::Bool(self.browser_spoken_feedback)),
            (PREFERENCES, preferences),
        ])
    }
}

fn encode(values: &Values<'_>) -> Result<Value, String> {
    let mut object: Map<String, Value> = values
        .encoded()?
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    object.insert("format".to_owned(), Value::from(FORMAT));
    object.insert("version".to_owned(), Value::from(VERSION));
    Ok(Value::Object(object))
}

fn encode_bytes(values: &Values<'_>) -> Result<Vec<u8>, String> {
    crate::workbench::shortcuts::library_persistence::canonical_json_bytes(encode(values)?)
        .map_err(|error| format!("the preferences could not be encoded: {error}"))
}

fn parse(bytes: &[u8], limit: usize) -> Result<Value, String> {
    if bytes.len() > limit {
        return Err(format!(
            "it is larger than the {} MiB limit",
            limit / (1024 * 1024)
        ));
    }
    serde_json::from_slice(bytes).map_err(|error| {
        format!(
            "it is not valid JSON at line {}, column {}",
            error.line(),
            error.column()
        )
    })
}

/// `mine` with what `theirs` has of every field changed there and not here
/// since the two held `base`. A list is one field.
fn merged(base: Option<&Value>, mine: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if let (Some(Value::Object(mine)), Some(Value::Object(theirs))) = (mine, theirs) {
        let base = base.and_then(Value::as_object);
        let names = mine.keys().chain(theirs.keys());
        let fields = names.filter_map(|name| {
            let base = base.and_then(|base| base.get(name));
            merged(base, mine.get(name), theirs.get(name)).map(|field| (name.clone(), field))
        });
        return Some(Value::Object(fields.collect()));
    }
    if mine == base { theirs } else { mine }.cloned()
}

/// Decode a preferences object, with the names of the settings in it that
/// could not be read.
///
/// `strict` refuses a setting that cannot be read; otherwise that setting
/// takes its default and its name is returned. The preferences file is read
/// leniently, so one damaged setting does not take the others with it; a
/// settings file being imported is read strictly, so an import never
/// half-applies.
fn decode(value: Value, strict: bool) -> Result<(PersonalSettings, Vec<&'static str>), String> {
    let Value::Object(stored) = value else {
        return Err("it is not a JSON object".to_owned());
    };
    if stored.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("it is not an RSpice preferences file".to_owned());
    }
    if stored.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err(format!("its version is not {VERSION}"));
    }

    let mut unread = Vec::new();
    let theme = read_setting(&stored, THEME, "theme", strict, &mut unread, |raw| {
        serde_json::from_value::<Theme>(raw).map_err(|error| error.to_string())
    })?;
    let autosave_minutes = read_setting(
        &stored,
        AUTOSAVE,
        "autosave interval",
        strict,
        &mut unread,
        |raw| serde_json::from_value::<u8>(raw).map_err(|error| error.to_string()),
    )?
    .unwrap_or(crate::services::session::DEFAULT_AUTOSAVE_MINUTES);
    let browser_spoken_feedback = read_setting(
        &stored,
        SPOKEN_FEEDBACK,
        "spoken feedback",
        strict,
        &mut unread,
        |raw| serde_json::from_value::<bool>(raw).map_err(|error| error.to_string()),
    )?
    .unwrap_or_default();
    let preferences = read_setting(
        &stored,
        PREFERENCES,
        "preferences",
        strict,
        &mut unread,
        |mut raw| {
            if let Some(object) = raw.as_object_mut() {
                object.remove(SHORTCUTS);
            }
            let mut preferences = serde_json::from_value::<UserPreferences>(raw)
                .map_err(|error| error.to_string())?;
            preferences.normalize();
            Ok(preferences)
        },
    )?
    .unwrap_or_default();

    Ok((
        PersonalSettings {
            theme: theme.unwrap_or_default(),
            autosave_minutes,
            browser_spoken_feedback,
            preferences,
        },
        unread,
    ))
}

/// One stored setting: `None` when the file does not have it, or when it
/// cannot be read and `strict` is off, in which case `label` joins `unread`.
fn read_setting<T>(
    stored: &Map<String, Value>,
    key: &'static str,
    label: &'static str,
    strict: bool,
    unread: &mut Vec<&'static str>,
    decode: impl FnOnce(Value) -> Result<T, String>,
) -> Result<Option<T>, String> {
    let Some(raw) = stored.get(key) else {
        return Ok(None);
    };
    match decode(raw.clone()) {
        Ok(value) => Ok(Some(value)),
        Err(error) if strict => Err(format!("its {label} could not be read: {error}")),
        Err(_) => {
            unread.push(label);
            Ok(None)
        }
    }
}

/// Whether a frame's input could have changed a setting: a key, text, a
/// press or release, a wheel, a paste, the end of a touch, or an action from
/// assistive technology. Pointer movement alone cannot, and a canvas drag or a
/// hover is nothing but that, frame after frame; the once-a-second look
/// catches anything that changes a setting some other way.
pub fn input_can_change_a_setting(events: &[egui::Event]) -> bool {
    events.iter().any(|event| match event {
        egui::Event::Key { .. }
        | egui::Event::Text(_)
        | egui::Event::Ime(_)
        | egui::Event::Paste(_)
        | egui::Event::Cut
        | egui::Event::PointerButton { .. }
        | egui::Event::MouseWheel { .. }
        | egui::Event::AccessKitActionRequest(_) => true,
        egui::Event::Touch { phase, .. } => *phase == egui::TouchPhase::End,
        _ => false,
    })
}

/// A hash of every value the file holds, taken on a frame whose input could
/// have changed one. The shortcut library rides inside the preferences but is
/// not in the file, and its own store owns its durability, so it is swapped
/// out for the duration rather than serialized every time.
pub fn fingerprint(
    workbench: &WorkbenchSession,
    platform: &PlatformState,
    browser_spoken_feedback: bool,
    preferences: &mut UserPreferences,
) -> u64 {
    struct HashWriter(std::hash::DefaultHasher);

    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.write(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let shortcuts = std::mem::take(preferences.shortcut_profiles_mut());
    let mut writer = HashWriter(std::hash::DefaultHasher::new());
    // A value that will not serialize cannot be written either, so whatever
    // was hashed before the failure is as good an observation as any.
    let _ = serde_json::to_writer(
        &mut writer,
        &Values::of(workbench, platform, browser_spoken_feedback, preferences),
    );
    *preferences.shortcut_profiles_mut() = shortcuts;
    writer.0.finish()
}

/// Where the preferences file lives.
#[derive(Debug, Clone)]
pub enum PreferencesStore {
    #[cfg(not(target_arch = "wasm32"))]
    File(std::path::PathBuf),
    #[cfg(target_arch = "wasm32")]
    Browser,
}

impl PreferencesStore {
    pub fn production() -> Option<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            dirs::config_dir().map(|folder| Self::File(folder.join("rspice").join(FILE_NAME)))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Some(Self::Browser)
        }
    }

    fn describe(&self) -> String {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::File(path) => format!("'{}'", path.display()),
            #[cfg(target_arch = "wasm32")]
            Self::Browser => "this browser's storage".to_owned(),
        }
    }

    fn read(&self) -> Result<Option<Vec<u8>>, String> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::File(path) => {
                use std::io::Read as _;

                crate::io::durable_file::reconcile_publication(path)
                    .map_err(|error| error.to_string())?;
                let file = match std::fs::File::open(path) {
                    Ok(file) => file,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(None);
                    }
                    Err(error) => return Err(error.to_string()),
                };
                // One byte past the ceiling is enough to know it was passed.
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| error.to_string())?;
                Ok(Some(bytes))
            }
            #[cfg(target_arch = "wasm32")]
            Self::Browser => Ok(browser_storage()?
                .get_item(BROWSER_KEY)
                .map_err(|error| format!("the browser refused the read ({error:?})"))?
                .map(String::into_bytes)),
        }
    }

    /// Write `bytes` over `stored`, which is what the store held when it was
    /// last read. `false` when another window has changed it since.
    fn replace(&self, stored: Option<&[u8]>, bytes: &[u8]) -> Result<bool, String> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::File(path) => {
                use crate::io::durable_file::{
                    CompareExchangeError, ExpectedContent, compare_exchange_bytes,
                };
                let expected = stored.map_or(ExpectedContent::Missing, |stored| {
                    ExpectedContent::Digest(
                        crate::workbench::shortcuts::library_persistence::sha256(stored),
                    )
                });
                match compare_exchange_bytes(path, expected, bytes) {
                    Ok(()) => Ok(true),
                    Err(CompareExchangeError::Conflict { .. }) => Ok(false),
                    Err(error) => Err(error.to_string()),
                }
            }
            #[cfg(target_arch = "wasm32")]
            Self::Browser => {
                if self.read()?.as_deref() != stored {
                    return Ok(false);
                }
                let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
                browser_storage()?
                    .set_item(BROWSER_KEY, text)
                    .map(|()| true)
                    .map_err(|error| format!("the browser refused the write ({error:?})"))
            }
        }
    }

    /// Move a file that will not parse out of the way, and say where it went.
    fn set_aside(&self, bytes: &[u8]) -> Result<String, String> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::File(path) => {
                let _ = bytes;
                rspice_app_services::services::open_windows::set_aside(path)
                    .map(|aside| aside.display().to_string())
                    .map_err(|error| error.to_string())
            }
            #[cfg(target_arch = "wasm32")]
            Self::Browser => {
                let storage = browser_storage()?;
                let stamp = crate::time_compat::unix_epoch().as_secs();
                let backup = format!("{BROWSER_KEY}.bad-{stamp}");
                storage
                    .set_item(&backup, &String::from_utf8_lossy(bytes))
                    .and_then(|()| storage.remove_item(BROWSER_KEY))
                    .map_err(|error| format!("the browser refused the change ({error:?})"))?;
                Ok(format!("browser storage key '{backup}'"))
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn browser_storage() -> Result<web_sys::Storage, String> {
    web_sys::window()
        .ok_or_else(|| "the browser window is unavailable".to_owned())?
        .local_storage()
        .map_err(|error| format!("the browser refused access to storage ({error:?})"))?
        .ok_or_else(|| "this browser offers no local storage".to_owned())
}

/// Write-on-change bookkeeping for the preferences file.
#[derive(Debug, Clone, Default)]
pub struct PreferencesFileRuntime {
    /// Where the file lives. `None` keeps preferences with the session alone,
    /// which is what every test state and a machine with no settings folder
    /// get.
    store: Option<PreferencesStore>,
    /// Set when the file exists but could not be read, so that a passing read
    /// failure never replaces it.
    write_withheld: bool,
    /// The bytes the store held when this window last read or wrote it.
    stored: Option<Vec<u8>>,
    /// The settings in them, as this window writes them. What differs from
    /// these now was changed here.
    agreed: Option<Vec<u8>>,
    observed: u64,
    observed_at: Option<Instant>,
    /// When a settled change is due to be written.
    write_due: Option<Instant>,
    /// Set by a failed write and cleared by a successful one, so that a
    /// failure is reported once rather than once per attempt.
    failing: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub writes: usize,
    /// How many times the settings were hashed.
    #[cfg(any(test, feature = "test-support"))]
    pub looks: usize,
}

impl PreferencesFileRuntime {
    /// The folder that holds the preferences file, which Show file opens,
    /// or `None` when preferences are kept with the session alone.
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn folder(&self) -> Option<std::path::PathBuf> {
        match self.store.as_ref()? {
            PreferencesStore::File(path) => path.parent().map(std::path::Path::to_path_buf),
        }
    }
}

/// A settings file that passed every check, waiting for its shortcut library
/// to be saved before its preferences go live.
#[derive(Debug, Clone)]
pub struct StagedSettingsImport {
    source_name: String,
    settings: PersonalSettings,
}

/// What the preferences file reads and writes, borrowed from the session:
/// the theme, the autosave interval, spoken feedback and the preferences, with
/// the file's own bookkeeping. Its failures go to the model's log, and its
/// answers to the gesture to the session's prompt.
pub struct PreferencesFileParts<'a> {
    pub file: &'a mut PreferencesFileRuntime,
    pub browser_spoken_feedback: &'a mut bool,
    pub model: &'a mut Model,
    pub workbench: &'a mut WorkbenchSession,
    pub platform: &'a mut PlatformState,
}

impl PreferencesFileParts<'_> {
    /// Read the preferences file over whatever the session restored, and keep
    /// it current from here on.
    ///
    /// With no file yet, what the session carried, or the shipped defaults
    /// when it carried nothing, is written as the first one.
    pub fn bind_preferences_file(&mut self, store: PreferencesStore) {
        let read = store.read();
        self.file.store = Some(store.clone());
        match read {
            Ok(None) => self.write_preferences_file(),
            Ok(Some(bytes)) => {
                match parse(&bytes, MAX_FILE_BYTES).and_then(|value| decode(value, false)) {
                    Ok((settings, unread)) => {
                        self.apply_personal_settings(settings);
                        self.file.agreed = self.encoded().ok();
                        self.file.stored = Some(bytes);
                        if !unread.is_empty() {
                            self.model.record(
                                LogSeverity::Warning,
                                LogSource::Studio,
                                format!(
                                    "Some settings in {} could not be read ({}), so their \
                                     defaults are in use.",
                                    store.describe(),
                                    unread.join(", ")
                                ),
                            );
                        }
                    }
                    Err(reason) => self.set_aside_preferences_file(&store, &bytes, &reason),
                }
            }
            Err(error) => {
                self.file.write_withheld = true;
                self.model.record(
                    LogSeverity::Error,
                    LogSource::Studio,
                    format!(
                        "Preferences could not be read from {}: {error}. This session uses the \
                         settings it restored and will not write that file.",
                        store.describe()
                    ),
                );
            }
        }
        self.observe();
    }

    /// The settings this window has, as the file holds them.
    fn encoded(&self) -> Result<Vec<u8>, String> {
        encode_bytes(&Values::of(
            self.workbench,
            self.platform,
            *self.browser_spoken_feedback,
            &self.model.preferences,
        ))
    }

    /// Take the settings as they are for ones that need no write.
    fn observe(&mut self) {
        self.file.observed = fingerprint(
            self.workbench,
            self.platform,
            *self.browser_spoken_feedback,
            &mut self.model.preferences,
        );
    }

    fn set_aside_preferences_file(&mut self, store: &PreferencesStore, bytes: &[u8], reason: &str) {
        match store.set_aside(bytes) {
            Ok(backup) => {
                self.apply_personal_settings(PersonalSettings {
                    theme: Theme::default(),
                    autosave_minutes: crate::services::session::DEFAULT_AUTOSAVE_MINUTES,
                    browser_spoken_feedback: false,
                    preferences: UserPreferences::default(),
                });
                self.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!(
                        "The preferences file could not be read: {reason}. Default settings are \
                         in use, and the unreadable file was kept as {backup}."
                    ),
                );
                self.write_preferences_file();
            }
            Err(error) => {
                self.file.write_withheld = true;
                self.model.record(
                    LogSeverity::Error,
                    LogSource::Studio,
                    format!(
                        "The preferences file {} could not be read: {reason}. It could not be \
                         moved aside either: {error}. This session uses the settings it \
                         restored and will not write that file.",
                        store.describe()
                    ),
                );
            }
        }
    }

    /// Put decoded settings in force. The shortcut library in use stays: it
    /// is not part of the preferences file.
    fn apply_personal_settings(&mut self, settings: PersonalSettings) {
        let shortcuts = std::mem::take(self.model.preferences.shortcut_profiles_mut());
        self.workbench.theme = settings.theme;
        self.platform.autosave_minutes = settings.autosave_minutes;
        *self.browser_spoken_feedback = settings.browser_spoken_feedback;
        *self.model.preferences = settings.preferences;
        *self.model.preferences.shortcut_profiles_mut() = shortcuts;
    }

    /// Put decoded settings in force in a session that has already read the
    /// ones it had.
    fn put_personal_settings_in_effect(&mut self, settings: PersonalSettings) {
        let before = PreferencesInUse::of(&self.model.preferences);
        self.apply_personal_settings(settings);
        before.put_changes_in_effect(self.model, self.workbench, self.platform);
    }

    /// Notice a preference change and write it once it settles.
    ///
    /// Runs every frame. The settings are hashed only on a frame whose input
    /// could have changed one, while a write is pending, or once a second
    /// otherwise.
    pub fn persist_preferences_file(&mut self, ctx: &egui::Context) {
        let (had_input, came_back) = ctx.input(|input| {
            let came_back = input.events.contains(&egui::Event::WindowFocused(true));
            (input_can_change_a_setting(&input.events), came_back)
        });
        if came_back {
            self.take_up_other_windows_settings();
        }
        if let Some(wait) = self.persist_preferences_file_at(Instant::now(), had_input) {
            ctx.request_repaint_after(wait);
        }
    }

    /// [`Self::persist_preferences_file`] at `now`. Returns how long until a
    /// pending write is due.
    pub fn persist_preferences_file_at(
        &mut self,
        now: Instant,
        had_input: bool,
    ) -> Option<Duration> {
        let runtime = &mut *self.file;
        if runtime.store.is_none() || runtime.write_withheld {
            return None;
        }
        let look = had_input
            || runtime.write_due.is_some()
            || runtime
                .observed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= IDLE_LOOK);
        if look {
            runtime.observed_at = Some(now);
            #[cfg(any(test, feature = "test-support"))]
            {
                runtime.looks += 1;
            }
            let observed = fingerprint(
                self.workbench,
                self.platform,
                *self.browser_spoken_feedback,
                &mut self.model.preferences,
            );
            if observed != runtime.observed {
                runtime.observed = observed;
                runtime.write_due = Some(now + WRITE_DELAY);
            }
        }
        let due = runtime.write_due?;
        if now < due {
            return Some(due - now);
        }
        runtime.write_due = None;
        self.write_preferences_file();
        None
    }

    /// Write any change not yet in the file now, rather than when it settles.
    pub fn flush_preferences_file(&mut self) {
        self.file.write_due = None;
        self.observe();
        self.write_preferences_file();
    }

    /// Take up what another window has changed in the file since this one
    /// last read it. A setting changed here and not written yet stays, and is
    /// written when it is due.
    pub fn take_up_other_windows_settings(&mut self) {
        let Some(store) = self.file.store.clone() else {
            return;
        };
        if self.file.write_withheld {
            return;
        }
        // A store that cannot be read now is reported by the next write.
        if let Ok(stored) = store.read()
            && stored != self.file.stored
        {
            self.take_up(&store, stored);
        }
    }

    /// Put `stored`, what the store holds now, under what was changed here.
    fn take_up(&mut self, store: &PreferencesStore, stored: Option<Vec<u8>>) {
        let Some(bytes) = stored else {
            // Removed while this window ran: the next write starts it anew.
            self.file.stored = None;
            return;
        };
        let theirs = match parse(&bytes, MAX_FILE_BYTES).and_then(|value| decode(value, false)) {
            Ok((theirs, _)) => theirs,
            Err(reason) => {
                self.set_aside_changed_file(store, &bytes, &reason);
                return;
            }
        };
        let taken_up = (|| {
            let theirs = encode_bytes(&theirs.values())?;
            let read = |bytes: &[u8]| parse(bytes, MAX_FILE_BYTES);
            let agreed = self.file.agreed.as_deref().map(read).transpose()?;
            let both = merged(
                agreed.as_ref(),
                Some(&read(&self.encoded()?)?),
                Some(&read(&theirs)?),
            );
            let (both, _) = decode(both.unwrap_or_default(), false)?;
            Ok::<_, String>((both, theirs))
        })();
        // Settings that cannot be put together stay as they are here.
        if let Ok((both, theirs)) = taken_up {
            // A change not seen yet is still to be written.
            let mine = self.file.agreed.as_deref() != self.encoded().ok().as_deref();
            self.put_personal_settings_in_effect(both);
            self.file.agreed = Some(theirs);
            self.observe();
            if mine && self.file.write_due.is_none() {
                self.file.write_due = Some(Instant::now() + WRITE_DELAY);
            }
        }
        self.file.stored = Some(bytes);
    }

    /// Another program left in the file what cannot be read: it is kept under
    /// a dated name, and this window's settings are written anew.
    fn set_aside_changed_file(&mut self, store: &PreferencesStore, bytes: &[u8], reason: &str) {
        match store.set_aside(bytes) {
            Ok(backup) => {
                self.file.stored = None;
                self.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!(
                        "The preferences file was changed and can no longer be read: {reason}. \
                         The settings in use stay, and the unreadable file was kept as {backup}."
                    ),
                );
            }
            Err(error) => {
                self.file.write_withheld = true;
                self.model.record(
                    LogSeverity::Error,
                    LogSource::Studio,
                    format!(
                        "The preferences file {} was changed and can no longer be read: \
                         {reason}. It could not be moved aside either: {error}. The settings in \
                         use stay until RSpice is closed, and that file will not be written.",
                        store.describe()
                    ),
                );
            }
        }
    }

    /// Write what was changed here over what the file holds now.
    fn write_changed_settings(&mut self, store: &PreferencesStore) -> Result<(), String> {
        // Another window writes once a change of its own has settled, so a
        // second try is rare and a third all but certain to be the last.
        for _ in 0..3 {
            let stored = store.read()?;
            if stored != self.file.stored {
                self.take_up(store, stored);
            }
            let bytes = self.encoded()?;
            if self.file.agreed.as_ref() == Some(&bytes) && self.file.stored.is_some() {
                return Ok(());
            }
            if store.replace(self.file.stored.as_deref(), &bytes)? {
                self.file.agreed = Some(bytes.clone());
                self.file.stored = Some(bytes);
                #[cfg(any(test, feature = "test-support"))]
                {
                    self.file.writes += 1;
                }
                return Ok(());
            }
        }
        Err("other RSpice windows keep changing it".to_owned())
    }

    fn write_preferences_file(&mut self) {
        let Some(store) = self.file.store.clone() else {
            return;
        };
        if self.file.write_withheld {
            return;
        }
        let outcome = self.encoded().and_then(|bytes| {
            if self.file.agreed.as_ref() == Some(&bytes) {
                return Ok(());
            }
            self.write_changed_settings(&store)
        });
        self.file.write_due = None;
        let runtime = &mut *self.file;
        let first_failure = outcome.is_err() && !runtime.failing;
        runtime.failing = outcome.is_err();
        let location = store.describe();
        // Once per failing run, not once per attempt.
        if let (Err(error), true) = (outcome, first_failure) {
            self.model.report_warning(
                "Preferences not saved",
                format!(
                    "Preferences could not be saved to {location}: {error}. RSpice will try again \
                     after the next change."
                ),
            );
        }
    }

    /// The settings file Export… writes: the preferences file's contents and
    /// the shortcut library in use, together.
    pub fn settings_file_bytes(&self) -> Result<Vec<u8>, String> {
        let preferences = encode(&Values::of(
            self.workbench,
            self.platform,
            *self.browser_spoken_feedback,
            &self.model.preferences,
        ))?;
        let shortcuts = serde_json::to_value(self.model.preferences.shortcut_profiles())
            .map_err(|error| format!("the keyboard shortcuts could not be encoded: {error}"))?;
        crate::workbench::shortcuts::library_persistence::canonical_json_bytes(serde_json::json!({
            "format": SETTINGS_FORMAT,
            "version": SETTINGS_VERSION,
            PREFERENCES: preferences,
            SHORTCUTS: shortcuts,
        }))
        .map_err(|error| format!("the settings could not be encoded: {error}"))
    }

    /// Put an imported settings file in force once its shortcut library has
    /// been saved, or say why nothing changed.
    pub fn finish_settings_import(
        &mut self,
        staged: StagedSettingsImport,
        shortcuts_saved: Result<(), String>,
    ) {
        if let Err(error) = shortcuts_saved {
            self.model.report_failure(
                "Settings not imported",
                format!(
                    "Settings were not imported from {}: {error}. Nothing was changed.",
                    staged.source_name
                ),
            );
            return;
        }
        self.put_personal_settings_in_effect(staged.settings);
        let preset = self.model.preferences.workspace().preset();
        self.workbench.set_workspace_preset(preset);
        self.flush_preferences_file();
        let message = format!("Settings imported from {}.", staged.source_name);
        self.model
            .record(LogSeverity::Info, LogSource::Studio, message.clone());
        self.workbench.prompt(message);
    }

    /// Open the folder that holds the preferences file.
    pub fn show_preferences_file(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Show file is greyed saying so; this is the shortcut's way here.
            let Some(folder) = self.file.folder() else {
                self.workbench
                    .prompt_warning("Preferences are not kept in a file on this machine.");
                return;
            };
            if let Err(error) = show_folder(&folder) {
                self.model.report_failure(
                    "Folder not shown",
                    format!("The settings folder could not be shown: {error}"),
                );
            }
        }
    }
}

/// Check a settings file completely, changing nothing.
///
/// Returns the shortcut library to save, which has to be in the store
/// before anything goes live, and the preferences that follow it.
pub fn stage_settings_import(
    model: &Model,
    source_name: &str,
    bytes: &[u8],
) -> Result<(ShortcutProfileLibrary, StagedSettingsImport), String> {
    let Value::Object(mut file) = parse(bytes, MAX_SETTINGS_FILE_BYTES)? else {
        return Err("it is not a JSON object".to_owned());
    };
    if file.get("format").and_then(Value::as_str) != Some(SETTINGS_FORMAT) {
        return Err("it is not an RSpice settings file".to_owned());
    }
    if file.get("version").and_then(Value::as_u64) != Some(SETTINGS_VERSION) {
        return Err(format!("its version is not {SETTINGS_VERSION}"));
    }
    let (settings, _) = decode(
        file.remove(PREFERENCES)
            .ok_or_else(|| "it holds no preferences".to_owned())?,
        true,
    )
    .map_err(|reason| format!("its preferences are not usable: {reason}"))?;
    let imported: ShortcutProfileLibrary = serde_json::from_value(
        file.remove(SHORTCUTS)
            .ok_or_else(|| "it holds no keyboard shortcuts".to_owned())?,
    )
    .map_err(|error| format!("its keyboard shortcuts could not be read: {error}"))?;
    crate::workbench::shortcuts::library_persistence::validate_library(&imported)
        .map_err(|reason| format!("its keyboard shortcuts are not usable: {reason}"))?;
    let mut shortcuts = model.preferences.shortcut_profiles().clone();
    shortcuts
        .replace_content_from(&imported)
        .map_err(|error| format!("the shortcuts in use cannot be replaced: {error}"))?;
    Ok((
        shortcuts,
        StagedSettingsImport {
            source_name: source_name.to_owned(),
            settings,
        },
    ))
}

#[cfg(all(
    not(any(test, feature = "test-support")),
    not(target_arch = "wasm32"),
    any(target_os = "windows", target_os = "macos", target_os = "linux")
))]
fn show_folder(folder: &std::path::Path) -> Result<(), String> {
    crate::io::native_window::reveal_directory(folder)
}

#[cfg(all(
    not(any(test, feature = "test-support")),
    not(target_arch = "wasm32"),
    not(any(target_os = "windows", target_os = "macos", target_os = "linux"))
))]
fn show_folder(_folder: &std::path::Path) -> Result<(), String> {
    Err("this system has no file manager RSpice can open".to_owned())
}

#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
thread_local! {
    /// The folders a test build was asked to show, in place of a file manager.
    pub static SHOWN_FOLDERS: std::cell::RefCell<Vec<std::path::PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
fn show_folder(folder: &std::path::Path) -> Result<(), String> {
    SHOWN_FOLDERS.with_borrow_mut(|shown| shown.push(folder.to_path_buf()));
    Ok(())
}
