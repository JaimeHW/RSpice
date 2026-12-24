//! Source-level compatibility selections. These are never numerical policies.
use super::{ExpTrainDialect, NetlistSourceLocation, SourceSimulator};
use crate::config::SpiceDialect;

/// Interpretation requested by a caller or a source declaration. LTspice and
/// QSPICE cover a subset of the syntax and use the native circuit evaluators.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SpiceInputProfile {
    #[default]
    Rspice,
    Ngspice,
    Xyce,
    Ltspice,
    Qspice,
}

impl SpiceInputProfile {
    /// Canonical spelling for decks, command lines and receipts.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rspice => "rspice",
            Self::Ngspice => "ngspice",
            Self::Xyce => "xyce",
            Self::Ltspice => "ltspice",
            Self::Qspice => "qspice",
        }
    }

    /// The shared syntax family. LTspice and QSPICE add source readings
    /// without creating new simulation modes.
    pub const fn dialect(self) -> SpiceDialect {
        match self {
            Self::Rspice | Self::Ltspice | Self::Qspice => SpiceDialect::BestAvailable,
            Self::Xyce => SpiceDialect::Xyce,
            Self::Ngspice => SpiceDialect::Ngspice,
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        match name.to_ascii_uppercase().as_str() {
            "RSPICE" | "BEST" | "BEST_AVAILABLE" => Some(Self::Rspice),
            "NGSPICE" => Some(Self::Ngspice),
            "XYCE" => Some(Self::Xyce),
            "LTSPICE" => Some(Self::Ltspice),
            "QSPICE" => Some(Self::Qspice),
            _ => None,
        }
    }

    pub(crate) fn source(self) -> Option<SourceSimulator> {
        match self {
            Self::Ltspice => Some(SourceSimulator::Ltspice),
            Self::Qspice => Some(SourceSimulator::Qspice),
            _ => None,
        }
    }

    pub(crate) fn repeat(self) -> ExpTrainDialect {
        match self {
            Self::Ltspice => ExpTrainDialect::Ltspice,
            _ => ExpTrainDialect::Qspice,
        }
    }
}

impl From<SpiceDialect> for SpiceInputProfile {
    fn from(dialect: SpiceDialect) -> Self {
        match dialect {
            SpiceDialect::BestAvailable => Self::Rspice,
            SpiceDialect::Ngspice => Self::Ngspice,
            SpiceDialect::Xyce => Self::Xyce,
        }
    }
}

/// One declaration encountered in source expansion order, even when the
/// caller explicitly overrode the root. A repeated include has its own entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpiceProfileDeclaration {
    pub profile: SpiceInputProfile,
    pub origin: NetlistSourceLocation,
    pub root: bool,
}
