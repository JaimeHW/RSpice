//! Transfer Function Analysis (.TF)
//!
//! Computes DC small-signal transfer characteristics:
//! - Transfer gain: V(output)/V(input) or I(output)/I(input)
//! - Input impedance: Zin = V(input)/I(input)
//! - Output impedance: Zout (Thevenin equivalent at output)
//!
//! # Algorithm
//!
//! 1. Solve DC operating point to linearize nonlinear devices
//! 2. Build small-signal conductance matrix G
//! 3. **Gain**: Apply unit input, measure output
//! 4. **Zin**: Zin = Vinput / Iinput (from source current)
//! 5. **Zout**: Zero input, apply test current at output
//!
//! # Example
//!
//! ```ignore
//! .TF V(out) Vin
//! ```
//!
//! With a frequency sweep in place of the input source (`.TF V(out) DEC 10
//! 1 1G`) the card is the swept transfer function: at each frequency one
//! transpose solve of the small-signal matrix gives the transfer from every
//! independent source to the output.

use crate::Value;

mod dc;
mod swept;

pub use dc::TransferFunctionResult;
pub use swept::{SourceTransfer, SweptTransferResult, TransferSourceQuantity};
