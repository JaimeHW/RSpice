//! The every-source form of `.PXF`: the transfer from every independent
//! source, at every input sideband, to one output read at the swept
//! frequency, around a harmonic-balance steady state.
//!
//! `.PXF ... INPUT=` reads one conversion path; `.PXF ... SOURCES=` reads
//! them all from one transposed solve per frequency. The swept value is the
//! output frequency, and input sideband `k` drives at `f_out + k*f0`.
use super::{FreqVariation, PeriodicSourceSelector, PeriodicSweep};
use crate::Value;

/// What an every-source `.PXF` reads its transfers into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HbxfOutput {
    /// `V(node)` or `V(node,reference)`.
    Voltage {
        node: String,
        reference: Option<String>,
    },
    /// `I(Vname)`: the current through a voltage source.
    Current { source: String },
}

/// Which independent sources an every-source `.PXF` reports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HbxfSources {
    /// `SOURCES=ALL`: every independent voltage and current source.
    #[default]
    All,
    /// `SOURCES=(V1,I2,...)`.
    Named(Vec<String>),
}

/// The input sidebands an every-source `.PXF` reports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HbxfSidebands {
    /// Unsaid: `-n..=n` with `n` the most the steady state holds, half its
    /// harmonics rounded down.
    #[default]
    Widest,
    /// `MAXSIDEBAND=n`: `-n..=n`.
    Max(u32),
    /// `SIDEBANDS=(k,...)`: these, ascending and distinct.
    Listed(Vec<i32>),
}

/// The frequency an every-source `.PXF` states its results against. It
/// changes no number: the result keeps every axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HbxfFrequencyAxis {
    /// `FREQAXIS=ABSIN`: the absolute value of each sideband's input frequency.
    #[default]
    AbsoluteInput,
    /// `FREQAXIS=IN`: each sideband's signed input frequency.
    Input,
    /// `FREQAXIS=OUT`: the output frequency.
    Output,
}

/// Authored every-source `.PXF` card.
#[derive(Debug, Clone, PartialEq)]
pub struct HbxfCard {
    /// The swept output frequencies, or for a relative sweep their offsets
    /// from `relative_harmonic` fundamentals.
    pub sweep: PeriodicSweep,
    pub output: HbxfOutput,
    pub sources: HbxfSources,
    pub sidebands: HbxfSidebands,
    /// `SWEEPTYPE=RELATIVE`: the output frequency is each swept value plus
    /// this many fundamentals (`RELHARMNUM=`, 1 when unsaid).
    pub relative_harmonic: Option<u32>,
    pub frequency_axis: HbxfFrequencyAxis,
    /// Relative tolerance; it also decides how far the pump's conversion
    /// reaches, and so how wide a window the solve takes.
    pub reltol: Value,
    pub abstol: Value,
    /// Which upstream periodic analysis this card linearizes around.
    pub source: PeriodicSourceSelector,
}

impl HbxfCard {
    /// The card as a deck writes it; reading it back gives this card.
    pub fn to_spice(&self) -> String {
        let sweep = format!(
            "{} {} {} {}",
            match self.sweep.variation {
                FreqVariation::Lin => "LIN",
                FreqVariation::Dec => "DEC",
                FreqVariation::Oct => "OCT",
            },
            self.sweep.points,
            self.sweep.start_freq,
            self.sweep.stop_freq
        );
        let output = match &self.output {
            HbxfOutput::Voltage {
                node,
                reference: Some(reference),
            } => format!("V({node},{reference})"),
            HbxfOutput::Voltage {
                node,
                reference: None,
            } => format!("V({node})"),
            HbxfOutput::Current { source } => format!("I({source})"),
        };
        let sources = match &self.sources {
            HbxfSources::All => "ALL".to_owned(),
            HbxfSources::Named(names) => format!("({})", names.join(",")),
        };
        let mut fields = vec![format!(".PXF {sweep} OUT={output} SOURCES={sources}")];
        match &self.sidebands {
            HbxfSidebands::Widest => {}
            HbxfSidebands::Max(bound) => fields.push(format!("MAXSIDEBAND={bound}")),
            HbxfSidebands::Listed(sidebands) => fields.push(format!(
                "SIDEBANDS=({})",
                sidebands
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )),
        }
        if let Some(harmonic) = self.relative_harmonic {
            fields.push(format!("SWEEPTYPE=RELATIVE RELHARMNUM={harmonic}"));
        }
        match self.frequency_axis {
            HbxfFrequencyAxis::AbsoluteInput => {}
            HbxfFrequencyAxis::Input => fields.push("FREQAXIS=IN".to_owned()),
            HbxfFrequencyAxis::Output => fields.push("FREQAXIS=OUT".to_owned()),
        }
        fields.push(format!("RELTOL={} ABSTOL={}", self.reltol, self.abstol));
        match self.source {
            PeriodicSourceSelector::Preceding => {}
            PeriodicSourceSelector::Pss => fields.push("FROM=PSS".to_owned()),
            PeriodicSourceSelector::Hb => fields.push("FROM=HB".to_owned()),
        }
        fields.join(" ")
    }
}
