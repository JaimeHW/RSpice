//! What the design is made of: its devices by kind, flattened through every
//! instance, and how deep and how wide its hierarchy is.
//!
//! Read from the elaborated design the next run netlists — the projection
//! of the plan's configuration over the open drawings — so a count is the
//! one the engine will see, never a guess from the drawing in front. The
//! projection is shared and kept until an input changes, so the census is
//! kept against it and counted again only when the design changes.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Weak};

use rspice_design::hierarchy::HierarchyOccurrences;
use rspice_design::projection::{DesignProjection, ProjectedSchematic};

use crate::state::{CellViewRef, Component, ComponentType};
use crate::workbench::app_state::Model;
use crate::workbench::project::configuration_state::count_scan;

use super::super::derived::derived;

/// What a leaf instance of a cell with no schematic is counted as: a
/// subcircuit the engine reads from its own netlist or model. It is listed
/// after every part.
const SUBCIRCUIT: &str = "Subcircuit";

/// What the design is made of.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesignCensus {
    /// How many levels its deepest instance sits under the top, the top
    /// among them.
    pub levels: usize,
    /// How many distinct cell views it places, the top among them.
    pub cells: usize,
    /// How many devices of each kind it holds, flattened, each kind named
    /// as the palette names it and listed in the palette's order, then the
    /// subcircuits; kinds it holds none of are left out.
    pub devices: Vec<(Cow<'static, str>, usize)>,
}

impl DesignCensus {
    /// "2 levels · 4 cells".
    pub fn hierarchy_text(&self) -> String {
        format!(
            "{} \u{b7} {}",
            counted(self.levels, "level", "levels"),
            counted(self.cells, "cell", "cells")
        )
    }

    /// "12 NMOS · 8 Resistors · 4 Capacitors · 3 Voltage Sources", or
    /// "None" for a design that places nothing that simulates.
    pub fn devices_text(&self) -> String {
        if self.devices.is_empty() {
            return "None".to_owned();
        }
        self.devices
            .iter()
            .map(|(kind, count)| {
                if *count == 1 {
                    format!("1 {kind}")
                } else {
                    format!("{count} {}", plural(kind))
                }
            })
            .collect::<Vec<_>>()
            .join(" \u{b7} ")
    }
}

/// Several of the part a palette name names: its noun made plural, before
/// any qualifier in brackets ("NPN BJTs (substrate)"). An initialism that
/// ends in S stands for several as it is ("NMOS").
fn plural(name: &str) -> String {
    let (noun, qualifier) = name
        .split_once(" (")
        .map_or((name, None), |(noun, qualifier)| (noun, Some(qualifier)));
    let last = noun.rsplit([' ', '-']).next().unwrap_or(noun);
    let initialism = last.chars().all(|c| !c.is_ascii_lowercase());
    let many = if initialism && last.ends_with('S') {
        noun.to_owned()
    } else if initialism {
        format!("{noun}s")
    } else if ["s", "x", "ch", "sh"].iter().any(|end| noun.ends_with(end)) {
        format!("{noun}es")
    } else if let Some(stem) = noun
        .strip_suffix('y')
        .filter(|stem| !stem.ends_with(['a', 'e', 'o', 'u']))
    {
        format!("{stem}ies")
    } else {
        format!("{noun}s")
    };
    match qualifier {
        Some(qualifier) => format!("{many} ({qualifier}"),
        None => many,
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
/// times counts its devices once per placement through its multiplicity.
fn census(projection: &DesignProjection) -> DesignCensus {
    let resolution = projection.hierarchy_resolution();
    let occurrences = &resolution.occurrences;
    let Some(root) = occurrences.root() else {
        return DesignCensus::default();
    };
    let mut counts = BTreeMap::<(usize, Cow<'static, str>), usize>::new();
    let mut subcircuits = 0_usize;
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
                for component in &schematic.document().components {
                    if let Some(kind) = kind_of(component) {
                        let count = counts.entry((palette_rank(&kind), kind)).or_default();
                        *count = count.saturating_add(multiplicity);
                    }
                }
            }
            None if node != root => {
                subcircuits = subcircuits.saturating_add(multiplicity);
            }
            None => {}
        }
        stack.extend(occurrences.placed(node).map(|(_, child)| child));
    }
    let mut depths = HashMap::new();
    DesignCensus {
        levels: depth(occurrences, root, &mut depths),
        cells: cells.len(),
        devices: counts
            .into_iter()
            .map(|((_, kind), count)| (kind, count))
            .chain((subcircuits > 0).then_some((Cow::Borrowed(SUBCIRCUIT), subcircuits)))
            .collect(),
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

/// The kind a placed component is counted under: the name the palette
/// gives it ("Resistor", "Zener Diode"). `None` for what the deck writes no
/// element for, and for a cell instance, whose devices are counted in its
/// own cell.
fn kind_of(component: &Component) -> Option<Cow<'static, str>> {
    match component.kind {
        ComponentType::LoopProbe
        | ComponentType::DiffLoopProbe
        | ComponentType::RfPort
        | ComponentType::Ground
        | ComponentType::Port
        | ComponentType::CellInstance => None,
        kind if kind.spice_prefix().is_empty() => None,
        _ => Some(component.kind_name()),
    }
}

/// Where the palette lists the part `name` names, so the census reads in
/// the shelf's order; a name no row carries follows every row.
fn palette_rank(name: &str) -> usize {
    rspice_schematic_editor::component_palette()
        .iter()
        .flat_map(|section| section.entries)
        .position(|entry| entry.label == name)
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_counted_under_its_palette_name() {
        let named = |kind, skin: Option<&str>| {
            let mut component =
                Component::new(1, kind, crate::state::Point::new(0, 0)).with_name_value("X1", "");
            component.symbol_variant = skin.map(str::to_owned);
            kind_of(&component)
        };
        assert_eq!(named(ComponentType::Nmos, None).as_deref(), Some("NMOS"));
        assert_eq!(
            named(ComponentType::Diode, Some("zener")).as_deref(),
            Some("Zener Diode")
        );
        assert_eq!(
            named(ComponentType::PnpBjt4, None).as_deref(),
            Some("PNP BJT (substrate)")
        );
        assert_eq!(
            named(ComponentType::VoltageSourcePulse, None).as_deref(),
            Some("Pulse Voltage Source")
        );
        assert_eq!(
            named(ComponentType::Transformer, None).as_deref(),
            Some("Transformer")
        );
        // A probe and a port are the circuit's furniture, not its devices;
        // an instance is counted through its cell.
        assert_eq!(named(ComponentType::LoopProbe, None), None);
        assert_eq!(named(ComponentType::Ground, None), None);
        assert_eq!(named(ComponentType::CellInstance, None), None);
    }

    #[test]
    fn the_census_reads_its_counts_in_one_line() {
        let census = DesignCensus {
            levels: 2,
            cells: 1,
            devices: vec![
                (Cow::Borrowed("Resistor"), 4),
                (Cow::Borrowed("Voltage Source"), 1),
                (Cow::Borrowed("NMOS"), 2),
                (Cow::Borrowed("NPN BJT (substrate)"), 3),
                (Cow::Borrowed("Battery"), 2),
                (Cow::Borrowed("V-Switch (S)"), 2),
                (Cow::Borrowed(SUBCIRCUIT), 2),
            ],
        };
        assert_eq!(census.hierarchy_text(), "2 levels \u{b7} 1 cell");
        assert_eq!(
            census.devices_text(),
            "4 Resistors \u{b7} 1 Voltage Source \u{b7} 2 NMOS \u{b7} 3 NPN BJTs (substrate) \
             \u{b7} 2 Batteries \u{b7} 2 V-Switches (S) \u{b7} 2 Subcircuits"
        );
        assert_eq!(DesignCensus::default().devices_text(), "None");
    }

    #[test]
    fn the_census_lists_kinds_in_the_palettes_order() {
        assert!(palette_rank("Resistor") < palette_rank("Voltage Source"));
        assert!(palette_rank("Voltage Source") < palette_rank("Zener Diode"));
        assert_eq!(palette_rank("Subcircuit"), usize::MAX);
    }
}
