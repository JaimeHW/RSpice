//! One reusable stimulus, as the project stores it.
//!
//! A stimulus is a placeable source held apart from any sheet: the component
//! type, the primary value and the parameter string a placed source of that
//! type carries, plus the id and name that make it a library entry. It is
//! deliberately not a second waveform model: the netlister writes a follower's
//! line through exactly the component type the stimulus names, so a stimulus
//! and the line its followers emit cannot describe different waveforms.
//!
//! The type is the component type. RSpice spells a waveform shape as a
//! `ComponentType`, and a stimulus that named a shape the schematic cannot
//! place would be one nothing could follow, so [`StimulusDefinition::new`]
//! refuses every other type. DC and AC are one type here: a DC source with an
//! AC magnitude writes the same line an AC source does, so the library offers
//! one "DC / AC" type and stores it on the plain DC component type.

use std::fmt;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::schematic::component_type::ComponentType;
use rspice_vocabulary::product::ContentDigest;

pub use rspice_design_model::stimulus::StimulusId;

/// Why a stimulus could not be built or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StimulusDefinitionError {
    /// The name is not a single SPICE identifier.
    Name(String),
    /// The component type is not one of the independent-source types.
    NotASource(ComponentType),
    /// The library already holds a stimulus under this name.
    DuplicateName(String),
    /// The stimulus is not in the library.
    Unknown(String),
    /// The quantity cannot change while sources follow the stimulus or tests
    /// choose it for a source.
    QuantityInUse {
        /// The stimulus's name.
        name: String,
        /// How many sources follow it.
        followers: usize,
        /// How many tests choose it for a source.
        tests: usize,
    },
}

impl fmt::Display for StimulusDefinitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The sentence the editor states under the name field, so a name
            // refused here and refused there reads the same.
            Self::Name(name) if name.trim().is_empty() => write!(
                formatter,
                "A stimulus needs a name. A name is one word that starts with a letter or _ \
                 and holds only letters, digits and the characters _ . # : %."
            ),
            Self::Name(name) => write!(
                formatter,
                "'{name}' cannot be a stimulus name. A name is one word that starts with a \
                 letter or _ and holds only letters, digits and the characters _ . # : %."
            ),
            Self::NotASource(kind) => write!(
                formatter,
                "{} is not an independent source, so it has no waveform to drive.",
                crate::schematic::component_palette::primitive_name(*kind)
            ),
            Self::DuplicateName(name) => {
                write!(
                    formatter,
                    "This project already has a stimulus named '{name}'."
                )
            }
            Self::Unknown(name) => write!(formatter, "This project has no stimulus '{name}'."),
            Self::QuantityInUse {
                name,
                followers,
                tests,
            } => {
                let follow = if *followers == 1 {
                    "source follows"
                } else {
                    "sources follow"
                };
                let choose = if *tests == 1 {
                    "test chooses"
                } else {
                    "tests choose"
                };
                match (*followers, *tests) {
                    (_, 0) => write!(formatter, "{followers} {follow} '{name}'")?,
                    (0, _) => write!(formatter, "{tests} {choose} '{name}' for a source")?,
                    _ => write!(
                        formatter,
                        "{followers} {follow} '{name}' and {tests} {choose} it"
                    )?,
                }
                write!(
                    formatter,
                    ", so its quantity cannot change. Duplicate it and change the copy's \
                     quantity instead."
                )
            }
        }
    }
}

impl std::error::Error for StimulusDefinitionError {}

/// Which quantity a stimulus drives.
///
/// Quantity is circuit topology: a voltage source is a branch the solver adds
/// a current unknown for, a current source is an injection into two nodes. A
/// source therefore follows only a stimulus of its own quantity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StimulusKind {
    /// `V`: a voltage source.
    Voltage,
    /// `I`: a current source.
    Current,
}

impl StimulusKind {
    /// The quantity of an independent-source component type, or `None` for
    /// anything else on the sheet.
    #[must_use]
    pub fn of(kind: ComponentType) -> Option<Self> {
        StimulusFamily::of(kind)?;
        Some(match kind {
            ComponentType::VoltageSource
            | ComponentType::VoltageSourceAc
            | ComponentType::VoltageSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::VoltageSourcePwl
            | ComponentType::VoltageSourcePwlFile
            | ComponentType::VoltageSourceExp
            | ComponentType::VoltageSourceSffm
            | ComponentType::VoltageSourceAm
            | ComponentType::VoltageSourcePat
            | ComponentType::VoltageSourceNoise
            | ComponentType::VoltageSourceRandom
            | ComponentType::VoltageSourcePrbs
            | ComponentType::VoltageSourceMultiTone => Self::Voltage,
            _ => Self::Current,
        })
    }

    /// `V` or `I`, the letter a source line is named with.
    #[must_use]
    pub const fn letter(self) -> &'static str {
        match self {
            Self::Voltage => "V",
            Self::Current => "I",
        }
    }

    /// `voltage` or `current`, as a sentence names it.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Voltage => "voltage",
            Self::Current => "current",
        }
    }
}

/// The parameter a wave file names its channel in, counted from 0.
pub const WAVE_CHANNEL: &str = "chan";

/// Whether `bytes` open as a WAV recording does: a RIFF container of WAVE.
#[must_use]
pub fn is_recording(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

/// Which waveform shape a stimulus has.
///
/// One variant per stimulus type. DC and AC are one type: the level and the
/// small-signal magnitude are fields of every type, so a separate AC type
/// would be a second way to write the same line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StimulusFamily {
    /// `DC <level> [AC <magnitude> <phase>]`.
    Dc,
    /// `PULSE(V1 V2 TD TR TF PW PER NP)`.
    Pulse,
    /// `SIN(VO VA FREQ TD THETA PHASE)`.
    Sin,
    /// `PWL(T1 V1 …) [TD=] [R=]`.
    Pwl,
    /// `PWL FILE="…" [TD=] [R=] [TSCALE=] [VSCALE=] [TOFFSET=] [VOFFSET=]`.
    PwlFile,
    /// `WAVEFILE="…" CHAN=n`: one channel of a WAV recording, a sample every
    /// 1/rate. Stored as a `PWL FILE` source that names its channel.
    WaveFile,
    /// `EXP(V1 V2 TD1 TAU1 TD2 TAU2)`.
    Exp,
    /// `SFFM(VO VA FC MDI FM TD PHASEM PHASEC)`.
    Sffm,
    /// `AM(VO VMO VMA FM FC TD PHASEM PHASEC)`.
    Am,
    /// `PAT(VHI VLO TD TR TF TSAMPLE DATA [R=])`.
    Pat,
    /// `DC <offset> TRNOISE(NA NT NALPHA NAMP RTSAM RTSCAPT RTSEMT)`.
    Trnoise,
    /// `TRRANDOM(TYPE TS TD PARAM1 PARAM2)`.
    Trrandom,
    /// `LFSR(VLOW VHIGH TDELAY TRISE TFALL RATE SEED [TAPS])`.
    Prbs,
    /// `SIN(VO VA FREQ TD THETA PHASE) TONE(VA FREQ PHASE) …`.
    MultiTone,
}

impl StimulusFamily {
    /// Every stimulus type, in the order the library lists them.
    pub const ALL: [Self; 14] = [
        Self::Dc,
        Self::Pulse,
        Self::Sin,
        Self::MultiTone,
        Self::Pwl,
        Self::PwlFile,
        Self::WaveFile,
        Self::Exp,
        Self::Sffm,
        Self::Am,
        Self::Pat,
        Self::Prbs,
        Self::Trnoise,
        Self::Trrandom,
    ];

    /// The type of an independent-source component type, or `None` for
    /// anything else on the sheet. A placed AC source is of the DC / AC type.
    #[must_use]
    pub const fn of(kind: ComponentType) -> Option<Self> {
        Some(match kind {
            ComponentType::VoltageSource
            | ComponentType::CurrentSource
            | ComponentType::VoltageSourceAc
            | ComponentType::CurrentSourceAc => Self::Dc,
            ComponentType::VoltageSourcePulse | ComponentType::CurrentSourcePulse => Self::Pulse,
            ComponentType::VoltageSourceSin | ComponentType::CurrentSourceSin => Self::Sin,
            ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => Self::Pwl,
            ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => {
                Self::PwlFile
            }
            ComponentType::VoltageSourceExp | ComponentType::CurrentSourceExp => Self::Exp,
            ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm => Self::Sffm,
            ComponentType::VoltageSourceAm | ComponentType::CurrentSourceAm => Self::Am,
            ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => Self::Pat,
            ComponentType::VoltageSourceNoise | ComponentType::CurrentSourceNoise => Self::Trnoise,
            ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => {
                Self::Trrandom
            }
            ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => Self::Prbs,
            ComponentType::VoltageSourceMultiTone | ComponentType::CurrentSourceMultiTone => {
                Self::MultiTone
            }
            _ => return None,
        })
    }

    /// The component type this type takes on the given quantity.
    #[must_use]
    pub const fn component_type(self, kind: StimulusKind) -> ComponentType {
        match (self, kind) {
            (Self::Dc, StimulusKind::Voltage) => ComponentType::VoltageSource,
            (Self::Dc, StimulusKind::Current) => ComponentType::CurrentSource,
            (Self::Pulse, StimulusKind::Voltage) => ComponentType::VoltageSourcePulse,
            (Self::Pulse, StimulusKind::Current) => ComponentType::CurrentSourcePulse,
            (Self::Sin, StimulusKind::Voltage) => ComponentType::VoltageSourceSin,
            (Self::Sin, StimulusKind::Current) => ComponentType::CurrentSourceSin,
            (Self::Pwl, StimulusKind::Voltage) => ComponentType::VoltageSourcePwl,
            (Self::Pwl, StimulusKind::Current) => ComponentType::CurrentSourcePwl,
            (Self::PwlFile | Self::WaveFile, StimulusKind::Voltage) => {
                ComponentType::VoltageSourcePwlFile
            }
            (Self::PwlFile | Self::WaveFile, StimulusKind::Current) => {
                ComponentType::CurrentSourcePwlFile
            }
            (Self::Exp, StimulusKind::Voltage) => ComponentType::VoltageSourceExp,
            (Self::Exp, StimulusKind::Current) => ComponentType::CurrentSourceExp,
            (Self::Sffm, StimulusKind::Voltage) => ComponentType::VoltageSourceSffm,
            (Self::Sffm, StimulusKind::Current) => ComponentType::CurrentSourceSffm,
            (Self::Am, StimulusKind::Voltage) => ComponentType::VoltageSourceAm,
            (Self::Am, StimulusKind::Current) => ComponentType::CurrentSourceAm,
            (Self::Pat, StimulusKind::Voltage) => ComponentType::VoltageSourcePat,
            (Self::Pat, StimulusKind::Current) => ComponentType::CurrentSourcePat,
            (Self::Trnoise, StimulusKind::Voltage) => ComponentType::VoltageSourceNoise,
            (Self::Trnoise, StimulusKind::Current) => ComponentType::CurrentSourceNoise,
            (Self::Trrandom, StimulusKind::Voltage) => ComponentType::VoltageSourceRandom,
            (Self::Trrandom, StimulusKind::Current) => ComponentType::CurrentSourceRandom,
            (Self::Prbs, StimulusKind::Voltage) => ComponentType::VoltageSourcePrbs,
            (Self::Prbs, StimulusKind::Current) => ComponentType::CurrentSourcePrbs,
            (Self::MultiTone, StimulusKind::Voltage) => ComponentType::VoltageSourceMultiTone,
            (Self::MultiTone, StimulusKind::Current) => ComponentType::CurrentSourceMultiTone,
        }
    }

    /// The type's name in the palette's words, as the type menu and the
    /// editor's heads show it.
    #[must_use]
    pub const fn plain_name(self) -> &'static str {
        match self {
            Self::Dc => "DC / AC",
            Self::Pulse => "Pulse",
            Self::Sin => "Sinusoidal",
            Self::Pwl => "PWL",
            Self::PwlFile => "PWL File",
            Self::WaveFile => "Wave file",
            Self::Exp => "Exponential",
            Self::Sffm => "SFFM",
            Self::Am => "AM",
            Self::Pat => "Pattern",
            Self::Trnoise => "Noise",
            Self::Trrandom => "Random",
            Self::Prbs => "PRBS",
            Self::MultiTone => "Multi-tone",
        }
    }

    /// The SPICE keyword the type's netlist line is written with, where it is
    /// not the plain name in other letters: shown beside the plain name, so a
    /// reader who knows the card finds the type by it.
    #[must_use]
    pub fn keyword(self) -> Option<&'static str> {
        let keyword = match self {
            Self::Dc => "DC",
            Self::Pulse => "PULSE",
            Self::Sin => "SIN",
            Self::Pwl => "PWL",
            Self::PwlFile => "PWL FILE",
            Self::WaveFile => "WAVEFILE",
            Self::Exp => "EXP",
            Self::Sffm => "SFFM",
            Self::Am => "AM",
            Self::Pat => "PAT",
            Self::Trnoise => "TRNOISE",
            Self::Trrandom => "TRRANDOM",
            Self::Prbs => "LFSR",
            Self::MultiTone => "SIN … TONE",
        };
        (!self.plain_name().eq_ignore_ascii_case(keyword) && self != Self::Dc).then_some(keyword)
    }

    /// Whether a search for `query` (in lower case) finds the type: by its
    /// plain name, by the keyword its netlist line spells it with, or by the
    /// everyday name of its waveform, so "sine" finds Sinusoidal and "pwl"
    /// finds PWL.
    #[must_use]
    pub fn answers(self, query: &str) -> bool {
        let everyday: &[&str] = match self {
            Self::Sin => &["sine"],
            Self::Pwl | Self::PwlFile => &["piecewise linear"],
            Self::WaveFile => &["wav"],
            Self::Sffm => &["frequency modulation"],
            Self::Am => &["amplitude modulation"],
            Self::Pat => &["bit pattern"],
            Self::Prbs => &["pseudo-random"],
            Self::Dc
            | Self::Pulse
            | Self::Exp
            | Self::Trnoise
            | Self::Trrandom
            | Self::MultiTone => &[],
        };
        let finds = |text: &str| text.to_lowercase().contains(query);
        finds(self.plain_name())
            || self.keyword().is_some_and(finds)
            || everyday.iter().any(|word| finds(word))
    }

    /// The label as a name fragment, for generating a fresh stimulus name.
    #[must_use]
    pub(super) const fn name_stem(self) -> &'static str {
        match self {
            Self::Dc => "dc",
            Self::Pulse => "pulse",
            Self::Sin => "sin",
            Self::Pwl => "pwl",
            Self::PwlFile => "pwl_file",
            Self::WaveFile => "wave_file",
            Self::Exp => "exp",
            Self::Sffm => "sffm",
            Self::Am => "am",
            Self::Pat => "pat",
            Self::Trnoise => "trnoise",
            Self::Trrandom => "trrandom",
            Self::Prbs => "prbs",
            Self::MultiTone => "tones",
        }
    }
}

/// The bytes of a data file a stimulus reads, kept inside the project.
///
/// The line names a file; the project keeps the file's bytes, so a project
/// that has been zipped and mailed still has its data. The bytes are tied to
/// the file reference they were imported under: a stimulus whose file field
/// names anything else never reads them. The fingerprint is how a run tells
/// the stored bytes apart from the file on disk; it is never shown.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredDataFile {
    reference: String,
    bytes: Arc<[u8]>,
    fingerprint: ContentDigest,
}

impl fmt::Debug for StoredDataFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredDataFile")
            .field("reference", &self.reference)
            .field("bytes", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl StoredDataFile {
    /// Store one imported file under the reference the line names it by.
    #[must_use]
    pub fn new(reference: impl Into<String>, bytes: impl Into<Arc<[u8]>>) -> Self {
        let bytes = bytes.into();
        Self {
            reference: reference.into().trim().to_owned(),
            fingerprint: fingerprint(&bytes),
            bytes,
        }
    }

    /// The file reference the bytes were imported under, as the line spells it.
    #[must_use]
    pub fn reference(&self) -> &str {
        &self.reference
    }

    /// The same bytes, held for `reference`.
    #[must_use]
    pub fn under(&self, reference: &str) -> Self {
        Self {
            reference: reference.trim().to_owned(),
            bytes: Arc::clone(&self.bytes),
            fingerprint: self.fingerprint,
        }
    }

    /// The file's own name: the last segment of the reference.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.reference
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&self.reference)
    }

    /// The stored bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The stored bytes, shared rather than copied: a reader holding them
    /// as long as it likes keeps one copy of the table, not two.
    #[must_use]
    pub fn shared_bytes(&self) -> Arc<[u8]> {
        Arc::clone(&self.bytes)
    }

    /// The stored bytes as text, when they are text.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok()
    }

    /// Whether the bytes are a WAV recording rather than a table.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        is_recording(&self.bytes)
    }

    /// The bytes' fingerprint. An internal key: never product text.
    #[must_use]
    pub const fn fingerprint(&self) -> ContentDigest {
        self.fingerprint
    }

    /// Whether these bytes were imported under `reference`.
    ///
    /// Path separators are compared as one, so a reference typed with the
    /// other slash still names the same file; anything else is another file.
    #[must_use]
    pub fn is_for(&self, reference: &str) -> bool {
        let normalise = |text: &str| text.trim().replace('\\', "/");
        normalise(&self.reference) == normalise(reference)
    }
}

/// SHA-256 of a stored file's bytes.
fn fingerprint(bytes: &[u8]) -> ContentDigest {
    use sha2::Digest as _;
    ContentDigest::from_bytes(sha2::Sha256::digest(bytes).into())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDataFileRecord {
    reference: String,
    bytes: String,
}

impl Serialize for StoredDataFile {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StoredDataFileRecord {
            reference: self.reference.clone(),
            bytes: BASE64.encode(&self.bytes),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StoredDataFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let record = StoredDataFileRecord::deserialize(deserializer)?;
        let bytes = BASE64
            .decode(record.bytes.as_bytes())
            .map_err(|error| D::Error::custom(format!("stored data file bytes: {error}")))?;
        Ok(Self::new(record.reference, bytes))
    }
}

/// One reusable stimulus this project owns.
///
/// `value` and `params` are spelled exactly as a placed source spells its two
/// fields: the first positional argument of the waveform, and the rest as a
/// SPICE `key=value` string. They hold only what the stimulus owns, the
/// left column of [`super::ownership`]; a follower keeps the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StimulusDefinition {
    id: StimulusId,
    name: String,
    component_type: ComponentType,
    /// The primary positional field, as `Component::value` holds it.
    #[serde(default)]
    pub value: String,
    /// The remaining driven fields, as `Component::params` holds them.
    #[serde(default)]
    pub params: String,
    /// What this stimulus is for, in the author's own words.
    #[serde(default)]
    pub purpose: String,
    /// The stored bytes of the file a `PWL FILE=` stimulus reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_file: Option<StoredDataFile>,
}

impl StimulusDefinition {
    /// A fresh stimulus of one placeable type, with a new id.
    ///
    /// Refuses a name that is not a single SPICE identifier and a component
    /// type that is not an independent source; uniqueness is the library's to
    /// enforce, because only the library knows what it holds. A placed AC
    /// source's type is taken as the DC / AC type on the plain DC component.
    pub fn new(
        name: impl Into<String>,
        component_type: ComponentType,
    ) -> Result<Self, StimulusDefinitionError> {
        let name = name.into();
        if !is_spice_identifier(&name) {
            return Err(StimulusDefinitionError::Name(name));
        }
        let (Some(family), Some(kind)) = (
            StimulusFamily::of(component_type),
            StimulusKind::of(component_type),
        ) else {
            return Err(StimulusDefinitionError::NotASource(component_type));
        };
        let component_type = family.component_type(kind);
        Ok(Self {
            id: StimulusId::new(),
            name,
            component_type,
            value: String::new(),
            params: super::defaults::created_params_text(component_type),
            purpose: String::new(),
            data_file: None,
        })
    }

    /// The stimulus's id, stable for its whole life.
    #[must_use]
    pub const fn id(&self) -> StimulusId {
        self.id
    }

    /// The stimulus's name, unique in its library.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The component type a follower of this stimulus is drawn as.
    #[must_use]
    pub const fn component_type(&self) -> ComponentType {
        self.component_type
    }

    /// The waveform type.
    ///
    /// Total, because the constructor already refused every type that has none.
    /// A `PWL FILE` source that names a channel is a wave file.
    #[must_use]
    pub fn family(&self) -> StimulusFamily {
        match StimulusFamily::of(self.component_type).unwrap_or(StimulusFamily::Dc) {
            StimulusFamily::PwlFile if self.plays_a_channel() => StimulusFamily::WaveFile,
            family => family,
        }
    }

    /// Whether the line plays one channel of a WAV file.
    fn plays_a_channel(&self) -> bool {
        crate::parameters::parse_params_string(&self.params)
            .get(WAVE_CHANNEL)
            .is_some_and(|channel| !channel.trim().is_empty())
    }

    /// The quantity driven.
    ///
    /// Total, for the same reason [`Self::family`] is.
    #[must_use]
    pub fn kind(&self) -> StimulusKind {
        StimulusKind::of(self.component_type).unwrap_or(StimulusKind::Voltage)
    }

    /// The same stimulus, with the same id, under a different type.
    ///
    /// Everything every type shares is kept: the DC level, the AC magnitude
    /// and phase and the distortion tones. So is every field both types'
    /// sheets show under the same name in the same unit, which is a field
    /// both mean the same thing by (a delay is `td` in both, an offset `vo`,
    /// a first level `v1`). A name only one sheet shows is not carried, even
    /// where the other type's line reads it: a sine's `phase` is a pulse's
    /// pulse count to the pulse writer, and the pulse sheet shows no `phase`.
    /// The DC / AC type keeps its level in the primary value and every other
    /// type in `dc`, so the level moves between the two. Another type's first
    /// field, which the editor writes as the primary value (a pulse's `v1`),
    /// is carried as any other field is. The rest resets to
    /// the new type's defaults, and what a new stimulus of the type is made
    /// with is added (a multi-tone sine's added tone).
    #[must_use]
    pub fn with_family(&self, family: StimulusFamily) -> Self {
        let from = self.family();
        let component_type = family.component_type(self.kind());
        if family == from {
            return self.clone();
        }
        let mut params = crate::parameters::parse_params_string(&self.params);
        let level = self.value.trim();
        let primary = crate::properties::component::get_primary_property_name;
        let (old_primary, new_primary) = (primary(self.component_type), primary(component_type));
        // The primary value is the old type's first field, and is carried as
        // that field is.
        if from != StimulusFamily::Dc && !level.is_empty() {
            params.insert(old_primary.to_owned(), level.to_owned());
        }
        let sheets = crate::properties::PropertyCatalog::shared();
        let (old, new) = (sheets.get(self.component_type), sheets.get(component_type));
        let shown_alike = |key: &str| {
            let key = key.to_ascii_lowercase();
            let (old, new) = (
                old.and_then(|sheet| sheet.get(&key)),
                new.and_then(|sheet| sheet.get(&key)),
            );
            matches!((old, new), (Some(old), Some(new)) if old.unit == new.unit)
        };
        params.retain(|key, _| super::ownership::is_shared_drive_field(key) || shown_alike(key));
        if family == StimulusFamily::WaveFile {
            // A wave file's line takes its file and its channel and nothing
            // else: the loader's scaling and delay are not WAVEFILE's.
            params.retain(|key, _| super::ownership::is_shared_drive_field(key) || key == "file");
            params.insert(WAVE_CHANNEL.to_owned(), "0".to_owned());
        }
        for (key, value) in super::defaults::created_params(component_type) {
            params.entry(key).or_insert(value);
        }
        let mut value = String::new();
        match (from, family) {
            (StimulusFamily::Dc, _) => {
                if !level.is_empty() {
                    params.insert("dc".to_owned(), level.to_owned());
                }
            }
            (_, StimulusFamily::Dc) => {
                if let Some(level) = params.remove("dc") {
                    value = level;
                }
            }
            // A first field both types lead with stays the primary value.
            _ if !level.is_empty() && old_primary == new_primary => {
                if let Some(level) = params.remove(new_primary) {
                    value = level;
                }
            }
            _ => {}
        }
        Self {
            id: self.id,
            name: self.name.clone(),
            component_type,
            value,
            params: crate::parameters::format_params_string(&params),
            purpose: self.purpose.clone(),
            data_file: match family {
                StimulusFamily::PwlFile | StimulusFamily::WaveFile => self.data_file.clone(),
                _ => None,
            },
        }
    }

    /// The fields this stimulus holds a value in, split by whether `changed`
    /// still holds the same value: what a change of type to `changed` kept,
    /// and what it could not keep.
    ///
    /// Each is the field's key as the parameter string spells it, the DC
    /// level as `dc` whichever type holds it, in the order this stimulus's
    /// sheet lists them.
    #[must_use]
    pub fn values_kept_in(&self, changed: &Self) -> (Vec<String>, Vec<String>) {
        let (held, now) = (self.held_values(), changed.held_values());
        let sheet = crate::properties::PropertyCatalog::shared().get(self.component_type);
        let mut keys: Vec<&String> = held.keys().collect();
        keys.sort_by_key(|key| {
            (
                sheet
                    .and_then(|sheet| sheet.get(key))
                    .map_or(i32::MAX, |field| field.display_order),
                (*key).clone(),
            )
        });
        let (kept, lost): (Vec<&String>, Vec<&String>) = keys
            .into_iter()
            .partition(|key| now.get(*key) == held.get(*key));
        (
            kept.into_iter().cloned().collect(),
            lost.into_iter().cloned().collect(),
        )
    }

    /// Every field holding a value, by its lower-case key: the primary value
    /// under its field's key, which is `dc` for the DC / AC type.
    fn held_values(&self) -> std::collections::HashMap<String, String> {
        let mut held: std::collections::HashMap<String, String> =
            crate::parameters::parse_params_string(&self.params)
                .into_iter()
                .filter(|(_, value)| !value.trim().is_empty())
                .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
                .collect();
        if !self.value.trim().is_empty() {
            held.insert(
                crate::properties::component::get_primary_property_name(self.component_type)
                    .to_owned(),
                self.value.trim().to_owned(),
            );
        }
        held
    }

    /// The same stimulus on the other quantity, keeping its shape.
    ///
    /// The level fields a type spells per quantity are renamed with it
    /// (`v1`↔`i1`, `v2`↔`i2`, `vo`↔`io`, `va`↔`ia`), so the switched
    /// stimulus still writes a line the netlister accepts. Every other field
    /// keeps its spelling, and every number keeps its value: whether 5 V
    /// should have become 5 A is the author's decision.
    #[must_use]
    pub fn with_kind(&self, kind: StimulusKind) -> Self {
        let mut switched = self.clone();
        switched.component_type = self.family().component_type(kind);
        if kind == self.kind() {
            return switched;
        }
        let renames = super::ownership::quantity_field_renames(self.family());
        let params = crate::parameters::parse_params_string(&self.params)
            .into_iter()
            .map(|(key, value)| {
                let renamed = renames
                    .iter()
                    .find_map(|(voltage, current)| match kind {
                        StimulusKind::Current if key == *voltage => Some(*current),
                        StimulusKind::Voltage if key == *current => Some(*voltage),
                        _ => None,
                    })
                    .map_or(key, str::to_owned);
                (renamed, value)
            })
            .collect();
        switched.params = crate::parameters::format_params_string(&params);
        switched
    }

    /// Rename the stimulus, refusing anything that is not an identifier.
    ///
    /// Sources follow the stimulus by id, so a rename changes nothing for
    /// them.
    pub fn rename(&mut self, name: impl Into<String>) -> Result<(), StimulusDefinitionError> {
        let name = name.into();
        if !is_spice_identifier(&name) {
            return Err(StimulusDefinitionError::Name(name));
        }
        self.name = name.trim().to_owned();
        Ok(())
    }

    /// A copy of this stimulus under a new id and name.
    ///
    /// The only way to make one stimulus out of another: a clone keeps the
    /// id, and two records with one id would make every follower of the
    /// original answer to the copy as well.
    #[must_use]
    pub fn copy_as(&self, name: impl Into<String>) -> Self {
        Self {
            id: StimulusId::new(),
            name: name.into(),
            ..self.clone()
        }
    }

    /// What this stimulus says, under `held`'s id: what replacing `held` with
    /// a stimulus brought from elsewhere leaves in the library.
    ///
    /// The held id stays, so every source that follows `held` follows the
    /// replacement; the id this record came with is never kept.
    #[must_use]
    pub fn in_place_of(&self, held: &StimulusDefinition) -> Self {
        Self {
            id: held.id,
            ..self.clone()
        }
    }

    /// This stimulus with its parameter text canonicalized, so two records
    /// compare on what they say rather than on the order their keys happen
    /// to sit in.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            value: self.value.trim().to_owned(),
            params: normalize_params(&self.params),
            ..self.clone()
        }
    }
}

pub use crate::parameters::normalize_params;

/// Whether a name is one unquoted word the netlist reader accepts.
///
/// The engine's own lexer decides, rather than a character class written here:
/// a stimulus's name is what the deck comment and every surface name it by,
/// and the only authority on what that may be is the reader that will parse
/// the deck.
#[must_use]
pub fn is_spice_identifier(name: &str) -> bool {
    use rspice_core_netlist::netlist::lexer::TokenKind;

    let name = name.trim();
    if name.is_empty()
        || name != name.trim()
        || name
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return false;
    }
    let Ok(tokens) = rspice_core_netlist::netlist::lexer::tokenize(name) else {
        return false;
    };
    tokens.len() == 2 && matches!(tokens[0].kind, TokenKind::Ident(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stimulus(kind: ComponentType, value: &str, params: &str) -> StimulusDefinition {
        let mut stimulus = StimulusDefinition::new("s", kind).expect("stimulus");
        stimulus.value = value.to_owned();
        stimulus.params = params.to_owned();
        stimulus
    }

    #[test]
    fn every_stimulus_type_round_trips_through_type_and_quantity() {
        let mut seen = Vec::new();
        for family in StimulusFamily::ALL {
            for kind in [StimulusKind::Voltage, StimulusKind::Current] {
                let component_type = family.component_type(kind);
                // A wave file is a PWL FILE source that names its channel.
                let typed = match family {
                    StimulusFamily::WaveFile => StimulusFamily::PwlFile,
                    family => family,
                };
                assert_eq!(StimulusFamily::of(component_type), Some(typed));
                assert_eq!(StimulusKind::of(component_type), Some(kind));
                seen.push(component_type);
            }
        }
        seen.sort_by_key(|kind| format!("{kind:?}"));
        seen.dedup();
        assert_eq!(seen.len(), 26);
    }

    #[test]
    fn a_placed_ac_source_type_makes_a_dc_ac_stimulus() {
        let stimulus =
            StimulusDefinition::new("vin", ComponentType::VoltageSourceAc).expect("stimulus");
        assert_eq!(stimulus.component_type(), ComponentType::VoltageSource);
        assert_eq!(stimulus.family(), StimulusFamily::Dc);
        assert_eq!(stimulus.family().plain_name(), "DC / AC");
    }

    /// A search finds a type by its plain name, by its keyword and by the
    /// waveform's everyday name.
    #[test]
    fn a_search_finds_a_type_by_its_name_its_keyword_or_its_everyday_name() {
        assert!(StimulusFamily::Sin.answers("sinusoidal"));
        assert!(StimulusFamily::Sin.answers("sin"));
        assert!(StimulusFamily::Sin.answers("sine"));
        assert!(StimulusFamily::Pat.answers("pat"));
        assert!(StimulusFamily::Pwl.answers("piecewise"));
        assert!(!StimulusFamily::Pulse.answers("sine"));
    }

    #[test]
    fn a_stimulus_refuses_a_type_that_is_not_an_independent_source() {
        assert_eq!(
            StimulusDefinition::new("vin", ComponentType::Resistor),
            Err(StimulusDefinitionError::NotASource(ComponentType::Resistor))
        );
    }

    #[test]
    fn a_stimulus_refuses_a_name_the_netlist_reader_would_not_accept() {
        for name in ["", " ", "two words", "va=1", "\"quoted\""] {
            assert!(
                StimulusDefinition::new(name, ComponentType::VoltageSourceSin).is_err(),
                "'{name}' should not be a stimulus name"
            );
        }
        for name in ["vin", "sensor_diff_1k", "VDD_OPERATE", "step2"] {
            assert!(
                StimulusDefinition::new(name, ComponentType::VoltageSourceSin).is_ok(),
                "'{name}' should be a stimulus name"
            );
        }
    }

    #[test]
    fn every_new_stimulus_and_every_copy_has_its_own_id() {
        let first = stimulus(ComponentType::VoltageSourceSin, "0", "va=1");
        let second = stimulus(ComponentType::VoltageSourceSin, "0", "va=1");
        assert_ne!(first.id(), second.id());
        let copy = first.copy_as("s_copy");
        assert_ne!(copy.id(), first.id());
        assert_eq!(copy.params, first.params);
        assert_eq!(copy.name(), "s_copy");
    }

    #[test]
    fn a_rename_keeps_the_id() {
        let mut stimulus = stimulus(ComponentType::VoltageSourceSin, "0", "va=1");
        let id = stimulus.id();
        stimulus.rename("renamed").expect("rename");
        assert_eq!(stimulus.id(), id);
        assert!(stimulus.rename("two words").is_err());
        assert_eq!(stimulus.name(), "renamed");
    }

    #[test]
    fn a_type_change_keeps_the_level_the_small_signal_and_the_shared_fields() {
        let sin = stimulus(
            ComponentType::VoltageSourceSin,
            "",
            "vo=0.5 va=1 freq=1k td=10u dc=0.9 ac=1 acphase=90 distof1_mag=0.1",
        );
        let pulse = sin.with_family(StimulusFamily::Pulse);
        assert_eq!(pulse.id(), sin.id());
        assert_eq!(pulse.component_type(), ComponentType::VoltageSourcePulse);
        let params = crate::parameters::parse_params_string(&pulse.params);
        for (key, value) in [
            ("td", "10u"),
            ("dc", "0.9"),
            ("ac", "1"),
            ("acphase", "90"),
            ("distof1_mag", "0.1"),
        ] {
            assert_eq!(params.get(key).map(String::as_str), Some(value), "{key}");
        }
        assert!(!params.contains_key("va"));
        assert!(!params.contains_key("freq"));

        let sffm = sin.with_family(StimulusFamily::Sffm);
        let params = crate::parameters::parse_params_string(&sffm.params);
        assert_eq!(params.get("vo").map(String::as_str), Some("0.5"));
        assert_eq!(params.get("va").map(String::as_str), Some("1"));
    }

    /// A field is carried only where the new type's sheet shows it with the
    /// same meaning. A sine's phase is not a pulse's: the pulse writer reads
    /// `phase` as its pulse count, so a carried phase of 90 would stop the
    /// pulse train after 90 pulses.
    #[test]
    fn a_type_change_never_carries_a_field_the_new_type_reads_as_something_else() {
        for kind in [
            ComponentType::VoltageSourceSin,
            ComponentType::CurrentSourceSin,
        ] {
            let sin = stimulus(kind, "", "freq=1k td=5u phase=90");
            let pulse = sin.with_family(StimulusFamily::Pulse);
            let params = crate::parameters::parse_params_string(&pulse.params);
            assert!(!params.contains_key("phase"), "{kind:?}: {params:?}");
            assert!(!params.contains_key("np"), "{kind:?}: {params:?}");
            assert_eq!(params.get("td").map(String::as_str), Some("5u"), "{kind:?}");
        }
    }

    /// A pulse's first level, which the editor holds as the primary value, is
    /// an exponential's first level too and is kept. What the exponential has
    /// no field for is what the change could not keep, in the pulse sheet's
    /// order.
    #[test]
    fn a_type_change_keeps_the_first_field_and_names_what_it_could_not_keep() {
        let pulse = stimulus(
            ComponentType::VoltageSourcePulse,
            "0.2",
            "v2=3.3 td=1u tr=2n pw=5u dc=0.1 ac=1",
        );
        let exp = pulse.with_family(StimulusFamily::Exp);
        assert_eq!(exp.value, "0.2");
        let (kept, lost) = pulse.values_kept_in(&exp);
        assert_eq!(kept, ["v1", "v2", "dc", "ac"]);
        assert_eq!(lost, ["td", "tr", "pw"]);

        let sin = pulse.with_family(StimulusFamily::Sin);
        assert_eq!(sin.value, "");
        assert!(!crate::parameters::parse_params_string(&sin.params).contains_key("v1"));
        let (_, lost) = pulse.values_kept_in(&sin);
        assert_eq!(lost, ["v1", "v2", "tr", "pw"]);
    }

    #[test]
    fn the_level_moves_between_the_dc_ac_value_and_every_other_types_dc_field() {
        let dc = stimulus(ComponentType::VoltageSource, "1.8", "ac=1");
        let pulse = dc.with_family(StimulusFamily::Pulse);
        assert_eq!(pulse.value, "");
        let params = crate::parameters::parse_params_string(&pulse.params);
        assert_eq!(params.get("dc").map(String::as_str), Some("1.8"));
        assert_eq!(params.get("ac").map(String::as_str), Some("1"));

        let back = pulse.with_family(StimulusFamily::Dc);
        assert_eq!(back.value, "1.8");
        assert!(!crate::parameters::parse_params_string(&back.params).contains_key("dc"));
    }

    #[test]
    fn a_quantity_switch_renames_the_level_fields_of_pulse_sine_and_exponential() {
        for (kind, params, expected) in [
            (
                ComponentType::VoltageSourcePulse,
                "v1=0 v2=3.3 pw=1u",
                "i1=0 i2=3.3 pw=1u",
            ),
            (
                ComponentType::VoltageSourceSin,
                "vo=1 va=2 freq=1k",
                "freq=1k io=1 ia=2",
            ),
            (
                ComponentType::VoltageSourceExp,
                "v1=0 v2=1 tau1=1u",
                "i1=0 i2=1 tau1=1u",
            ),
        ] {
            let voltage = stimulus(kind, "", params);
            let current = voltage.with_kind(StimulusKind::Current);
            assert_eq!(current.kind(), StimulusKind::Current);
            assert_eq!(
                normalize_params(&current.params),
                normalize_params(expected),
                "{kind:?}"
            );
            let back = current.with_kind(StimulusKind::Voltage);
            assert_eq!(
                normalize_params(&back.params),
                normalize_params(params),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_type_change_away_from_pwl_file_drops_the_stored_bytes() {
        let mut stimulus = stimulus(ComponentType::VoltageSourcePwlFile, "", "file=step.csv");
        stimulus.data_file = Some(StoredDataFile::new("step.csv", b"0 0\n1e-9 1\n".to_vec()));
        assert!(
            stimulus
                .with_family(StimulusFamily::PwlFile)
                .data_file
                .is_some()
        );
        assert!(
            stimulus
                .with_family(StimulusFamily::Pwl)
                .data_file
                .is_none()
        );
    }

    #[test]
    fn stored_bytes_belong_to_the_reference_they_were_imported_under() {
        let stored = StoredDataFile::new("data/step.csv", b"0 0\n".to_vec());
        assert!(stored.is_for("data/step.csv"));
        assert!(stored.is_for(" data\\step.csv "));
        assert!(!stored.is_for("data/other.csv"));
        assert!(!stored.is_for("step.csv"));
        assert_eq!(stored.file_name(), "step.csv");
    }

    #[test]
    fn a_stimulus_with_stored_bytes_round_trips_through_the_document() {
        let mut stimulus = stimulus(ComponentType::VoltageSourcePwlFile, "", "file=step.csv");
        stimulus.data_file = Some(StoredDataFile::new("step.csv", vec![0, 159, 146, 150]));
        let encoded = ron::ser::to_string(&stimulus).expect("serialize");
        let decoded: StimulusDefinition = ron::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, stimulus);
        assert_eq!(
            decoded.data_file.as_ref().map(StoredDataFile::bytes),
            Some([0_u8, 159, 146, 150].as_slice())
        );
    }

    #[test]
    fn normalization_ignores_parameter_order() {
        let first = stimulus(ComponentType::VoltageSourceSin, "", "va=1 vo=0 freq=1k");
        let mut second = first.clone();
        second.params = "freq=1k  vo=0  va=1".to_owned();

        assert_ne!(first, second);
        assert_eq!(first.normalized(), second.normalized());
    }
}
