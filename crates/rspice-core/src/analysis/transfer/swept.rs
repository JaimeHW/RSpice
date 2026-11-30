use crate::signal_unit::SignalUnit;
use crate::{Complex64, Value};

/// Whether an independent source drives a voltage or a current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferSourceQuantity {
    Voltage,
    Current,
}

/// The transfer from one independent source to the output, at every swept
/// frequency: the output's small-signal response per unit of that source.
#[derive(Debug, Clone)]
pub struct SourceTransfer {
    /// The source as the elaborated circuit names it (`VIN`, `X1.VAUX`).
    pub source: String,
    pub quantity: TransferSourceQuantity,
    /// One phasor per swept frequency.
    pub transfer: Vec<Complex64>,
}

impl SourceTransfer {
    /// The unit of this transfer to an output that is a current when
    /// `output_is_current`: a pure ratio between like quantities, ohms from a
    /// current to a voltage and siemens from a voltage to a current, as the
    /// DC card's gain is.
    #[must_use]
    pub fn unit(&self, output_is_current: bool) -> SignalUnit {
        match (self.quantity, output_is_current) {
            (TransferSourceQuantity::Voltage, true) => SignalUnit::Siemens,
            (TransferSourceQuantity::Current, false) => SignalUnit::Ohm,
            _ => SignalUnit::Dimensionless,
        }
    }
}

/// A swept transfer function (Spectre `xf`): the transfer from every
/// independent source to one output, over a frequency sweep.
#[derive(Debug, Clone)]
pub struct SweptTransferResult {
    /// The output as written: `V(out)`, `V(out,ref)` or `I(element)`.
    pub output: String,
    /// Whether the output is a branch current rather than a voltage.
    pub output_is_current: bool,
    pub frequencies: Vec<Value>,
    /// Every independent source of the circuit, in the circuit's order:
    /// voltage sources first, then current sources.
    pub sources: Vec<SourceTransfer>,
}

impl SweptTransferResult {
    /// The curve of `source` named as the ratio it is, the output over the
    /// source: `V(out)/VIN`. A source named alone would read as a signal of
    /// its own.
    #[must_use]
    pub fn curve_name(&self, source: &SourceTransfer) -> String {
        format!("{}/{}", self.output, source.source)
    }
}
