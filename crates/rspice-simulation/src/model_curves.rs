//! Characteristic curves: what a device model does, computed by the engine.
//!
//! A [`CurveRequest`] names a model (a `.model` card, or a subcircuit with
//! the role of each of its pins), a [`Fixture`] (the bench the device is
//! measured on: a diode's forward I-V, a MOSFET's output family, an
//! op-amp's open-loop gain) and the fixture's [`Biases`], temperature among
//! them. [`run`] writes the fixture's deck around the model's own text,
//! parses it as every run parses its deck, and solves it through the
//! engine's cancellable entries, so a raised abort stops it between and
//! inside solves. The answer is a [`CurveSet`]: panes of named curves with
//! their axes and units. A curve the engine could not solve carries the
//! engine's message in its place.
//!
//! Nothing here draws or guesses a curve: every value is a solve of the
//! model's own text. A request is identified by [`CurveKey`], the digest of
//! the model's text together with the fixture and the biases, which is what
//! a cache of answers keys on.

use rspice_model_library::SourceBytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

mod datasheet;
mod deck;
mod fit;
mod fixtures;
#[cfg(not(target_arch = "wasm32"))]
mod job;
mod solve;
#[cfg(test)]
mod tests;

pub use datasheet::{
    BenchPlots, DatasheetBiases, DatasheetPoints, PlottedQuantity, TEMPERATURE, curve_at,
    fit_error_percent, relative_error, unit_scale, units_of,
};
pub use fit::{
    FitAnswer, FitOutcome, FitParameter, FitRequest, FitStep, FitTask, decode_fit_answer,
    decode_fit_request, decode_fit_step, encode_fit_answer, encode_fit_request, encode_fit_step,
    fit, four_figures, model_at, text_at,
};
pub use fixtures::{BiasField, BiasKind};
#[cfg(not(target_arch = "wasm32"))]
pub use job::{CurveJob, FitJob};

/// The revision of the request and answer the browser worker exchanges.
/// Bumped whenever either changes shape.
pub const MODEL_CURVES_PROTOCOL_VERSION: u32 = 4;

/// Which way a device conducts: an n-type device, or its p-type mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Polarity {
    N,
    P,
}

impl Polarity {
    /// The sign every bias and every reading of the device takes: a p-type
    /// device is measured on the mirror of its n-type bench, and read back
    /// as the magnitudes a datasheet plots.
    const fn sign(self) -> f64 {
        match self {
            Self::N => 1.0,
            Self::P => -1.0,
        }
    }
}

/// The kind of device a fixture measures, which fixes the benches it has
/// and how a card of it is instantiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CurveDevice {
    /// A junction diode: `D anode cathode`.
    Diode,
    /// A bipolar transistor: `Q collector base emitter`.
    Bipolar(Polarity),
    /// A MOSFET with a bulk terminal: `M drain gate source bulk`. A vertical
    /// power MOSFET is one too.
    Mosfet(Polarity),
    /// A silicon-on-insulator MOSFET: `M drain gate source substrate body`,
    /// whose card needs its width and length on the instance.
    SoiMosfet(Polarity),
    /// A junction FET: `J drain gate source`.
    Jfet(Polarity),
    /// A MESFET: `Z drain gate source`.
    Mesfet(Polarity),
    /// An operational amplifier, always a subcircuit.
    OpAmp,
}

impl CurveDevice {
    /// The benches this kind of device is measured on, in the order a reader
    /// meets them.
    #[must_use]
    pub const fn fixtures(self) -> &'static [Fixture] {
        match self {
            Self::Diode => &[
                Fixture::DiodeForward,
                Fixture::DiodeReverse,
                Fixture::DiodeCapacitance,
                Fixture::DiodeRecovery,
            ],
            Self::Bipolar(_) => &[
                Fixture::BipolarOutput,
                Fixture::BipolarGummel,
                Fixture::BipolarGain,
            ],
            Self::Mosfet(_) | Self::SoiMosfet(_) => &[
                Fixture::MosTransfer,
                Fixture::MosOutput,
                Fixture::MosOnResistance,
                Fixture::MosOnResistanceTemperature,
                Fixture::MosCapacitance,
                Fixture::MosGateCharge,
            ],
            Self::Jfet(_) | Self::Mesfet(_) => &[Fixture::FetTransfer, Fixture::FetOutput],
            Self::OpAmp => &[
                Fixture::OpAmpOpenLoop,
                Fixture::OpAmpStep,
                Fixture::OpAmpSwing,
            ],
        }
    }

    const fn polarity(self) -> Polarity {
        match self {
            Self::Bipolar(polarity)
            | Self::Mosfet(polarity)
            | Self::SoiMosfet(polarity)
            | Self::Jfet(polarity)
            | Self::Mesfet(polarity) => polarity,
            Self::Diode | Self::OpAmp => Polarity::N,
        }
    }

    /// The terminals a fixture connects, each of which a subcircuit's pin map
    /// must name.
    const fn terminals(self) -> &'static [Terminal] {
        match self {
            Self::Diode => &[Terminal::Anode, Terminal::Cathode],
            Self::Bipolar(_) => &[Terminal::Collector, Terminal::Base, Terminal::Emitter],
            Self::Mosfet(_) | Self::SoiMosfet(_) | Self::Jfet(_) | Self::Mesfet(_) => {
                &[Terminal::Drain, Terminal::Gate, Terminal::Source]
            }
            Self::OpAmp => &[
                Terminal::NonInverting,
                Terminal::Inverting,
                Terminal::PositiveSupply,
                Terminal::NegativeSupply,
                Terminal::Output,
            ],
        }
    }
}

/// What a device terminal is, as a fixture connects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Terminal {
    Anode,
    Cathode,
    Collector,
    Base,
    Emitter,
    /// A bipolar's substrate or an SOI MOSFET's back gate: tied to ground.
    Substrate,
    Drain,
    Gate,
    Source,
    /// A MOSFET's bulk or an SOI MOSFET's body: tied to its source.
    Bulk,
    NonInverting,
    Inverting,
    PositiveSupply,
    NegativeSupply,
    Output,
}

/// How the model is written, and so how a fixture instantiates it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CurveModelForm {
    /// A `.model` card: the fixture writes the device's own instance line.
    Card,
    /// A subcircuit: the fixture writes an `X` line, one node per pin in the
    /// subcircuit's own order. A pin no role names is tied to ground.
    Subcircuit { pins: Vec<Option<Terminal>> },
}

/// One file the model's text is read from, by its name relative to the
/// first file of its library, which is its root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelSourceFile {
    pub name: String,
    /// What it holds: a file the project keeps is shared with the project,
    /// not copied.
    pub source: SourceBytes,
}

impl ModelSourceFile {
    /// The file `name`, holding `text`.
    #[must_use]
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: text.into().into_bytes().into(),
        }
    }
}

/// An include one of a library's files writes, and the file of the library
/// it reads, each file named as [`ModelSourceFile::name`] names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelSourceInclude {
    pub file: String,
    pub requested: String,
    pub reads: String,
}

/// One library a deck reads: a model file of the project with the files it
/// includes, or a card given as its text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CurveLibrary {
    /// The name the project lists it by, which a part names its source by.
    pub name: String,
    /// Its files: the root first, then those it includes, each named from
    /// the folder that holds them all.
    pub sources: Vec<ModelSourceFile>,
    /// Which of its files each include reads, as the project recorded it
    /// when the file was added. A run reads an include through these before
    /// it looks beside the file that writes it, and so does the deck.
    pub includes: Vec<ModelSourceInclude>,
    /// The sections of the root the deck reads, in order, as a `.lib`
    /// statement reads each; none reads the root whole.
    pub sections: Vec<String>,
    /// Whether the project keeps it as models of its own, each section of
    /// which writes a whole card in place of its base card.
    pub project_owned: bool,
}

impl CurveLibrary {
    /// A library of one file, `name`, read whole.
    #[must_use]
    pub fn file(name: impl Into<String>, text: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            sources: vec![ModelSourceFile::new(name.clone(), text)],
            name,
            includes: Vec::new(),
            sections: Vec::new(),
            project_owned: false,
        }
    }
}

/// The model a fixture measures.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CurveModel {
    /// The name the fixture instantiates.
    pub name: String,
    pub device: CurveDevice,
    pub form: CurveModelForm,
    /// Every library the deck reads, in the order a run of the project
    /// looks a name up in: the model's own, holding its card or its
    /// subcircuit, and each other library the run reads, for the
    /// parameters, cards and subcircuits they share.
    pub libraries: Vec<CurveLibrary>,
    /// Which of `libraries` holds the model. Its text comes first in the
    /// deck, and of a name it and another library both define it keeps its
    /// own definition, as a run keeps it for a part that names its library.
    pub own: usize,
    /// Parameters written on the instance after the model's name, as
    /// `w=10u l=1u`.
    pub instance_parameters: String,
}

impl CurveModel {
    /// A `.model` card given as its text.
    #[must_use]
    pub fn card(name: impl Into<String>, device: CurveDevice, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            device,
            form: CurveModelForm::Card,
            libraries: vec![CurveLibrary::file("model.lib", text)],
            own: 0,
            instance_parameters: String::new(),
        }
    }

    /// A subcircuit given as its text, with the role of each of its pins.
    #[must_use]
    pub fn subcircuit(
        name: impl Into<String>,
        device: CurveDevice,
        text: impl Into<String>,
        pins: Vec<Option<Terminal>>,
    ) -> Self {
        Self {
            form: CurveModelForm::Subcircuit { pins },
            ..Self::card(name, device, text)
        }
    }

    /// The library that holds the model.
    #[must_use]
    pub fn own_library(&self) -> Option<&CurveLibrary> {
        self.libraries.get(self.own)
    }

    /// The digest of everything the model's answer depends on: every file
    /// the deck reads, by its own digest, and how the fixture instantiates
    /// the model.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        let mut field = |bytes: &[u8]| {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        };
        field(self.name.as_bytes());
        field(format!("{:?}", self.device).as_bytes());
        field(format!("{:?}", self.form).as_bytes());
        for library in &self.libraries {
            field(library.name.as_bytes());
            field(&(library.sources.len() as u64).to_le_bytes());
            for file in &library.sources {
                field(file.name.as_bytes());
                field(file.source.digest().as_bytes());
            }
            field(&(library.sections.len() as u64).to_le_bytes());
            for section in &library.sections {
                field(section.as_bytes());
            }
            field(&[u8::from(library.project_owned)]);
        }
        field(&(self.own as u64).to_le_bytes());
        field(self.instance_parameters.as_bytes());
        hasher.finalize().into()
    }
}

/// A bench a device is measured on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Fixture {
    DiodeForward,
    DiodeReverse,
    DiodeCapacitance,
    DiodeRecovery,
    BipolarOutput,
    BipolarGummel,
    BipolarGain,
    MosTransfer,
    MosOutput,
    MosOnResistance,
    MosOnResistanceTemperature,
    MosCapacitance,
    MosGateCharge,
    FetTransfer,
    FetOutput,
    OpAmpOpenLoop,
    OpAmpStep,
    OpAmpSwing,
}

/// One bias of a fixture: a single value, a range one axis spans, or the
/// values a family steps through.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BiasValue {
    Value(f64),
    Range { from: f64, to: f64 },
    Steps(Vec<f64>),
}

/// Every bias of one fixture: the temperatures it is drawn at, and one value
/// per field of [`Fixture::fields`], in that order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Biases {
    /// The temperatures, in °C, each curve is drawn at. A family at several
    /// temperatures is one request.
    pub temperatures: Vec<f64>,
    pub values: Vec<BiasValue>,
}

impl Biases {
    /// The bits the biases are identified by: every value exactly, so two
    /// requests that differ only in the last digit are two answers.
    fn identity(&self) -> Vec<u64> {
        let mut bits = vec![self.temperatures.len() as u64];
        bits.extend(self.temperatures.iter().map(|value| value.to_bits()));
        for value in &self.values {
            match value {
                BiasValue::Value(value) => bits.extend([0, value.to_bits()]),
                BiasValue::Range { from, to } => bits.extend([1, from.to_bits(), to.to_bits()]),
                BiasValue::Steps(steps) => {
                    bits.extend([2, steps.len() as u64]);
                    bits.extend(steps.iter().map(|value| value.to_bits()));
                }
            }
        }
        bits
    }
}

/// What to measure: a model, on a fixture, at its biases. With no biases the
/// fixture takes its defaults, from the card's own ratings where it states
/// them, and the answer says which it used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveRequest {
    pub model: CurveModel,
    pub fixture: Fixture,
    pub biases: Option<Biases>,
    /// What datasheet points laid over the curves ask of the biases, where
    /// `biases` names none.
    pub datasheet: Option<DatasheetBiases>,
}

impl CurveRequest {
    /// The request's identity: the digest of the model's text, the fixture,
    /// and the biases.
    #[must_use]
    pub fn key(&self) -> CurveKey {
        CurveKey::of(
            self.model.digest(),
            self.fixture,
            self.biases.as_ref(),
            self.datasheet.as_ref(),
        )
    }
}

/// What identifies an answer: the digest of the model's text, the fixture
/// and the biases (none for the fixture's defaults, which datasheet points
/// may have set).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CurveKey {
    model: [u8; 32],
    fixture: Fixture,
    biases: Option<Vec<u64>>,
    datasheet: Option<Vec<u64>>,
}

impl CurveKey {
    /// The key of a request for the model whose [`CurveModel::digest`] is
    /// `model`: for a caller that keeps the digest rather than hash the
    /// model's text again.
    #[must_use]
    pub fn of(
        model: [u8; 32],
        fixture: Fixture,
        biases: Option<&Biases>,
        datasheet: Option<&DatasheetBiases>,
    ) -> Self {
        Self {
            model,
            fixture,
            biases: biases.map(Biases::identity),
            datasheet: datasheet
                .filter(|_| biases.is_none())
                .map(DatasheetBiases::identity),
        }
    }
}

/// One axis of a pane: the quantity it measures, its unit, and whether it is
/// drawn on decades.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurveAxis {
    pub quantity: String,
    pub unit: String,
    pub log: bool,
}

/// What a curve is, among the curves of its pane: the quantity it plots
/// where a pane plots several, the family value it was drawn at, and its
/// temperature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveLabel {
    /// The quantity, where a pane holds several: `IC`, `Ciss`.
    pub series: Option<String>,
    /// The value of the pane's stepped quantity this curve was drawn at.
    pub step: Option<f64>,
    /// The temperature, in °C, where the curve is one of a family drawn at
    /// several; none where the fixture sweeps temperature itself.
    pub temperature: Option<f64>,
}

/// The values one curve passes through.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveData {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}

/// One curve: its values, or the engine's message saying why there are none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Curve {
    pub label: CurveLabel,
    pub outcome: Result<CurveData, String>,
}

/// One plot of a fixture's answer: its axes, the quantity its family steps,
/// the analysis that drew it and its curves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurvePane {
    pub x: CurveAxis,
    pub y: CurveAxis,
    /// The analysis its curves were solved by, as Results names a run's:
    /// a DC sweep, a small-signal sweep or a transient.
    pub analysis: rspice_results::analysis_type::AnalysisType,
    /// The quantity and unit a family's curves step through: `VGS`, `V`.
    pub step: Option<(String, String)>,
    pub curves: Vec<Curve>,
}

impl CurvePane {
    /// The tag Results names the pane's analysis by: `DCS`, `AC`, `TR`.
    #[must_use]
    pub fn analysis_tag(&self) -> &'static str {
        self.analysis.short_label()
    }
}

/// A fixture's answer: the biases it ran at and the panes it drew. Panes
/// beyond the first share the first one's X axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveSet {
    pub fixture: Fixture,
    pub biases: Biases,
    pub panes: Vec<CurvePane>,
}

/// Why a request produced no answer at all. A curve the engine could not
/// solve is not one of these: it is answered, with the engine's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum CurveRunError {
    #[error("The curves were cancelled.")]
    Cancelled,
    #[error("{0}")]
    Request(String),
}

/// Measure `request`'s model on its fixture. A raised `abort` stops the
/// solves under way and answers [`CurveRunError::Cancelled`].
pub fn run(
    request: &CurveRequest,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<CurveSet, CurveRunError> {
    solve::run(request, abort)
}

/// The model's text as every bench reads it: each library the deck reads
/// under its sections, with one definition of each name kept as a run keeps
/// it, the model's own library first. Reading a kit's files is long work,
/// so this is no call for a frame.
pub fn model_text(
    model: &CurveModel,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<String, CurveRunError> {
    deck::model_text(model, abort)
}

/// The biases `fixture` takes for `model` when none are given: the card's
/// own ratings where it states them, else the device type's defaults.
/// Reading the card parses the model's text, so this is no call for a frame.
pub fn default_biases(
    model: &CurveModel,
    fixture: Fixture,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Biases, CurveRunError> {
    let text = deck::model_text(model, abort)?;
    let facts = fixtures::CardFacts::read(model, &text, abort);
    Ok(fixtures::defaults(fixture, model.device, &facts))
}

/// Encode a request for the browser worker.
pub fn encode_request(request: &CurveRequest) -> Result<String, String> {
    serde_json::to_string(request)
        .map_err(|error| format!("Could not encode the curve request: {error}"))
}

/// Decode a request the browser worker was sent.
pub fn decode_request(text: &str) -> Result<CurveRequest, String> {
    serde_json::from_str(text).map_err(|error| format!("The curve request is unreadable: {error}"))
}

/// Encode an answer for the trip back from the browser worker.
pub fn encode_answer(answer: &Result<CurveSet, CurveRunError>) -> Result<Vec<u8>, String> {
    serde_json::to_vec(answer).map_err(|error| format!("Could not encode the curves: {error}"))
}

/// Decode an answer the browser worker sent back.
pub fn decode_answer(bytes: &[u8]) -> Result<Result<CurveSet, CurveRunError>, String> {
    serde_json::from_slice(bytes).map_err(|error| format!("The curves are unreadable: {error}"))
}
