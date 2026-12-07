//! Symbol publication effects on placed instances and their attached conductors.

use super::Schematic;
use crate::schematic::wire::Wire;
use crate::symbol::SymbolDocument;
use crate::symbol::edit::SymbolInstanceWiring;
use rspice_design_model::{Point, cell_view::CellViewRef, port::PortSpec};
use std::collections::{BTreeMap, HashMap};

impl Schematic {
    /// Move the wire vertices the wiring holds to where their terminals now
    /// stand. History is the caller's: a symbol edit reaches each parent as
    /// one undo record spanning the whole edit, which no single frame of it
    /// can take on its own.
    pub fn apply_symbol_instance_wiring(
        &mut self,
        wiring: &SymbolInstanceWiring,
        pin_remaps: &HashMap<String, (Point, Point)>,
    ) -> bool {
        if !crate::symbol::edit::apply_symbol_instance_wiring(
            &mut self.document,
            wiring,
            pin_remaps,
        ) {
            return false;
        }
        self.invalidate_topology();
        true
    }

    /// [`Self::apply_symbol_instance_wiring`] for a change made at once:
    /// each wire a held end moved on is laid square again.
    pub fn carry_symbol_instance_wiring(
        &mut self,
        reference: &CellViewRef,
        wiring: &SymbolInstanceWiring,
        pin_remaps: &HashMap<String, (Point, Point)>,
        symbol: &SymbolDocument,
    ) -> bool {
        if !crate::symbol::edit::carry_symbol_instance_wiring(
            &mut self.document,
            reference,
            wiring,
            pin_remaps,
            symbol,
        ) {
            return false;
        }
        self.invalidate_topology();
        true
    }

    /// Lay square again each wire a finished symbol edit carried a held end
    /// of, from `drawn`, the wires before the edit.
    pub fn square_carried_wires(
        &mut self,
        reference: &CellViewRef,
        wiring: &SymbolInstanceWiring,
        drawn: &[Wire],
        symbol: &SymbolDocument,
    ) -> bool {
        let squared = crate::symbol::edit::square_carried_wires(
            &mut self.document,
            reference,
            wiring,
            drawn,
            symbol,
        );
        if squared {
            self.invalidate_topology();
        }
        squared
    }

    pub fn rename_instance_terminals(
        &mut self,
        reference: &CellViewRef,
        renames: &BTreeMap<String, String>,
    ) -> usize {
        let renamed =
            crate::symbol::edit::rename_instance_terminals(&mut self.document, reference, renames);
        if renamed > 0 {
            self.invalidate_topology();
        }
        renamed
    }

    pub fn rebind_instance_interfaces(
        &mut self,
        reference: &CellViewRef,
        interfaces: &[(String, Vec<PortSpec>)],
    ) -> bool {
        let rebound = crate::symbol::edit::rebind_instance_interfaces(
            &mut self.document,
            reference,
            interfaces,
        );
        if rebound {
            self.invalidate_topology();
        }
        rebound
    }
}
