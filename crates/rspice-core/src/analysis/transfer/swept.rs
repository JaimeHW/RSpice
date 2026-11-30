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
