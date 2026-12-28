//! Terminal-to-wire connectivity.
//!
//! Rebuilding the connection set after geometry moves. Connectivity is derived, never stored by hand: any
//! operation that changes where a terminal or a wire end sits rebuilds from
//! the terminals rather than patching individual connections.

use super::super::*;
use super::redrawn_parts::SheetMembership;
use std::collections::BTreeMap;

impl SchematicState {
    // =========================================================================
    // Wire Connection Management (for rubber-banding)
    // =========================================================================

    /// Rebuild the rubber-band cache from authoritative resolved terminal
    /// geometry. Authored library symbols must use this path because their pin
    /// positions can differ from intrinsic fallback geometry.
    ///
    /// Each sheet's wires are held against its own pins: a pin another sheet
    /// has at the same place is not on them.
    pub fn rebuild_connections_from_terminals(
        &mut self,
        terminals: &[(u64, String, Point)],
        sheets: &SheetMembership,
    ) {
        let mut on_each = BTreeMap::<_, Vec<_>>::new();
        for terminal in terminals {
            on_each
                .entry(sheets.sheet(terminal.0))
                .or_default()
                .push(terminal.clone());
        }
        self.design.rebuild_connections_from_terminals(&[]);
        for (sheet, terminals) in on_each {
            self.with_active_wire_topology(
                |id| sheets.sheet(id) != sheet,
                |schematic, _| {
                    schematic
                        .design
                        .rebuild_connections_from_terminals(&terminals);
                },
            );
        }
    }
}
