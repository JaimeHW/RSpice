//! Specific changes to the persisted identities carried by placed instances.

use super::super::component_type::ComponentType;
use super::super::functional_catalog::placement_value;
use super::super::{
    component::{Component, LibraryCellInstance},
    identity::DocumentRepair,
};
use super::Schematic;
use crate::library::LibraryCatalog;

// Count of drawings revalidated against the cell catalog since the last
// reset, so a test can assert that taking a set of cells out of a project
// revalidates each drawing once, however many cells went.
#[cfg(any(test, feature = "schematic-test-fixtures"))]
thread_local! {
    static REVALIDATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The drawings revalidated against the cell catalog on this thread since the
/// last reset.
#[cfg(any(test, feature = "schematic-test-fixtures"))]
pub fn binding_revalidation_count() -> u64 {
    REVALIDATIONS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "schematic-test-fixtures"))]
pub fn reset_binding_revalidation_count() {
    REVALIDATIONS.with(|count| count.set(0));
}

impl Schematic {
    /// Rewrite, by `rebind`, every binding `places` picks, answering how many
    /// there are. A drawing that has none of them is not written, so its
    /// stamp, and everything derived from its content, stands.
    ///
    /// The drawings its history can restore are rewritten with it: a cell's
    /// new name is not an edit of this drawing, so undoing one must not
    /// bring the old name back.
    fn remap_bindings(
        &mut self,
        places: impl Fn(&LibraryCellInstance) -> bool,
        rebind: impl Fn(&mut LibraryCellInstance),
    ) -> usize {
        let placed = |component: &Component| component.library_cell.as_ref().is_some_and(&places);
        let moved = |component: &mut Component| {
            let Some(binding) = component.library_cell.as_mut() else {
                return;
            };
            // The part shows what it places until a person types a value.
            let named = component.value == placement_value(binding);
            rebind(binding);
            if named {
                component.value = placement_value(binding);
            }
        };
        self.history.committed.change_parts(placed, moved);
        let mut remapped = 0;
        for component in &mut self.document.unstamped_mut().components {
            if placed(component) {
                moved(component);
                remapped += 1;
            }
        }
        if remapped > 0 {
            self.document.touch();
        }
        remapped
    }

    pub fn rename_library_bindings(&mut self, library: &str, new_name: &str) -> usize {
        self.remap_bindings(
            |binding| binding.library == library,
            |binding| new_name.clone_into(&mut binding.library),
        )
    }

    pub fn rename_cell_bindings(&mut self, library: &str, cell: &str, new_name: &str) -> usize {
        self.remap_bindings(
            |binding| binding.library == library && binding.cell == cell,
            |binding| new_name.clone_into(&mut binding.cell),
        )
    }

    /// Bind every placement of `from_library`/`from_cell` to
    /// `to_library`/`to_cell` instead, each keeping the view it names: a cell
    /// moved to another library, or a copied drawing taking up the copies of
    /// the cells it instantiates.
    pub fn rebind_cell_bindings(
        &mut self,
        (from_library, from_cell): (&str, &str),
        (to_library, to_cell): (&str, &str),
    ) -> usize {
        self.remap_bindings(
            |binding| binding.library == from_library && binding.cell == from_cell,
            |binding| {
                to_library.clone_into(&mut binding.library);
                to_cell.clone_into(&mut binding.cell);
            },
        )
    }

    pub fn rename_view_bindings(
        &mut self,
        library: &str,
        cell: &str,
        view: &str,
        new_name: &str,
    ) -> usize {
        self.remap_bindings(
            |binding| binding.library == library && binding.cell == cell && binding.view == view,
            |binding| new_name.clone_into(&mut binding.view),
        )
    }

    pub fn restore_placement_binding(&mut self, object: u64, expected: &LibraryCellInstance) {
        let Some(binding) = self
            .document
            .components
            .iter_mut()
            .find(|component| component.id == object)
            .and_then(|component| component.library_cell.as_mut())
        else {
            return;
        };
        if binding.library == expected.library
            && binding.cell == expected.cell
            && binding.view == expected.view
        {
            *binding = expected.clone();
        }
    }

    /// How many generated Verilog-A placements no longer match the compiled
    /// catalog. They stay in the document untouched.
    pub fn unresolved_generated_binding_count(&self) -> usize {
        use super::super::generated_veriloga_catalog::validate_generated_veriloga_binding;
        self.document
            .components
            .iter()
            .filter_map(|component| component.library_cell.as_ref())
            .filter(|binding| binding.generated_veriloga.is_some())
            .filter(|binding| validate_generated_veriloga_binding(binding).is_err())
            .count()
    }
}

impl Schematic {
    pub fn remove_master_placements(
        &mut self,
        library: &str,
        cell: &str,
        view: Option<&str>,
    ) -> DocumentRepair {
        self.document.components.retain(|component| {
            !component.library_cell.as_ref().is_some_and(|binding| {
                binding.library == library
                    && binding.cell == cell
                    && view.is_none_or(|view| binding.view == view)
            })
        });
        let repaired = self.repair_document();
        self.invalidate_topology();
        repaired
    }

    pub fn remove_cyclic_master_placements(&mut self, master_key: &str) -> DocumentRepair {
        self.document.components.retain(|component| {
            component.library_cell.as_ref().is_none_or(|binding| {
                rspice_design_model::cell_view::CellViewRef::new(
                    &binding.library,
                    &binding.cell,
                    &binding.view,
                )
                .key()
                    != master_key
            })
        });
        let repaired = self.repair_document();
        self.invalidate_topology();
        repaired
    }
}

impl Schematic {
    /// Strip the netlist identity from every placement whose master cell is
    /// gone from its library, answering the masters that are missing. Every
    /// frame's sync runs it, so the document is written only when a binding
    /// still claims an identity: a sync that finds nothing to strip leaves
    /// its stamp alone.
    pub fn revalidate_instance_bindings(&mut self, libraries: &LibraryCatalog) -> Vec<String> {
        #[cfg(any(test, feature = "schematic-test-fixtures"))]
        REVALIDATIONS.with(|count| count.set(count.get().wrapping_add(1)));
        let mut missing_masters = Vec::new();
        let mut stale = Vec::new();
        for (index, component) in self.document.components.iter().enumerate() {
            if component.kind != ComponentType::CellInstance {
                continue;
            }
            let Some(binding) = component.library_cell.as_ref() else {
                continue;
            };
            if binding.is_executable_builtin() {
                continue;
            }
            let Some(library) = libraries.get_library(&binding.library) else {
                continue;
            };
            if library.get_cell(&binding.cell).is_some() {
                continue;
            }
            if binding.module_name.is_some()
                || binding.source_path.is_some()
                || binding.netlist_template.is_some()
                || !binding.parameter_order.is_empty()
            {
                stale.push(index);
            }
            missing_masters.push(format!(
                "{}/{}/{}",
                binding.library, binding.cell, binding.view
            ));
        }
        if !stale.is_empty() {
            let components = &mut self.document.components;
            for index in stale {
                if let Some(binding) = components[index].library_cell.as_mut() {
                    binding.module_name = None;
                    binding.source_path = None;
                    binding.netlist_template = None;
                    binding.parameter_order.clear();
                }
            }
        }
        missing_masters.sort_unstable();
        missing_masters.dedup();
        missing_masters
    }
}
