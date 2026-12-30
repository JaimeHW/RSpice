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
///
/// The port-noise keywords are `.QPSP`'s, with a sideband where `.QPSP`
/// names a sideband vector: `[DONOISE=YES] [NOISEIN=n NOISEOUT=n]
/// [NOISEINSIDEBAND=k] [NOISEOUTSIDEBAND=k] [IMAGESIDEBAND=k] [TREF=K]
/// [TUNUSED=K|PORTS]`.
#[derive(Debug, Clone, PartialEq)]
pub struct PspCard {
    pub carrier: PspCarrier,
    /// The swept offset frequencies, sideband zero of each port.
    pub sweep: PeriodicSweep,
    /// `PORTS=(n,...)`: declared port numbers in report order; empty reports
    /// every port the circuit declares, in number order.
    pub ports: Vec<usize>,
    /// `MAXSIDEBAND=k`: each port's sidebands from -k to k are wave channels
    /// of the matrix. The conversion is solved over as many more as the
    /// matrix and its noise need.
    pub max_sideband: u32,
    pub reltol: Value,
    pub abstol: Value,
    /// `DONOISE=YES`: the intrinsic noise-wave correlations of the reported
    /// channels.
    pub donoise: Option<bool>,
    /// `NOISEIN=n`: the report position the noise parameters' input is at.
    pub noise_input_port: Option<usize>,
    /// `NOISEOUT=n`: the noise parameters' output, counted as `NOISEIN=` is.
    pub noise_output_port: Option<usize>,
    /// `NOISEINSIDEBAND=k`: the input's sideband; absent is sideband zero.
    pub noise_input_sideband: Option<i32>,
    /// `NOISEOUTSIDEBAND=k`: the output's sideband; absent is sideband zero.
    pub noise_output_sideband: Option<i32>,
    /// `IMAGESIDEBAND=k`: a second desired input sideband at the input port,
    /// for the double-sideband noise figure.
    pub image_sideband: Option<i32>,
    /// `TREF=`: the source temperature the noise figure refers to, in kelvin.
    pub reference_temperature: Option<Value>,
    /// `TUNUSED=`: the temperature of every other channel's termination, in
    /// kelvin.
    pub unused_temperature: Option<Value>,
    /// `TUNUSED=PORTS`: every other channel's termination at its own port's
    /// noise temperature, and the output port, the load, silent on every
    /// sideband.
    pub unused_at_ports: Option<bool>,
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
            " MAXSIDEBAND={} RELTOL={} ABSTOL={}",
            self.max_sideband, self.reltol, self.abstol
        ));
        if let Some(donoise) = self.donoise {
            card.push_str(if donoise {
                " DONOISE=YES"
            } else {
                " DONOISE=NO"
            });
        }
        for (key, value) in [
            ("NOISEIN", self.noise_input_port),
            ("NOISEOUT", self.noise_output_port),
        ] {
            if let Some(value) = value {
                card.push_str(&format!(" {key}={value}"));
            }
        }
        for (key, value) in [
            ("NOISEINSIDEBAND", self.noise_input_sideband),
            ("NOISEOUTSIDEBAND", self.noise_output_sideband),
            ("IMAGESIDEBAND", self.image_sideband),
        ] {
            if let Some(value) = value {
                card.push_str(&format!(" {key}={value}"));
            }
        }
        for (key, value) in [
            ("TREF", self.reference_temperature),
            ("TUNUSED", self.unused_temperature),
        ] {
            if let Some(value) = value {
                card.push_str(&format!(" {key}={value}"));
            }
        }
        if self.unused_at_ports == Some(true) {
            card.push_str(" TUNUSED=PORTS");
        }
        card.push_str(&format!(" FROM={}", self.carrier.selector()));
        card
    }
}
