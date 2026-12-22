//! What a run says about the converters on its mixed boundaries: an input the
//! solver cannot tell from a decision threshold.
//!
//! A message names a converter by what its author wrote: the discrete port
//! it serves ([`ConverterInsertion::served_port`]) where the build inserted
//! it, and its instance where the deck places it.

use super::CircuitData;
use super::converter_insertion::{ConverterInsertion, ConverterKind, si};
use crate::Value;
use crate::xspice::DigitalState;

/// A converter as a message names it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConverterLabel {
    /// One the build inserted: what converts, the discrete port it serves,
    /// and the module a connect statement sets its values through.
    Inserted {
        module: String,
        port: String,
        statement: String,
    },
    /// One the deck or an auto-bridge template places, by its instance, and
    /// the HDL port on its digital side.
    Placed { name: String, port: Option<String> },
}

impl std::fmt::Display for ConverterLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inserted { module, port, .. } => {
                write!(f, "the {module} converter at port {port}")
            }
            Self::Placed {
                name,
                port: Some(port),
            } => write!(f, "converter {name} on port {port}"),
            Self::Placed { name, port: None } => write!(f, "converter {name}"),
        }
    }
}

impl ConverterLabel {
    /// How the author gives the converter other values of `parameters`.
    fn setting(&self, what: &str, parameters: &[&str]) -> String {
        match self {
            Self::Inserted { statement, .. } => {
                let values = parameters
                    .iter()
                    .map(|name| format!(".{name}(<volts>)"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("set {what} in a connect rule with `connect {statement} #({values});`")
            }
            Self::Placed { .. } => format!("set {what} on its .model line"),
        }
    }
}

/// A converter input found at a decision boundary of a held equilibrium.
///
/// The held discrete state is frozen for every analysis that linearizes
/// around it, so a decision that a perturbation the size of the solver's own
/// error could have flipped is worth naming: the small-signal answer is the
/// answer for *this* decision, and the other one was equally consistent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThresholdFinding {
    /// The converter whose decision is in question.
    pub(crate) converter: ConverterLabel,
    /// The analog net its input senses, or the two a differential input
    /// senses, joined by a comma.
    pub(crate) net: String,
    pub(crate) kind: ThresholdFindingKind,
    /// The input the converter decided on.
    pub(crate) voltage: Value,
}

/// Which boundary a [`ThresholdFinding`] sits on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ThresholdFindingKind {
    /// Within Newton's own tolerance of a switching threshold, and what the
    /// converter published there.
    OnThreshold {
        threshold: Value,
        read: Option<DigitalState>,
    },
    /// Inside an unknown or hysteresis band with no earlier decision, so the
    /// converter published X.
    UndefinedBand { low: Value, high: Value },
    /// The supply within Newton's own tolerance of the least one the
    /// converter works from.
    OnMinimumSupply { minimum: Value },
}

impl ThresholdFinding {
    /// What makes two findings of one run the same one, whatever the level.
    pub(crate) fn cause(&self) -> String {
        let boundary = match self.kind {
            ThresholdFindingKind::OnThreshold { .. } => "threshold",
            ThresholdFindingKind::UndefinedBand { .. } => "band",
            ThresholdFindingKind::OnMinimumSupply { .. } => "supply",
        };
        format!("{boundary} of {} from {}", self.converter, self.net)
    }
}

impl std::fmt::Display for ThresholdFinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let volts = |value| si(value, "V");
        let converter = &self.converter;
        let thresholds = || converter.setting("other thresholds", &["vtlo", "vthi"]);
        match self.net.split_once(',') {
            Some((positive, negative)) => {
                write!(f, "the voltage from {positive} to {negative} is ")?
            }
            None => write!(f, "net {} is at ", self.net)?,
        }
        write!(f, "{}", volts(self.voltage))?;
        match self.kind {
            ThresholdFindingKind::OnThreshold { threshold, read } => {
                let (read, other) = match read {
                    Some(DigitalState::Zero) => ("0", "the opposite"),
                    Some(DigitalState::One) => ("1", "the opposite"),
                    Some(_) | None => ("x", "another"),
                };
                write!(
                    f,
                    ", too close to the {} threshold of {converter} for the solver to tell them \
                     apart. The run read it as {read}; {other} reading is just as consistent and \
                     can give a different result. Move the net away from the threshold, or {}.",
                    volts(threshold),
                    thresholds(),
                )
            }
            ThresholdFindingKind::UndefinedBand { low, high } => write!(
                f,
                ", between the {} and {} thresholds of {converter}, and nothing before this \
                 point decided its value, so the run read it as x. Drive the net below {} or \
                 above {}, or {}.",
                volts(low),
                volts(high),
                volts(low),
                volts(high),
                thresholds(),
            ),
            ThresholdFindingKind::OnMinimumSupply { minimum } => write!(
                f,
                ", too close to the {} minimum supply of {converter} for the solver to tell them \
                 apart. The run took the converter as {}; the opposite is just as consistent and \
                 can give a different result. Move the supply away from that level, or {}.",
                volts(minimum),
                if self.voltage < minimum {
                    "unpowered"
                } else {
                    "powered"
                },
                converter.setting("another minimum", &["vsupmin"]),
            ),
        }
    }
}

impl CircuitData {
    /// How a message names the converter `instance`, whose digital side is
    /// the event node `digital`.
    pub(crate) fn converter_label_of(
        &self,
        instance: &str,
        digital: Option<usize>,
    ) -> ConverterLabel {
        match self.converter_record(instance) {
            Some(record) if record.kind != ConverterKind::Template => ConverterLabel::Inserted {
                module: record.module.clone(),
                port: record.served_port().to_owned(),
                statement: statement_module(record),
            },
            _ => ConverterLabel::Placed {
                name: instance.to_owned(),
                port: digital.and_then(|node| self.mixed_host_port_on(node)),
            },
        }
    }
}

/// The connect module whose statement sets the values `record` converts
/// with. No statement chose one of ngspice's own bridges; the built-in
/// converter for the same boundary takes its place under a rule.
fn statement_module(record: &ConverterInsertion) -> String {
    match record.kind {
        ConverterKind::AdcBridge => "a2d".to_owned(),
        ConverterKind::DacBridge => "d2a".to_owned(),
        ConverterKind::BidiBridge => "bidir".to_owned(),
        _ => record.module.clone(),
    }
}
