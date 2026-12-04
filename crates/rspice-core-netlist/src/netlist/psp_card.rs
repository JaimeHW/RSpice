//! Authored periodic scattering card: `.PSP` around a shooting steady state,
//! `.HBSP` around a harmonic-balance one.
use super::{FreqVariation, PeriodicSweep};
use crate::Value;

/// The steady state a periodic scattering card linearizes around.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PspCarrier {
    /// `.PSP`: the nearest preceding `.PSS`.
    #[default]
    Shooting,
    /// `.HBSP`: the nearest preceding `.HB`.
    HarmonicBalance,
}

impl PspCarrier {
    /// The card's dot-command spelling.
    pub const fn directive(self) -> &'static str {
        match self {
            Self::Shooting => ".PSP",
            Self::HarmonicBalance => ".HBSP",
        }
    }

    /// The `FROM=` spelling naming the steady state the card reads.
    pub const fn selector(self) -> &'static str {
        match self {
            Self::Shooting => "PSS",
            Self::HarmonicBalance => "HB",
        }
    }
}

/// `.PSP|.HBSP LIN|DEC|OCT np fstart fstop [PORTS=(n,...)] [MAXSIDEBAND=k]
/// [RELTOL=r] [ABSTOL=a] [FROM=PSS|HB]`: the scattering matrix between every
/// sideband of every reported port, each port terminated in its reference
/// impedance at every sideband.
#[derive(Debug, Clone, PartialEq)]
pub struct PspCard {
    pub carrier: PspCarrier,
    /// The swept offset frequencies, sideband zero of each port.
    pub sweep: PeriodicSweep,
    /// `PORTS=(n,...)`: declared port numbers in report order; empty reports
    /// every port the circuit declares, in number order.
    pub ports: Vec<usize>,
    /// `MAXSIDEBAND=k`: each port's sidebands from -k to k are wave channels
    /// of the matrix, and the conversion is solved over that window.
    pub max_sideband: u32,
    pub reltol: Value,
    pub abstol: Value,
}

impl PspCard {
    /// The window a card that gives no `MAXSIDEBAND=` reads, as `.PAC` does.
    pub const DEFAULT_MAX_SIDEBAND: u32 = 5;
    /// The tolerances a card that gives none solves to, as `.PAC` does.
    pub const DEFAULT_RELTOL: Value = 1e-3;
    pub const DEFAULT_ABSTOL: Value = 1e-12;

    /// The card as a deck writes it; reading it back gives this card.
    pub fn to_spice(&self) -> String {
        let mut card = format!(
            "{} {} {} {} {}",
            self.carrier.directive(),
            match self.sweep.variation {
                FreqVariation::Lin => "LIN",
                FreqVariation::Dec => "DEC",
                FreqVariation::Oct => "OCT",
            },
            self.sweep.points,
            self.sweep.start_freq,
            self.sweep.stop_freq
        );
        if !self.ports.is_empty() {
            card.push_str(&format!(
                " PORTS=({})",
                self.ports
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        card.push_str(&format!(
            " MAXSIDEBAND={} RELTOL={} ABSTOL={} FROM={}",
            self.max_sideband,
            self.reltol,
            self.abstol,
            self.carrier.selector()
        ));
        card
    }
}
