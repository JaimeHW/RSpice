//! The benches: what each fixture drives, what it reads back, the biases it
//! takes and their defaults.
//!
//! A p-type device is measured on the mirror of its n-type bench: every
//! source takes the opposite sign, and every reading is turned back, so its
//! curves read as the magnitudes a datasheet plots against `−VDS`, `−ID`.

use std::collections::HashMap;
use std::f64::consts::PI;

use super::deck::{instance, number};
use super::solve::Solved;
use super::{
    BiasValue, Biases, CurveAxis, CurveDevice, CurveModel, CurveModelForm, CurveRunError, Fixture,
    Polarity, Terminal,
};

/// How a bias is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiasKind {
    /// One value.
    Value,
    /// The span an axis sweeps, on decades where `log`.
    Range { log: bool },
    /// The values a family steps through.
    Steps,
}

/// One bias a fixture takes: its name, its unit and how it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BiasField {
    pub name: &'static str,
    pub unit: &'static str,
    pub kind: BiasKind,
}

/// A fixture's fields, as a list that lives as long as the program.
macro_rules! fields {
    ($($field:expr),* $(,)?) => {{
        const FIELDS: &[BiasField] = &[$($field),*];
        FIELDS
    }};
}

impl BiasField {
    /// The field's name as `device`'s bench names it. A p-type device is
    /// driven on the mirror of its n-type bench, so each voltage and current
    /// it is driven at is named as its axis is: `−VGS`, `−IB`.
    #[must_use]
    pub fn name_for(&self, device: CurveDevice) -> std::borrow::Cow<'static, str> {
        if device.polarity() == Polarity::P && matches!(self.unit, "V" | "A") {
            std::borrow::Cow::Owned(signed(Polarity::P, self.name))
        } else {
            std::borrow::Cow::Borrowed(self.name)
        }
    }
}

const fn value(name: &'static str, unit: &'static str) -> BiasField {
    BiasField {
        name,
        unit,
        kind: BiasKind::Value,
    }
}

const fn range(name: &'static str, unit: &'static str) -> BiasField {
    BiasField {
        name,
        unit,
        kind: BiasKind::Range { log: false },
    }
}

const fn decades(name: &'static str, unit: &'static str) -> BiasField {
    BiasField {
        name,
        unit,
        kind: BiasKind::Range { log: true },
    }
}

const fn steps(name: &'static str, unit: &'static str) -> BiasField {
    BiasField {
        name,
        unit,
        kind: BiasKind::Steps,
    }
}

/// Points a decade of a swept axis takes. Enough that a knee reads as a
/// curve at any width the view gives it, few enough that a family of them
/// solves at once.
const POINTS_PER_DECADE: usize = 20;
/// Bias points a capacitance is read at, each its own small-signal solve.
const CAPACITANCE_POINTS: usize = 41;
/// The frequency capacitances are read at, as datasheets state them.
const CAPACITANCE_FREQUENCY: f64 = 1.0e6;
/// Steps a transient takes across its window, at most.
/// The diode a gate-charge bench's drive holds the gate at its compliance
/// with: a name no vendor's card takes.
const GATE_CLAMP: &str = "RSPICE_GATE_COMPLIANCE";

/// Why a gate-charge curve is not drawn when the gate reaches its drive at
/// once.
pub(super) const NO_GATE_CHARGE: &str = "The gate reaches its drive before any charge is put on it: the card gives the gate no capacitance.";

const TRANSIENT_STEPS: f64 = 2000.0;

impl Fixture {
    /// The fixture's name, as the view titles it.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::DiodeForward => "Forward I-V",
            Self::DiodeReverse => "Reverse I-V",
            Self::DiodeCapacitance => "Capacitance",
            Self::DiodeRecovery => "Reverse recovery",
            Self::BipolarOutput | Self::MosOutput | Self::FetOutput => "Output",
            Self::BipolarGummel => "Gummel",
            Self::BipolarGain => "Current gain",
            Self::MosTransfer | Self::FetTransfer => "Transfer",
            Self::MosOnResistance => "On-resistance",
            Self::MosOnResistanceTemperature => "On-resistance and temperature",
            Self::MosCapacitance => "Capacitances",
            Self::MosGateCharge => "Gate charge",
            Self::OpAmpOpenLoop => "Gain and phase",
            Self::OpAmpStep => "Step response",
            Self::OpAmpSwing => "Output swing",
        }
    }

    /// The biases the fixture takes besides its temperatures, in the order
    /// [`Biases::values`] holds them.
    #[must_use]
    pub const fn fields(self) -> &'static [BiasField] {
        match self {
            Self::DiodeForward => fields![decades("IF", "A")],
            Self::DiodeReverse | Self::DiodeCapacitance => fields![range("VR", "V")],
            Self::DiodeRecovery => {
                fields![value("IF", "A"), value("VR", "V"), value("Window", "s")]
            }
            Self::BipolarOutput => fields![range("VCE", "V"), steps("IB", "A")],
            Self::BipolarGummel => fields![range("VBE", "V"), value("VCB", "V")],
            Self::BipolarGain => fields![decades("IB", "A"), value("VCE", "V")],
            Self::MosTransfer | Self::FetTransfer => fields![range("VGS", "V"), value("VDS", "V")],
            Self::MosOutput | Self::FetOutput => fields![range("VDS", "V"), steps("VGS", "V")],
            Self::MosOnResistance => fields![range("VGS", "V"), value("VDS", "V")],
            Self::MosOnResistanceTemperature => {
                fields![range("T", "°C"), value("VGS", "V"), value("VDS", "V")]
            }
            Self::MosCapacitance => fields![range("VDS", "V"), value("VGS", "V")],
            Self::MosGateCharge => fields![
                value("QG", "C"),
                value("VGS", "V"),
                value("VDD", "V"),
                value("ID", "A"),
                value("IG", "A"),
            ],
            Self::OpAmpOpenLoop => fields![decades("f", "Hz"), value("VS", "V"), value("RL", "Ω")],
            Self::OpAmpStep => fields![
                value("Step", "V"),
                value("Window", "s"),
                value("VS", "V"),
                value("RL", "Ω"),
            ],
            Self::OpAmpSwing => fields![range("IOUT", "A"), value("VS", "V")],
        }
    }

    /// Whether the fixture draws a family at the request's temperatures. The
    /// one that does not sweeps temperature along its own axis.
    #[must_use]
    pub const fn temperature_family(self) -> bool {
        !matches!(self, Self::MosOnResistanceTemperature)
    }
}

/// What a card states that a bias default reads: its type and its numeric
/// parameters, by upper-case name. A subcircuit states none, and its
/// defaults are its type's.
#[derive(Debug, Default)]
pub(super) struct CardFacts {
    model_type: String,
    parameters: HashMap<String, f64>,
}

impl CardFacts {
    /// Read the card `model` names out of its text. A text the parser
    /// refuses states nothing; the run that follows reports the refusal.
    pub(super) fn read(
        model: &CurveModel,
        text: &str,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Self {
        if model.form != CurveModelForm::Card {
            return Self::default();
        }
        let deck = format!("* card\n{text}\n.end\n");
        let Ok(netlist) = crate::netlist_preparation::parse_analysis_netlist_with_abort(
            &deck,
            None,
            rspice_core::ResourceLimits::default(),
            &Default::default(),
            abort,
        ) else {
            return Self::default();
        };
        let Some(card) = netlist
            .models
            .iter()
            .find(|card| card.name.eq_ignore_ascii_case(&model.name))
        else {
            return Self::default();
        };
        Self {
            model_type: card.model_type.to_ascii_uppercase(),
            parameters: card
                .params
                .iter()
                .filter(|(_, value)| value.is_finite())
                .map(|(name, value)| (name.to_ascii_uppercase(), *value))
                .collect(),
        }
    }

    /// The first of `names` the card states.
    fn get(&self, names: &[&str]) -> Option<f64> {
        names
            .iter()
            .find_map(|name| self.parameters.get(*name).copied())
    }

    /// The first of `names` the card states as a positive number.
    fn positive(&self, names: &[&str]) -> Option<f64> {
        self.get(names).filter(|value| *value > 0.0)
    }

    fn vertical(&self) -> bool {
        self.model_type.contains("VDMOS")
    }
}

/// The biases `fixture` takes on `device` when none are given.
pub(super) fn defaults(fixture: Fixture, device: CurveDevice, facts: &CardFacts) -> Biases {
    use BiasValue::{Range, Steps, Value};
    let values = match fixture {
        Fixture::DiodeForward => {
            let top = facts.positive(&["IAVE", "IFRM"]).unwrap_or(1.0);
            vec![Range {
                from: top * 1.0e-6,
                to: top,
            }]
        }
        Fixture::DiodeReverse => {
            // To just past breakdown where the card has one, so the knee is
            // on the plot.
            let top = facts
                .positive(&["BV"])
                .map(|breakdown| breakdown * 1.05)
                .or_else(|| facts.positive(&["VPK"]))
                .unwrap_or(100.0);
            vec![Range { from: 0.0, to: top }]
        }
        Fixture::DiodeCapacitance => {
            let top = facts
                .positive(&["VPK"])
                .or_else(|| facts.positive(&["BV"]).map(|breakdown| breakdown * 0.9))
                .map_or(20.0, |top| top.min(100.0));
            vec![Range { from: 0.0, to: top }]
        }
        Fixture::DiodeRecovery => {
            let forward = facts
                .positive(&["IAVE"])
                .map_or(10.0e-3, |rating| rating * 0.1);
            let reverse = facts
                .positive(&["BV", "VPK"])
                .map_or(10.0, |rating| (rating * 0.5).min(10.0));
            let window = facts
                .positive(&["TT"])
                .map_or(100.0e-9, |transit| transit * 20.0);
            vec![Value(forward), Value(reverse), Value(window)]
        }
        Fixture::BipolarOutput => {
            let top = facts
                .positive(&["VCEO"])
                .map_or(10.0, |rating| rating.min(10.0));
            let base = bipolar_base_step(facts);
            vec![
                Range { from: 0.0, to: top },
                Steps((1..=5).map(|step| base * f64::from(step)).collect()),
            ]
        }
        Fixture::BipolarGummel => vec![Range { from: 0.2, to: 1.0 }, Value(0.0)],
        Fixture::BipolarGain => {
            let full = bipolar_base_step(facts) * 10.0;
            let collector = facts
                .positive(&["VCEO"])
                .map_or(5.0, |rating| (rating * 0.5).min(5.0));
            vec![
                Range {
                    from: full * 1.0e-5,
                    to: full,
                },
                Value(collector),
            ]
        }
        Fixture::MosTransfer => {
            let mos = MosDefaults::of(device, facts);
            vec![
                Range {
                    from: 0.0,
                    to: mos.gate,
                },
                Value(mos.drain_on),
            ]
        }
        Fixture::MosOutput => {
            let mos = MosDefaults::of(device, facts);
            let span = (mos.gate - mos.threshold).max(1.0);
            vec![
                Range {
                    from: 0.0,
                    to: mos.drain_on,
                },
                Steps(
                    (1..=5)
                        .map(|step| mos.threshold + span * f64::from(step) / 5.0)
                        .collect(),
                ),
            ]
        }
        Fixture::MosOnResistance => {
            let mos = MosDefaults::of(device, facts);
            vec![
                Range {
                    from: 0.0,
                    to: mos.gate,
                },
                Value(0.1),
            ]
        }
        Fixture::MosOnResistanceTemperature => {
            let mos = MosDefaults::of(device, facts);
            vec![
                Range {
                    from: -55.0,
                    to: 150.0,
                },
                Value(mos.gate),
                Value(0.1),
            ]
        }
        Fixture::MosCapacitance => {
            let mos = MosDefaults::of(device, facts);
            vec![
                Range {
                    from: 0.0,
                    to: mos.drain_rating,
                },
                Value(0.0),
            ]
        }
        Fixture::MosGateCharge => {
            let mos = MosDefaults::of(device, facts);
            let vertical = facts.vertical();
            let charge = facts
                .positive(&["QG"])
                .map(|charge| charge * 2.0)
                .unwrap_or(if vertical { 100.0e-9 } else { 1.0e-9 });
            vec![
                Value(charge),
                Value(mos.gate),
                Value(mos.drain_rating * 0.5),
                Value(if vertical { 1.0 } else { 1.0e-3 }),
                Value(if vertical { 1.0e-3 } else { 1.0e-6 }),
            ]
        }
        Fixture::FetTransfer => {
            let pinch = fet_pinch_off(facts);
            vec![
                Range {
                    from: pinch.min(0.0),
                    to: pinch.max(0.0),
                },
                Value(5.0),
            ]
        }
        Fixture::FetOutput => {
            let pinch = fet_pinch_off(facts);
            vec![
                Range {
                    from: 0.0,
                    to: 10.0,
                },
                // From the gate wide open toward pinch-off.
                Steps((0..5).map(|step| pinch * f64::from(step) / 5.0).collect()),
            ]
        }
        Fixture::OpAmpOpenLoop => vec![
            Range {
                from: 1.0,
                to: 100.0e6,
            },
            Value(15.0),
            Value(10.0e3),
        ],
        Fixture::OpAmpStep => vec![Value(1.0), Value(10.0e-6), Value(15.0), Value(10.0e3)],
        Fixture::OpAmpSwing => vec![
            Range {
                from: 0.0,
                to: 20.0e-3,
            },
            Value(15.0),
        ],
    };
    Biases {
        temperatures: vec![25.0],
        values,
    }
}

/// The base current one step of a bipolar output family adds: a fifth of the
/// drive that takes the collector to its rated current, at the card's gain.
fn bipolar_base_step(facts: &CardFacts) -> f64 {
    let collector = facts.positive(&["ICRATING"]).unwrap_or(10.0e-3);
    let gain = facts.positive(&["BF"]).unwrap_or(100.0);
    collector / (5.0 * gain)
}

/// What a MOSFET's defaults are read from.
struct MosDefaults {
    threshold: f64,
    gate: f64,
    drain_on: f64,
    drain_rating: f64,
}

impl MosDefaults {
    fn of(device: CurveDevice, facts: &CardFacts) -> Self {
        let vertical = facts.vertical();
        let soi = matches!(device, CurveDevice::SoiMosfet(_));
        let threshold = facts.get(&["VTO", "VTH0"]).map_or(0.0, f64::abs);
        let typical: f64 = if vertical {
            10.0
        } else if soi {
            1.8
        } else {
            5.0
        };
        let gate = typical.max(threshold + 2.0);
        let drain_rating = facts
            .positive(&["VDS"])
            .unwrap_or(if vertical { 50.0 } else { gate });
        let drain_on = if vertical {
            drain_rating.min(10.0)
        } else {
            gate
        };
        Self {
            threshold,
            gate,
            drain_on,
            drain_rating,
        }
    }
}

/// A FET's pinch-off voltage, as its n-type bench reads it: the card's, or
/// the engine's default for a JFET and a MESFET alike.
fn fet_pinch_off(facts: &CardFacts) -> f64 {
    facts.get(&["VTO"]).unwrap_or(-2.0)
}

/// Check `biases` fit `fixture`: one value of the right kind per field,
/// every number finite, a log range above zero, a family with a member.
pub(super) fn check(fixture: Fixture, biases: &Biases) -> Result<(), CurveRunError> {
    let refuse = |message: String| Err(CurveRunError::Request(message));
    if fixture.temperature_family() {
        if biases.temperatures.is_empty() {
            return refuse("Give at least one temperature.".to_owned());
        }
        if let Some(cold) = biases
            .temperatures
            .iter()
            .find(|value| !value.is_finite() || **value <= -273.15)
        {
            return refuse(format!("{cold} °C is below absolute zero."));
        }
    }
    let fields = fixture.fields();
    if biases.values.len() != fields.len() {
        return refuse(format!(
            "{} takes {} biases; {} were given.",
            fixture.title(),
            fields.len(),
            biases.values.len()
        ));
    }
    for (field, value) in fields.iter().zip(&biases.values) {
        let finite = |values: &[f64]| values.iter().all(|value| value.is_finite());
        match (field.kind, value) {
            (BiasKind::Value, BiasValue::Value(value)) if finite(&[*value]) => {}
            (BiasKind::Range { log }, BiasValue::Range { from, to }) if finite(&[*from, *to]) => {
                if from == to {
                    return refuse(format!(
                        "{} spans nothing: give two different ends.",
                        field.name
                    ));
                }
                if log && (*from <= 0.0 || *to <= 0.0) {
                    return refuse(format!(
                        "{} is drawn on decades, so both its ends must be above zero.",
                        field.name
                    ));
                }
            }
            (BiasKind::Steps, BiasValue::Steps(values)) if !values.is_empty() && finite(values) => {
            }
            _ => {
                return refuse(format!(
                    "{} is not given as this fixture takes it.",
                    field.name
                ));
            }
        }
    }
    Ok(())
}

fn number_at(biases: &Biases, index: usize) -> f64 {
    match &biases.values[index] {
        BiasValue::Value(value) => *value,
        BiasValue::Range { to, .. } => *to,
        BiasValue::Steps(values) => values[0],
    }
}

fn range_at(biases: &Biases, index: usize) -> (f64, f64) {
    match &biases.values[index] {
        BiasValue::Range { from, to } => (*from, *to),
        BiasValue::Value(value) => (*value, *value),
        BiasValue::Steps(values) => (values[0], values[values.len() - 1]),
    }
}

fn steps_at(biases: &Biases, index: usize) -> Vec<f64> {
    match &biases.values[index] {
        BiasValue::Steps(values) => values.clone(),
        BiasValue::Value(value) => vec![*value],
        BiasValue::Range { from, to } => vec![*from, *to],
    }
}

pub(super) fn linspace(from: f64, to: f64, count: usize) -> Vec<f64> {
    let last = (count - 1) as f64;
    (0..count)
        .map(|index| from + (to - from) * index as f64 / last)
        .collect()
}

pub(super) fn log_points(from: f64, to: f64) -> Vec<f64> {
    let decades = (to / from).log10().abs();
    let count = ((decades * POINTS_PER_DECADE as f64).ceil() as usize).max(2) + 1;
    let (low, high) = (from.log10(), to.log10());
    (0..count)
        .map(|index| 10f64.powf(low + (high - low) * index as f64 / (count - 1) as f64))
        .collect()
}

/// What one solve reads off its answer: values for a pane, under a series
/// name where the pane plots several quantities.
pub(super) struct Series {
    pub(super) pane: usize,
    pub(super) series: Option<&'static str>,
    pub(super) x: Vec<f64>,
    pub(super) y: Vec<f64>,
}

type Reader = Box<dyn Fn(&Solved) -> Result<Vec<Series>, String> + Send + Sync>;

/// What a run of the bench solves.
pub(super) enum Analysis {
    /// A linear DC sweep of one source.
    Dc {
        source: &'static str,
        from: f64,
        to: f64,
    },
    /// A DC sweep of one source through listed values.
    DcList {
        source: &'static str,
        values: Vec<f64>,
    },
    /// A DC sweep of the temperature, in °C.
    DcTemperature { from: f64, to: f64 },
    /// One small-signal solve per value of a parameter, at one frequency.
    AcPoints {
        parameter: &'static str,
        values: Vec<f64>,
        frequency: f64,
    },
    /// A small-signal sweep over frequency.
    Ac { frequencies: Vec<f64> },
    /// A transient to `stop`.
    Tran { stop: f64, max_step: f64 },
}

impl Analysis {
    /// The analysis a run of this kind is, as Results names a run's.
    pub(super) fn kind(&self) -> rspice_results::analysis_type::AnalysisType {
        use rspice_results::analysis_type::AnalysisType;
        match self {
            Self::Dc { .. } | Self::DcList { .. } | Self::DcTemperature { .. } => {
                AnalysisType::DcSweep
            }
            Self::AcPoints { .. } | Self::Ac { .. } => AnalysisType::Ac,
            Self::Tran { .. } => AnalysisType::Transient,
        }
    }
}

/// A parameter a family steps through, one solve per value.
pub(super) struct Family {
    pub(super) parameter: &'static str,
    /// The values the deck takes, signed for the device.
    pub(super) values: Vec<f64>,
    /// The same values as the curves are labelled with.
    pub(super) shown: Vec<f64>,
}

/// One deck of the bench and what is read off it.
pub(super) struct Run {
    pub(super) lines: String,
    pub(super) analysis: Analysis,
    pub(super) family: Option<Family>,
    pub(super) read: Reader,
}

/// The shape of one pane of the answer.
pub(super) struct PaneShape {
    pub(super) x: CurveAxis,
    pub(super) y: CurveAxis,
    pub(super) step: Option<(String, String)>,
}

/// The whole bench of a fixture: its decks and the panes they fill.
pub(super) struct Bench {
    pub(super) runs: Vec<Run>,
    pub(super) panes: Vec<PaneShape>,
}

fn axis(quantity: impl Into<String>, unit: &str, log: bool) -> CurveAxis {
    CurveAxis {
        quantity: quantity.into(),
        unit: unit.to_owned(),
        log,
    }
}

/// A voltage or current as a p-type bench names it: its mirror.
fn signed(polarity: Polarity, quantity: &str) -> String {
    match polarity {
        Polarity::N => quantity.to_owned(),
        Polarity::P => format!("\u{2212}{quantity}"),
    }
}

fn pane(x: CurveAxis, y: CurveAxis) -> PaneShape {
    PaneShape { x, y, step: None }
}

fn one(pane: usize, x: Vec<f64>, y: Vec<f64>) -> Vec<Series> {
    vec![Series {
        pane,
        series: None,
        x,
        y,
    }]
}

fn scaled(values: Vec<f64>, by: f64) -> Vec<f64> {
    values.into_iter().map(|value| value * by).collect()
}

/// Build `fixture`'s bench for `model` at `biases`.
#[allow(
    clippy::too_many_lines,
    reason = "one arm per fixture reads as the catalogue it is"
)]
pub(super) fn bench(
    fixture: Fixture,
    model: &CurveModel,
    biases: &Biases,
) -> Result<Bench, CurveRunError> {
    let polarity = model.device.polarity();
    let s = polarity.sign();
    let n = |value: f64| number(value);
    let pol = |quantity: &str| signed(polarity, quantity);
    let mos_nodes = |drain: &'static str, gate: &'static str| {
        [
            (Terminal::Drain, drain),
            (Terminal::Gate, gate),
            (Terminal::Source, "0"),
        ]
    };
    let bench = match fixture {
        Fixture::DiodeForward => {
            let (from, to) = range_at(biases, 0);
            let device = instance(model, &[(Terminal::Anode, "a"), (Terminal::Cathode, "0")])?;
            Bench {
                runs: vec![Run {
                    lines: format!("IF 0 a DC 0\n{device}\n"),
                    analysis: Analysis::DcList {
                        source: "IF",
                        values: log_points(from, to),
                    },
                    family: None,
                    read: Box::new(|solved| Ok(one(0, solved.v("a")?, solved.sweep()))),
                }],
                panes: vec![pane(axis("VF", "V", false), axis("IF", "A", true))],
            }
        }
        Fixture::DiodeReverse => {
            let (from, to) = range_at(biases, 0);
            let device = instance(model, &[(Terminal::Anode, "0"), (Terminal::Cathode, "k")])?;
            Bench {
                runs: vec![Run {
                    lines: format!("VR k 0 DC 0\n{device}\n"),
                    analysis: Analysis::Dc {
                        source: "VR",
                        from,
                        to,
                    },
                    family: None,
                    read: Box::new(|solved| {
                        Ok(one(0, solved.sweep(), scaled(solved.i("VR")?, -1.0)))
                    }),
                }],
                panes: vec![pane(axis("VR", "V", false), axis("IR", "A", true))],
            }
        }
        Fixture::DiodeCapacitance => {
            let (from, to) = range_at(biases, 0);
            let device = instance(model, &[(Terminal::Anode, "0"), (Terminal::Cathode, "k")])?;
            Bench {
                runs: vec![Run {
                    lines: format!(".param vr=0\nVR k 0 DC {{vr}} AC 1\n{device}\n"),
                    analysis: Analysis::AcPoints {
                        parameter: "vr",
                        values: linspace(from, to, CAPACITANCE_POINTS),
                        frequency: CAPACITANCE_FREQUENCY,
                    },
                    family: None,
                    read: Box::new(|solved| {
                        Ok(one(
                            0,
                            solved.sweep(),
                            solved.capacitance("VR", CAPACITANCE_FREQUENCY)?,
                        ))
                    }),
                }],
                panes: vec![pane(axis("VR", "V", false), axis("CJ", "F", false))],
            }
        }
        Fixture::DiodeRecovery => {
            let forward = number_at(biases, 0);
            let reverse = number_at(biases, 1);
            let window = number_at(biases, 2);
            if forward <= 0.0 || reverse <= 0.0 || window <= 0.0 {
                return Err(CurveRunError::Request(
                    "Reverse recovery takes a forward current, a reverse voltage and a window above zero."
                        .to_owned(),
                ));
            }
            // The source swings from the forward drive to the reverse voltage
            // through the resistor that sets the forward current.
            let resistance = reverse / forward;
            let high = reverse + 0.7;
            let switch = window * 0.25;
            let edge = window * 1.0e-3;
            let stop = switch + window;
            let device = instance(model, &[(Terminal::Anode, "a"), (Terminal::Cathode, "0")])?;
            Bench {
                runs: vec![Run {
                    lines: format!(
                        "VS in 0 PULSE({} {} {} {} {} {} {})\nRS in a {}\n{device}\n",
                        n(high),
                        n(-reverse),
                        n(switch),
                        n(edge),
                        n(edge),
                        n(stop * 10.0),
                        n(stop * 20.0),
                        n(resistance)
                    ),
                    analysis: Analysis::Tran {
                        stop,
                        max_step: stop / TRANSIENT_STEPS,
                    },
                    family: None,
                    read: Box::new(|solved| {
                        Ok(one(0, solved.sweep(), scaled(solved.i("VS")?, -1.0)))
                    }),
                }],
                panes: vec![pane(axis("t", "s", false), axis("ID", "A", false))],
            }
        }
        Fixture::BipolarOutput => {
            let (from, to) = range_at(biases, 0);
            let base = steps_at(biases, 1);
            let device = instance(
                model,
                &[
                    (Terminal::Collector, "c"),
                    (Terminal::Base, "b"),
                    (Terminal::Emitter, "0"),
                ],
            )?;
            Bench {
                runs: vec![Run {
                    lines: format!(".param ib=0\nIB 0 b DC {{ib}}\nVC c 0 DC 0\n{device}\n"),
                    analysis: Analysis::Dc {
                        source: "VC",
                        from: from * s,
                        to: to * s,
                    },
                    family: Some(Family {
                        parameter: "ib",
                        values: scaled(base.clone(), s),
                        shown: base,
                    }),
                    read: Box::new(move |solved| {
                        Ok(one(
                            0,
                            scaled(solved.sweep(), s),
                            scaled(solved.i("VC")?, -s),
                        ))
                    }),
                }],
                panes: vec![PaneShape {
                    x: axis(pol("VCE"), "V", false),
                    y: axis(pol("IC"), "A", false),
                    step: Some((pol("IB"), "A".to_owned())),
                }],
            }
        }
        Fixture::BipolarGummel => {
            let (from, to) = range_at(biases, 0);
            let collector_base = number_at(biases, 1);
            let device = instance(
                model,
                &[
                    (Terminal::Collector, "c"),
                    (Terminal::Base, "b"),
                    (Terminal::Emitter, "0"),
                ],
            )?;
            Bench {
                runs: vec![Run {
                    lines: format!(
                        "VB b 0 DC 0\nVC c b DC {}\n{device}\n",
                        n(collector_base * s)
                    ),
                    analysis: Analysis::Dc {
                        source: "VB",
                        from: from * s,
                        to: to * s,
                    },
                    family: None,
                    read: Box::new(move |solved| {
                        let x = scaled(solved.sweep(), s);
                        let collector = solved.i("VC")?;
                        let supply = solved.i("VB")?;
                        // The base supply feeds the collector through VC too.
                        let base = supply
                            .iter()
                            .zip(&collector)
                            .map(|(supply, collector)| (collector - supply) * s)
                            .collect();
                        Ok(vec![
                            Series {
                                pane: 0,
                                series: Some("IC"),
                                x: x.clone(),
                                y: scaled(collector, -s),
                            },
                            Series {
                                pane: 0,
                                series: Some("IB"),
                                x,
                                y: base,
                            },
                        ])
                    }),
                }],
                panes: vec![pane(
                    axis(pol("VBE"), "V", false),
                    axis(pol("I"), "A", true),
                )],
            }
        }
        Fixture::BipolarGain => {
            let (from, to) = range_at(biases, 0);
            let collector = number_at(biases, 1);
            let device = instance(
                model,
                &[
                    (Terminal::Collector, "c"),
                    (Terminal::Base, "b"),
                    (Terminal::Emitter, "0"),
                ],
            )?;
            Bench {
                runs: vec![Run {
                    lines: format!("IB 0 b DC 0\nVC c 0 DC {}\n{device}\n", n(collector * s)),
                    analysis: Analysis::DcList {
                        source: "IB",
                        values: scaled(log_points(from, to), s),
                    },
                    family: None,
                    read: Box::new(move |solved| {
                        let base = scaled(solved.sweep(), s);
                        let collector = scaled(solved.i("VC")?, -s);
                        let gain = collector
                            .iter()
                            .zip(&base)
                            .map(|(collector, base)| collector / base)
                            .collect();
                        Ok(one(0, collector, gain))
                    }),
                }],
                panes: vec![pane(axis(pol("IC"), "A", true), axis("hFE", "", false))],
            }
        }
        Fixture::MosTransfer | Fixture::FetTransfer => {
            let (from, to) = range_at(biases, 0);
            let drain = number_at(biases, 1);
            let device = instance(model, &mos_nodes("d", "g"))?;
            Bench {
                runs: vec![Run {
                    lines: format!("VG g 0 DC 0\nVD d 0 DC {}\n{device}\n", n(drain * s)),
                    analysis: Analysis::Dc {
                        source: "VG",
                        from: from * s,
                        to: to * s,
                    },
                    family: None,
                    read: Box::new(move |solved| {
                        Ok(one(
                            0,
                            scaled(solved.sweep(), s),
                            scaled(solved.i("VD")?, -s),
                        ))
                    }),
                }],
                panes: vec![pane(
                    axis(pol("VGS"), "V", false),
                    axis(pol("ID"), "A", false),
                )],
            }
        }
        Fixture::MosOutput | Fixture::FetOutput => {
            let (from, to) = range_at(biases, 0);
            let gate = steps_at(biases, 1);
            let device = instance(model, &mos_nodes("d", "g"))?;
            Bench {
                runs: vec![Run {
                    lines: format!(".param vgs=0\nVG g 0 DC {{vgs}}\nVD d 0 DC 0\n{device}\n"),
                    analysis: Analysis::Dc {
                        source: "VD",
                        from: from * s,
                        to: to * s,
                    },
                    family: Some(Family {
                        parameter: "vgs",
                        values: scaled(gate.clone(), s),
                        shown: gate,
                    }),
                    read: Box::new(move |solved| {
                        Ok(one(
                            0,
                            scaled(solved.sweep(), s),
                            scaled(solved.i("VD")?, -s),
                        ))
                    }),
                }],
                panes: vec![PaneShape {
                    x: axis(pol("VDS"), "V", false),
                    y: axis(pol("ID"), "A", false),
                    step: Some((pol("VGS"), "V".to_owned())),
                }],
            }
        }
        Fixture::MosOnResistance => {
            let (from, to) = range_at(biases, 0);
            let drain = number_at(biases, 1);
            let device = instance(model, &mos_nodes("d", "g"))?;
            Bench {
                runs: vec![Run {
                    lines: format!("VG g 0 DC 0\nVD d 0 DC {}\n{device}\n", n(drain * s)),
                    analysis: Analysis::Dc {
                        source: "VG",
                        from: from * s,
                        to: to * s,
                    },
                    family: None,
                    read: Box::new(move |solved| {
                        let current = scaled(solved.i("VD")?, -s);
                        Ok(one(
                            0,
                            scaled(solved.sweep(), s),
                            resistance(drain, &current),
                        ))
                    }),
                }],
                panes: vec![pane(
                    axis(pol("VGS"), "V", false),
                    axis("RDS(on)", "Ω", true),
                )],
            }
        }
        Fixture::MosOnResistanceTemperature => {
            let (from, to) = range_at(biases, 0);
            let gate = number_at(biases, 1);
            let drain = number_at(biases, 2);
            let device = instance(model, &mos_nodes("d", "g"))?;
            Bench {
                runs: vec![Run {
                    lines: format!(
                        "VG g 0 DC {}\nVD d 0 DC {}\n{device}\n",
                        n(gate * s),
                        n(drain * s)
                    ),
                    analysis: Analysis::DcTemperature { from, to },
                    family: None,
                    read: Box::new(move |solved| {
                        let current = scaled(solved.i("VD")?, -s);
                        Ok(one(0, solved.sweep(), resistance(drain, &current)))
                    }),
                }],
                panes: vec![pane(axis("T", "°C", false), axis("RDS(on)", "Ω", false))],
            }
        }
        Fixture::MosCapacitance => {
            let (from, to) = range_at(biases, 0);
            let gate = number_at(biases, 1);
            let device = instance(model, &mos_nodes("d", "g"))?;
            let points = scaled(linspace(from, to, CAPACITANCE_POINTS), s);
            let point_analysis = |values: Vec<f64>| Analysis::AcPoints {
                parameter: "vds",
                values,
                frequency: CAPACITANCE_FREQUENCY,
            };
            Bench {
                runs: vec![
                    // The gate driven, the drain held: what the gate sees.
                    Run {
                        lines: format!(
                            ".param vds=0\nVG g 0 DC {} AC 1\nVD d 0 DC {{vds}}\n{device}\n",
                            n(gate * s)
                        ),
                        analysis: point_analysis(points.clone()),
                        family: None,
                        read: Box::new(move |solved| {
                            Ok(vec![Series {
                                pane: 0,
                                series: Some("Ciss"),
                                x: scaled(solved.sweep(), s),
                                y: solved.capacitance("VG", CAPACITANCE_FREQUENCY)?,
                            }])
                        }),
                    },
                    // The drain driven, the gate held: what the drain sees,
                    // and what crosses to the gate.
                    Run {
                        lines: format!(
                            ".param vds=0\nVG g 0 DC {}\nVD d 0 DC {{vds}} AC 1\n{device}\n",
                            n(gate * s)
                        ),
                        analysis: point_analysis(points),
                        family: None,
                        read: Box::new(move |solved| {
                            let x = scaled(solved.sweep(), s);
                            Ok(vec![
                                Series {
                                    pane: 0,
                                    series: Some("Coss"),
                                    x: x.clone(),
                                    y: solved.capacitance("VD", CAPACITANCE_FREQUENCY)?,
                                },
                                Series {
                                    pane: 0,
                                    series: Some("Crss"),
                                    x,
                                    y: solved.capacitance("VG", CAPACITANCE_FREQUENCY)?,
                                },
                            ])
                        }),
                    },
                ],
                panes: vec![pane(axis(pol("VDS"), "V", false), axis("C", "F", true))],
            }
        }
        Fixture::MosGateCharge => {
            let charge = number_at(biases, 0);
            let gate = number_at(biases, 1);
            let supply = number_at(biases, 2);
            let drain = number_at(biases, 3);
            let gate_current = number_at(biases, 4);
            if [charge, gate, supply, drain, gate_current]
                .iter()
                .any(|value| *value <= 0.0)
            {
                return Err(CurveRunError::Request(
                    "Gate charge takes a charge, a gate voltage, a supply, a drain current and a gate current above zero."
                        .to_owned(),
                ));
            }
            // The gate charged by a constant current against a resistive
            // drain load; the charge is the current's integral. The drive
            // holds the gate at its compliance once the gate reaches it, as
            // a gate-charge tester does: a gate the card gives no charge
            // would otherwise run away. The compliance comes up with the
            // drive, as a tester's does when it turns on: standing at the
            // drive before then, its clamp's leakage was all that held the
            // undriven gate, and held it near the drive, so the curve began
            // there and spanned a sliver of the charge. At zero bias the
            // clamp holds the undriven gate at 0 V against the device's own
            // leakage, which a clamp as tight as a signal diode's left a
            // tenth of a volt up; reverse biased, its leakage is a ten
            // thousandth of the smallest drive's current.
            let stop = charge / gate_current;
            let edge = stop * 1.0e-3;
            let device = instance(model, &mos_nodes("d", "g"))?;
            let clamp = if s > 0.0 { "g gcl" } else { "gcl g" };
            Bench {
                runs: vec![Run {
                    lines: format!(
                        "IG 0 g PULSE(0 {} 0 {} {} {} {})\nVDD vdd 0 DC {}\nRL vdd d {}\n\
                         DCL {clamp} {GATE_CLAMP}\nVCL gcl 0 PULSE(0 {} 0 {} {} {} {})\n\
                         .model {GATE_CLAMP} D(IS=1e-10)\n{device}\n",
                        n(gate_current * s),
                        n(edge),
                        n(edge),
                        n(stop * 10.0),
                        n(stop * 20.0),
                        n(supply * s),
                        n(supply / drain),
                        n(gate * s),
                        n(edge),
                        n(edge),
                        n(stop * 10.0),
                        n(stop * 20.0),
                    ),
                    analysis: Analysis::Tran {
                        stop,
                        max_step: stop / TRANSIENT_STEPS,
                    },
                    family: None,
                    read: Box::new(move |solved| {
                        let time = solved.sweep();
                        let voltage = scaled(solved.v("g")?, s);
                        let charge = time
                            .iter()
                            .map(|&t| {
                                if t < edge {
                                    gate_current * t * t / (2.0 * edge)
                                } else {
                                    gate_current * (t - edge * 0.5)
                                }
                            })
                            .collect::<Vec<_>>();
                        let (x, y) = until_reached(&charge, &voltage, gate);
                        if x.len() < 2 {
                            return Err(NO_GATE_CHARGE.to_owned());
                        }
                        Ok(one(0, x, y))
                    }),
                }],
                panes: vec![pane(axis("QG", "C", false), axis(pol("VGS"), "V", false))],
            }
        }
        Fixture::OpAmpOpenLoop => {
            let (from, to) = range_at(biases, 0);
            let supply = number_at(biases, 1);
            let load = number_at(biases, 2);
            let device = op_amp(model, "inp", "inm")?;
            Bench {
                runs: vec![Run {
                    // An inductor closes the loop at DC, so the output sits in
                    // its linear range, and opens it at every frequency drawn.
                    lines: format!(
                        "{}VIN inp 0 DC 0 AC 1\nLF out inm 1e9\nCF inm 0 1\nRL out 0 {}\n{device}\n",
                        supplies(supply),
                        n(load)
                    ),
                    analysis: Analysis::Ac {
                        frequencies: log_points(from, to),
                    },
                    family: None,
                    read: Box::new(|solved| {
                        let output = solved.vc("out")?;
                        let plus = solved.vc("inp")?;
                        let minus = solved.vc("inm")?;
                        let gain = output
                            .iter()
                            .zip(plus.iter().zip(&minus))
                            .map(|(output, (plus, minus))| output / (plus - minus))
                            .collect::<Vec<_>>();
                        let x = solved.sweep();
                        Ok(vec![
                            Series {
                                pane: 0,
                                series: None,
                                x: x.clone(),
                                y: gain.iter().map(|gain| 20.0 * gain.norm().log10()).collect(),
                            },
                            Series {
                                pane: 1,
                                series: None,
                                x,
                                y: unwrapped_degrees(&gain),
                            },
                        ])
                    }),
                }],
                panes: vec![
                    pane(axis("f", "Hz", true), axis("Gain", "dB", false)),
                    pane(axis("f", "Hz", true), axis("Phase", "°", false)),
                ],
            }
        }
        Fixture::OpAmpStep => {
            let step = number_at(biases, 0);
            let window = number_at(biases, 1);
            let supply = number_at(biases, 2);
            let load = number_at(biases, 3);
            if window <= 0.0 {
                return Err(CurveRunError::Request(
                    "The step response takes a window above zero.".to_owned(),
                ));
            }
            let start = window * 0.1;
            let edge = window * 1.0e-4;
            // A follower: the output is the inverting input.
            let device = op_amp(model, "inp", "out")?;
            Bench {
                runs: vec![Run {
                    lines: format!(
                        "{}VIN inp 0 PULSE(0 {} {} {} {} {} {})\nRL out 0 {}\n{device}\n",
                        supplies(supply),
                        n(step),
                        n(start),
                        n(edge),
                        n(edge),
                        n(window * 10.0),
                        n(window * 20.0),
                        n(load)
                    ),
                    analysis: Analysis::Tran {
                        stop: window,
                        max_step: window / TRANSIENT_STEPS,
                    },
                    family: None,
                    read: Box::new(|solved| Ok(one(0, solved.sweep(), solved.v("out")?))),
                }],
                panes: vec![pane(axis("t", "s", false), axis("VOUT", "V", false))],
            }
        }
        Fixture::OpAmpSwing => {
            let (from, to) = range_at(biases, 0);
            let supply = number_at(biases, 1);
            let device = op_amp(model, "inp", "inm")?;
            // Driven open loop past either rail, the output loaded by a
            // current it sources, then by one it sinks.
            let run = |overdrive: f64, load: &str, series: &'static str| Run {
                lines: format!(
                    "{}VIP inp 0 DC {}\nVIM inm 0 DC 0\n{load}\n{device}\n",
                    supplies(supply),
                    n(overdrive)
                ),
                analysis: Analysis::Dc {
                    source: "IL",
                    from,
                    to,
                },
                family: None,
                read: Box::new(move |solved| {
                    Ok(vec![Series {
                        pane: 0,
                        series: Some(series),
                        x: solved.sweep(),
                        y: solved.v("out")?,
                    }])
                }),
            };
            Bench {
                runs: vec![
                    run(0.1, "IL out 0 DC 0", "Output high"),
                    run(-0.1, "IL 0 out DC 0", "Output low"),
                ],
                panes: vec![pane(axis("IOUT", "A", false), axis("VOUT", "V", false))],
            }
        }
    };
    Ok(bench)
}

/// The op-amp placed with its inputs on `plus` and `minus`, its output on
/// `out` and its supplies on `vcc` and `vee`.
fn op_amp(model: &CurveModel, plus: &str, minus: &str) -> Result<String, CurveRunError> {
    instance(
        model,
        &[
            (Terminal::NonInverting, plus),
            (Terminal::Inverting, minus),
            (Terminal::PositiveSupply, "vcc"),
            (Terminal::NegativeSupply, "vee"),
            (Terminal::Output, "out"),
        ],
    )
}

/// Split supplies of `supply` either side of ground.
fn supplies(supply: f64) -> String {
    format!(
        "VCC vcc 0 DC {}\nVEE vee 0 DC {}\n",
        number(supply),
        number(-supply)
    )
}

/// The resistance a drain at `voltage` shows for each `current`; none where
/// the device carries no current to divide by.
fn resistance(voltage: f64, current: &[f64]) -> Vec<f64> {
    current
        .iter()
        .map(|current| {
            if *current > 0.0 {
                voltage / current
            } else {
                f64::NAN
            }
        })
        .collect()
}

/// The phase of each value in degrees, continuous across the ±180° seam.
fn unwrapped_degrees(values: &[num_complex::Complex64]) -> Vec<f64> {
    let mut previous: Option<f64> = None;
    let mut turns = 0.0;
    values
        .iter()
        .map(|value| {
            let raw = value.arg().to_degrees();
            if let Some(last) = previous {
                let mut phase = raw + turns;
                while phase - last > 180.0 {
                    turns -= 360.0;
                    phase -= 360.0;
                }
                while last - phase > 180.0 {
                    turns += 360.0;
                    phase += 360.0;
                }
                previous = Some(phase);
                phase
            } else {
                previous = Some(raw);
                raw
            }
        })
        .collect()
}

/// The curve up to where `y` first reaches `limit`, ending on that point:
/// the gate's charge curve stops where the gate reaches its drive.
fn until_reached(x: &[f64], y: &[f64], limit: f64) -> (Vec<f64>, Vec<f64>) {
    let mut kept_x: Vec<f64> = Vec::with_capacity(x.len());
    let mut kept_y: Vec<f64> = Vec::with_capacity(y.len());
    for index in 0..x.len().min(y.len()) {
        if y[index] >= limit {
            if let (Some(&last_x), Some(&last_y)) = (kept_x.last(), kept_y.last()) {
                let fraction = ((limit - last_y) / (y[index] - last_y)).clamp(0.0, 1.0);
                kept_x.push(last_x + (x[index] - last_x) * fraction);
            } else {
                kept_x.push(x[index]);
            }
            kept_y.push(limit);
            break;
        }
        kept_x.push(x[index]);
        kept_y.push(y[index]);
    }
    (kept_x, kept_y)
}

/// The capacitance a branch's current shows at `frequency`: its quadrature
/// part over the angular frequency, under a unit drive.
pub(super) fn capacitance_of(currents: &[num_complex::Complex64], frequency: f64) -> Vec<f64> {
    let omega = 2.0 * PI * frequency;
    currents
        .iter()
        .map(|current| current.im.abs() / omega)
        .collect()
}
