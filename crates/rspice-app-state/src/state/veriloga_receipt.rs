//! What a Verilog-A compile established about its source: the receipt the
//! source editor keeps for the exact source it compiled, what the compile
//! did to its cell's interface, and the device it made placeable.
//!
//! Runtime state only: none of it is persisted.

use std::sync::Arc;

use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::state::{CellViewRef, PortSpec};

/// Retained metadata from the latest compile of the exact current source.
#[derive(Debug, Clone)]
pub struct VerilogACompileReceipt {
    pub compilation: rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt,
    pub bytecode_available: bool,
    pub diagnostics: Arc<SourceDiagnosticCollection>,
    /// What this compile did to its cell's interface. `None` for a compile
    /// that was not a cell view's published result.
    pub interface: Option<VerilogAInterfaceOutcome>,
    /// The device this compile made placeable, for the editor to offer
    /// "Place in <schematic>": the first clean compile a reader starts of a
    /// device New Verilog-A device… created, once it has a port.
    pub placement: Option<VerilogAPlacementHandoff>,
}

/// A device New Verilog-A device… created, and the schematic the form was
/// opened from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerilogAPlacementHandoff {
    /// The device's Verilog-A cell view.
    pub view: CellViewRef,
    /// The schematic to place it in. `None` when the form was opened from
    /// anything else; the design's top schematic is offered then.
    pub schematic: Option<CellViewRef>,
}

/// What a clean compile did to its cell's interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerilogAInterfaceOutcome {
    /// The module's ports are the cell's interface, changed from what it was
    /// as `change` says.
    Defined(VerilogAInterfaceChange),
    /// The module no longer declares `removed`, pins a wire holds on
    /// `instances` placed instances. The cell kept its ports and its symbol,
    /// and the instances were not touched: only Update symbol and instances
    /// takes the wires off. The parameters were written.
    Held {
        removed: Vec<String>,
        instances: usize,
    },
    /// The cell's schematic defines its ports, and the module agrees.
    MatchesSchematic,
    /// The cell's schematic defines its ports, and the module's differ.
    SchematicMismatch {
        schematic: Vec<PortSpec>,
        module: Vec<PortSpec>,
    },
    /// Nothing was written, for the reason given.
    Refused(String),
}

/// How a compile changed an interface its cell already had, and how many
/// placed instances now draw the change. Empty for a first definition and
/// for a compile that changed nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerilogAInterfaceChange {
    /// Ports the module gained, as it declares them.
    pub added: Vec<String>,
    /// Ports the module no longer declares; no wire held their pins.
    pub removed: Vec<String>,
    /// Whether the parameters an instance takes changed.
    pub parameters: bool,
    /// The placed instances of the cell, in every drawing, that the change
    /// reached.
    pub instances: usize,
}

impl VerilogAInterfaceChange {
    /// Whether anything a placed instance draws or takes changed.
    pub fn reached_instances(&self) -> bool {
        self.instances > 0
            && (!self.added.is_empty() || !self.removed.is_empty() || self.parameters)
    }
}
