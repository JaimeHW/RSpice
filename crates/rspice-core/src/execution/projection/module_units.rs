//! The unit a Verilog-A module variable's column carries in a result.
//!
//! [`ModuleVariableUnits`] lives with the circuit that records it; turning the
//! text a module states into the vocabulary a result carries is this layer's.

pub use crate::circuit::module_variable_units::ModuleVariableUnits;

use crate::execution::SignalUnit;

impl ModuleVariableUnits {
    /// The unit `units` text names, in the vocabulary a result carries; text
    /// it has no name for is kept as written, and none is a plain number.
    pub fn unit(units: &str) -> SignalUnit {
        match units.trim() {
            "" | "1" => SignalUnit::Dimensionless,
            "V" => SignalUnit::Volt,
            "A" => SignalUnit::Ampere,
            "S" | "A/V" | "mho" => SignalUnit::Siemens,
            "Ohm" | "ohm" | "Ohms" | "ohms" => SignalUnit::Ohm,
            "W" => SignalUnit::Watt,
            "Hz" => SignalUnit::Hertz,
            "s" => SignalUnit::Second,
            units => SignalUnit::Custom(units.to_owned()),
        }
    }
}
