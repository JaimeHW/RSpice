//! The tie of each part of the circuit that no element connects to ground.
//!
//! Kirchhoff's laws give such a part, a transformer's isolated secondary for
//! one, every voltage difference inside it and not the voltage of the part as
//! a whole, so the equations are singular by exactly one unknown per part.
//! The build adds the missing equation: one node of the part is held at a
//! stated level, as an ideal source from ground would hold it. No current can
//! flow in that source, because nothing else connects the part to ground, so
//! the part's differences and currents are those of the circuit as written.
//!
//! It is an ideal source and not a conductance because the entries of an
//! ideal source are 1 whatever the circuit's own are. A conductance would have
//! to exceed a capacitor's `C/dt` at the smallest time step, and would then
//! swamp the matrix a pole-zero or periodic solve scales by.
//!
//! The source is stored with the deck's voltage sources, so every assembly
//! and every walk over fixed voltages sees it, but its branch current is a
//! private unknown behind the public ones. No result has a column for it, and
//! whatever lists the deck's sources leaves it out by
//! [`CircuitData::is_part_tie`].

use super::CircuitData;
use crate::{NodeId, Value};

/// One tie: which node the build holds, where, and the source that does it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PartTie {
    pub(crate) node: NodeId,
    pub(crate) level: Value,
    /// The source's index in the circuit's voltage sources.
    pub(crate) source: usize,
}

impl CircuitData {
    /// Hold `node`, the reference of a part no element connects to ground, at
    /// `level` volts.
    pub(crate) fn tie_part(&mut self, node: NodeId, node_name: &str, level: Value) {
        let slot = self.allocate_hidden_state();
        // `num_nodes` plus a source's ordinal is its row, which for this one
        // is the private unknown's.
        let ordinal = self.get_hidden_state_matrix_index(slot) - self.num_nodes();
        let source = self.voltage_sources.len();
        // No card can write a name with spaces in it.
        self.voltage_sources.add(
            format!("the reference of node {node_name}"),
            node,
            0,
            ordinal,
            level,
        );
        self.part_ties.push(PartTie {
            node,
            level,
            source,
        });
    }

    /// The ties the build added, in deck order of their parts.
    pub(crate) fn part_ties(&self) -> &[PartTie] {
        &self.part_ties
    }

    /// The unknown of each tie's current, counted from 0.
    pub(crate) fn part_tie_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.part_ties
            .iter()
            .map(|tie| self.num_nodes() + self.voltage_sources.branch_indices[tie.source] - 1)
    }

    /// Whether voltage source `index` is a tie the build added rather than a
    /// source of the deck.
    pub(crate) fn is_part_tie(&self, index: usize) -> bool {
        // Ties are added one after another, so their sources ascend.
        self.part_ties
            .binary_search_by_key(&index, |tie| tie.source)
            .is_ok()
    }

    /// The private unknowns move when the public block in front of them
    /// grows, and with them the row each tie's source is stored under.
    pub(super) fn move_part_ties_behind_new_branch(&mut self) {
        for tie in &self.part_ties {
            self.voltage_sources.branch_indices[tie.source] += 1;
        }
    }
}
