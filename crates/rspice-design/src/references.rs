//! Hierarchy reference renames and lossless probe-expression updates.

use crate::hierarchy::HierarchyResolution;
use crate::schematic::probe::SchematicProbe;
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};
use std::collections::BTreeMap;

mod changes;
pub use changes::{CheckedConfigurationReferences, DesignReferenceChanges};

mod directives;
pub use directives::{
    directives_read_inside_a_cell, directives_reading, follow_nets_in_directives,
};
mod drawing_renames;
pub use drawing_renames::{DrawingRenames, written_globals};
mod parts_read;
pub use parts_read::{PartRead, renamed_parts_read};
mod probe_rewrite;
pub use probe_rewrite::remap_instance_probes_many;
mod written_names;
use written_names::element_of;
pub use written_names::{WrittenNames, reads_inside_a_cell, remap_written_paths};

/// What an edit renames below one root, each as it was and as it becomes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathMappings {
    /// The instances, and the elements the deck writes for parts.
    pub instances: Vec<(InstancePath, InstancePath)>,
    /// The nets, each in the scope of the cell view that draws it. A global
    /// belongs to the root.
    pub nets: Vec<(ProbeTarget, ProbeTarget)>,
}

impl From<Vec<(InstancePath, InstancePath)>> for PathMappings {
    fn from(instances: Vec<(InstancePath, InstancePath)>) -> Self {
        Self {
            instances,
            nets: Vec::new(),
        }
    }
}

impl PathMappings {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty() && self.nets.is_empty()
    }

    /// The names taken back, as Undo takes them.
    #[must_use]
    pub fn reversed(&self) -> Self {
        fn swapped<T: Clone>(pairs: &[(T, T)]) -> Vec<(T, T)> {
            let pairs = pairs.iter();
            pairs.map(|(from, to)| (to.clone(), from.clone())).collect()
        }
        Self {
            instances: swapped(&self.instances),
            nets: swapped(&self.nets),
        }
    }

    /// What the net written `name` becomes, by the design's address or in the
    /// deck's spelling; `None` when it keeps its name.
    #[must_use]
    pub fn renamed_net(&self, name: &str) -> Option<&ProbeTarget> {
        let target = ProbeTarget::parse(name).ok();
        let named = |from: &ProbeTarget| {
            let leaf = |leaf: &str| leaf.eq_ignore_ascii_case(&from.leaf);
            // A name may hold what separates a scope from a net: `3.3V`.
            from.scope.is_root() && leaf(name)
                || target.as_ref().is_some_and(|target| {
                    leaf(&target.leaf) && target.scope.same_engine_scope(&from.scope)
                })
        };
        (self.nets.iter())
            .find(|(from, _)| named(from))
            .map(|(_, to)| to)
    }

    /// The renamed part that `name` names, or names something inside: its new
    /// path, and whether it is something inside.
    #[must_use]
    pub fn renamed_part(&self, name: &str) -> Option<(&InstancePath, bool)> {
        let target = ProbeTarget::parse(name).ok()?;
        let element = target
            .scope
            .child(&target.leaf[element_of(&target.leaf)])
            .ok();
        let ((from, to), inside) = self.renamed_instance(&target.scope, element.as_ref())?;
        debug_assert!(!from.is_root());
        Some((to, inside))
    }

    /// The renamed instance nearest to what `scope` holds, `element` itself
    /// or one it is inside of, and whether it is inside.
    fn renamed_instance(
        &self,
        scope: &InstancePath,
        element: Option<&InstancePath>,
    ) -> Option<(&(InstancePath, InstancePath), bool)> {
        let inside = |from| scope.engine_scope_starts_with(from);
        let itself = |from| element.is_some_and(|element| element.same_engine_scope(from));
        (self.instances.iter())
            .filter(|(from, _)| inside(from) || itself(from))
            .max_by_key(|(from, _)| from.depth())
            .map(|renamed| (renamed, inside(&renamed.0)))
    }
}

/// Compose simultaneous renames in the resolved hierarchy's original namespace.
/// Instances by the names the deck writes, with the nets, when `emitted`;
/// else the instances as they are drawn, which is how a configuration names
/// them.
pub fn hierarchy_reference_paths<'a>(
    root: &CellViewRef,
    resolution: &HierarchyResolution,
    renames: &impl Fn(&CellViewRef) -> Option<&'a DrawingRenames>,
    emitted: bool,
) -> Result<PathMappings, String> {
    let mut paths = Vec::new();
    let mut nets = Vec::new();
    let mut place = |drawing: &CellViewRef, parent: &InstancePath| {
        let Some(renames) = renames(drawing) else {
            return Ok(());
        };
        if emitted {
            nets.extend(renames.nets().iter().map(|net| (parent.clone(), net)));
        }
        renames.instances(parent, emitted, &mut paths)
    };
    place(root, &InstancePath::root())?;
    for binding in &resolution.bindings {
        if !binding.status.is_resolved() {
            continue;
        }
        for parent in binding.occurrences.iter() {
            if parent.is_root() {
                continue;
            }
            place(&binding.reference, &parent)?;
        }
    }
    let mut unique = BTreeMap::new();
    for (from, to) in paths {
        if let Some((_, previous)) = unique.insert(from.fold_key(), (from.clone(), to.clone()))
            && previous != to
        {
            return Err(format!(
                "Reference editing resolves '{from}' to incompatible final names."
            ));
        }
    }
    // Compose ancestor and descendant renames from original prefixes, never
    // by applying one rename to a previous rename's destination.
    let becomes = |from: &InstancePath| -> Result<InstancePath, String> {
        let mut prefix = InstancePath::root();
        let mut destination = InstancePath::root();
        for segment in from.segments() {
            prefix = prefix.child(segment).map_err(|error| error.to_string())?;
            let name = unique
                .get(&prefix.fold_key())
                .and_then(|(_, to)| to.segments().last())
                .unwrap_or(segment);
            destination = destination.child(name).map_err(|error| error.to_string())?;
        }
        Ok(destination)
    };
    let instances = (unique.values())
        .map(|(from, _)| Ok((from.clone(), becomes(from)?)))
        .collect::<Result<_, String>>()?;
    let mut renamed_nets = Vec::<(ProbeTarget, ProbeTarget)>::with_capacity(nets.len());
    for (scope, (old, new)) in nets {
        let from = ProbeTarget {
            scope: if old.global {
                InstancePath::root()
            } else {
                scope.clone()
            },
            leaf: old.text.clone(),
        };
        // Every occurrence of a cell view names a global again.
        if old.global && renamed_nets.iter().any(|(known, _)| *known == from) {
            continue;
        }
        let to = ProbeTarget {
            scope: if new.global {
                InstancePath::root()
            } else {
                becomes(&scope)?
            },
            leaf: new.text.clone(),
        };
        renamed_nets.push((from, to));
    }
    Ok(PathMappings {
        instances,
        nets: renamed_nets,
    })
}

/// Prepare rewritten flags without changing the source document.
pub fn remap_schematic_probes(
    source: &[SchematicProbe],
    mappings: &PathMappings,
) -> Result<Option<Vec<SchematicProbe>>, String> {
    if mappings.is_empty() || source.is_empty() {
        return Ok(None);
    }
    let mut probes = source.to_vec();
    let mut changed = false;
    for probe in &mut probes {
        if let Some(expression) = &probe.source_expression
            && let Some(rewritten) = remap_instance_probes_many(expression, mappings)?
        {
            if probe.reference == *expression {
                probe.reference = rewritten.clone();
            }
            probe.source_expression = Some(rewritten);
            probe.validate()?;
            changed = true;
        }
    }
    Ok(changed.then_some(probes))
}

#[cfg(test)]
mod tests;
