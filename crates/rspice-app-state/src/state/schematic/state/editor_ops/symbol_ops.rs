//! Symbol publication effects on placed instances and their attached conductors.

use crate::state::{CellViewRef, Point, PortSpec, SchematicState, SymbolDocument, Wire};
use rspice_design::symbol::edit::SymbolInstanceWiring;
use std::collections::{BTreeMap, HashMap};

impl SchematicState {
    pub fn apply_symbol_instance_wiring(
        &mut self,
        wiring: &SymbolInstanceWiring,
        pin_remaps: &HashMap<String, (Point, Point)>,
    ) -> bool {
        let changed = self.design.apply_symbol_instance_wiring(wiring, pin_remaps);
        if changed {
            self.session.is_dirty = true;
        }
        changed
    }

    pub fn carry_symbol_instance_wiring(
        &mut self,
        reference: &CellViewRef,
        wiring: &SymbolInstanceWiring,
        pin_remaps: &HashMap<String, (Point, Point)>,
        symbol: &SymbolDocument,
    ) -> bool {
        let changed = self
            .design
            .carry_symbol_instance_wiring(reference, wiring, pin_remaps, symbol);
        if changed {
            self.session.is_dirty = true;
        }
        changed
    }

    pub fn square_carried_wires(
        &mut self,
        reference: &CellViewRef,
        wiring: &SymbolInstanceWiring,
        drawn: &[Wire],
        symbol: &SymbolDocument,
    ) -> bool {
        let squared = self
            .design
            .square_carried_wires(reference, wiring, drawn, symbol);
        if squared {
            self.session.is_dirty = true;
        }
        squared
    }

    pub fn rename_instance_terminals(
        &mut self,
        reference: &CellViewRef,
        renames: &BTreeMap<String, String>,
    ) -> usize {
        let renamed = self.design.rename_instance_terminals(reference, renames);
        if renamed > 0 {
            self.session.is_dirty = true;
        }
        renamed
    }

    pub fn rebind_instance_interfaces(
        &mut self,
        reference: &CellViewRef,
        interfaces: &[(String, Vec<PortSpec>)],
    ) -> bool {
        let rebound = self
            .design
            .rebind_instance_interfaces(reference, interfaces);
        if rebound {
            self.session.is_dirty = true;
        }
        rebound
    }
}
