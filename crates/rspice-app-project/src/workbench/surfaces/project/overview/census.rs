//! How big the design is: how deep and how wide its hierarchy is, and how
//! many parts it holds, flattened through every instance.
//!
//! Read from the elaborated design the next run netlists — the projection
//! of the plan's configuration over the open drawings — so a count is the
//! one the engine will see, never a guess from the drawing in front. The
//! projection is shared and kept until an input changes, so the census is
//! kept against it and counted again only when the design changes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use rspice_design::hierarchy::HierarchyOccurrences;
use rspice_design::projection::{DesignProjection, ProjectedSchematic};

use crate::state::{CellViewRef, Component, ComponentType};
use crate::workbench::app_state::Model;
use crate::workbench::project::configuration_state::count_scan;

use super::super::derived::derived;

/// How big the design is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesignCensus {
    /// How many levels its deepest instance sits under the top, the top
    /// among them.
    pub levels: usize,
    /// How many distinct cell views it places, the top among them.
    pub cells: usize,
    /// How many parts it holds, flattened: a cell placed twice counts its
    /// parts twice, and a leaf instance of a cell with no schematic counts
    /// as the one subcircuit the engine reads for it.
    pub parts: usize,
}

impl DesignCensus {
    /// "3 levels · 6 cells · 134 parts".
    pub fn hierarchy_text(&self) -> String {
        format!(
            "{} \u{b7} {} \u{b7} {}",
            counted(self.levels, "level", "levels"),
            counted(self.cells, "cell", "cells"),
            counted(self.parts, "part", "parts")
        )
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The census of the design the next run elaborates, kept until the
/// projection it was counted from is replaced; `None` where the plan's
/// configuration cannot be projected, which the Configuration fact says.
pub fn design_census(ctx: &egui::Context, model: &Model) -> Option<DesignCensus> {
    let projection = model.plan_inspect_design_projection().ok()?;
    Some(derived(
        ctx,
        "overview.design census",
        Counted(Arc::downgrade(&projection)),
        || {
            count_scan();
            census(&projection)
        },
    ))
}

/// The projection a census was counted from, by identity: held weakly, so
/// the census keeps nothing alive, and its allocation is not reused while
/// it is held, so a new projection is never taken for the old one.
#[derive(Clone)]
struct Counted(Weak<DesignProjection>);

impl PartialEq for Counted {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}

/// Every context the hierarchy resolved, each once: a cell placed many
/// times counts its parts once per placement through its multiplicity.
fn census(projection: &DesignProjection) -> DesignCensus {
    let resolution = projection.hierarchy_resolution();
    let occurrences = &resolution.occurrences;
    let Some(root) = occurrences.root() else {
        return DesignCensus::default();
    };
    let mut parts = 0_usize;
    let mut cells = HashSet::new();
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if !seen.insert(node) {
            continue;
        }
        let multiplicity = occurrences.occurrences_of(node);
        let reference = occurrences
            .own_row(node)
            .and_then(|row| resolution.bindings.get(row))
            .map(|binding| &binding.reference);
        if let Some(reference) = reference {
            cells.insert(reference.key().to_ascii_lowercase());
        }
        match reference.and_then(|reference| schematic(projection, reference)) {
            Some(schematic) => {
                let own = schematic
                    .document()
                    .components
                    .iter()
                    .filter(|component| is_part(component))
                    .count();
                parts = parts.saturating_add(own.saturating_mul(multiplicity));
            }
            None if node != root => parts = parts.saturating_add(multiplicity),
            None => {}
        }
        stack.extend(occurrences.placed(node).map(|(_, child)| child));
    }
    let mut depths = HashMap::new();
    DesignCensus {
        levels: depth(occurrences, root, &mut depths),
        cells: cells.len(),
        parts,
    }
}

/// How many levels stand under `node`, itself among them. The hierarchy
/// refuses recursion, so the walk ends; each context is measured once.
fn depth(
    occurrences: &HierarchyOccurrences,
    node: usize,
    depths: &mut HashMap<usize, usize>,
) -> usize {
    if let Some(&known) = depths.get(&node) {
        return known;
    }
    // Marked first, so a cycle the resolver let through ends here.
    depths.insert(node, 1);
    let children = occurrences
        .placed(node)
        .map(|(_, child)| child)
        .collect::<Vec<_>>();
    let below = children
        .into_iter()
        .map(|child| depth(occurrences, child, depths))
        .max()
        .unwrap_or(0);
    depths.insert(node, below + 1);
    below + 1
}

/// The drawing `reference` is projected from, when it is a schematic.
fn schematic<'a>(
    projection: &'a DesignProjection,
    reference: &CellViewRef,
) -> Option<&'a ProjectedSchematic> {
    let key = reference.key();
    let buffers = projection.schematic_buffers();
    buffers.get(&key).or_else(|| {
        buffers
            .iter()
            .find(|(buffer, _)| buffer.eq_ignore_ascii_case(&key))
            .map(|(_, schematic)| schematic)
    })
}

/// Whether a placed component is a part the deck writes an element for:
/// not a probe, a port or a ground, which are the circuit's furniture, and
/// not a cell instance, whose parts are counted in its own cell.
fn is_part(component: &Component) -> bool {
    match component.kind {
        ComponentType::LoopProbe
        | ComponentType::DiffLoopProbe
        | ComponentType::RfPort
        | ComponentType::Ground
        | ComponentType::Port
        | ComponentType::CellInstance => false,
        kind => !kind.spice_prefix().is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Hierarchy fact counts the parts after the levels and cells, one
    /// part said as one.
    #[test]
    fn the_hierarchy_fact_counts_its_parts() {
        let census = |levels, cells, parts| DesignCensus {
            levels,
            cells,
            parts,
        };
        assert_eq!(
            census(3, 6, 134).hierarchy_text(),
            "3 levels \u{b7} 6 cells \u{b7} 134 parts"
        );
        assert_eq!(
            census(1, 1, 1).hierarchy_text(),
            "1 level \u{b7} 1 cell \u{b7} 1 part"
        );
    }
}
