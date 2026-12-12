//! What a placed part names among the project's model files, and where a run
//! of the open test finds it: the one answer the inspector, the parts index
//! and the Project page give.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rspice_design::schematic::component::{Component, LibraryCellInstance};
use rspice_design::schematic::component_type::ComponentType;
use rspice_model_library::lookup::{DefinitionKind, Lookup, ModelLookup, ModelSource};
use rspice_vocabulary::product::ModelSections;

use super::Model;
use crate::state::model_library::{ModelFileChoice, ModelLibrary, ModelSubcircuitInterface};

/// The order the open test's runs look a name up in, as last made. It holds
/// every name the test's model files define, thousands in a foundry kit, and
/// the inspector asks it about the selected part in every frame.
#[derive(Clone, Default)]
pub struct ModelLookupMemo(RefCell<Option<(LookupInputs, Arc<ModelLookup>)>>);

/// What a lookup is made from: the stamp of the project's model files, the
/// test's choices of them, and the sections its run set's rows read.
type LookupInputs = (u64, Vec<ModelFileChoice>, ModelSections);

/// The definition a part names, as a run of the open test finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartDefinition {
    /// The name, as the part gives it.
    pub name: String,
    /// The model file the part names it from, where it names one.
    pub named: Option<String>,
    /// What it was found as: a card or a subcircuit.
    pub kind: DefinitionKind,
    /// Where it was found, if it was.
    pub lookup: Lookup,
}

impl Model {
    /// The order the open test's runs look a name up in, made again only
    /// when the project's model files or what the test reads of them change.
    #[must_use]
    pub fn model_lookup(&self) -> Arc<ModelLookup> {
        let stamp = self.model_library_manager.content_stamp();
        let choices = &self.sim_setup.model_file_choices;
        let rows = self.sim_setup.run_set.sections_named();
        let mut memo = self.model_lookup_memo.0.borrow_mut();
        if let Some(((of, chosen, read), lookup)) = &*memo
            && (*of, chosen, read) == (stamp, choices, &rows)
        {
            return Arc::clone(lookup);
        }
        let lookup = Arc::new(self.model_library_manager.model_lookup(choices, &rows));
        *memo = Some(((stamp, choices.clone(), rows), Arc::clone(&lookup)));
        lookup
    }

    /// What [`Self::model_lookup`] is made from, as one number: the same for
    /// this model and a copy of it, and another once a run of the open test
    /// may find a name elsewhere.
    #[must_use]
    pub(in crate::workbench) fn model_lookup_key(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.model_library_manager.content_stamp().hash(&mut hasher);
        self.sim_setup.model_file_choices.hash(&mut hasher);
        self.sim_setup.run_set.sections_named().hash(&mut hasher);
        hasher.finish()
    }

    /// The model file `component` names its model or subcircuit from: its own
    /// `model_library`, else the file it was placed from or its symbol was
    /// made from. `None` when it names none, or its symbol cannot be read,
    /// which the run says.
    #[must_use]
    pub fn model_file_named_by(&self, component: &Component) -> Option<String> {
        model_library_chosen(component)
            .or_else(|| self.model_file_of_cell(component.library_cell.as_ref()?))
    }

    /// Whether `binding` is a part placed from a model file, an instance of
    /// a subcircuit there rather than of a cell of the project.
    #[must_use]
    pub fn placed_from_a_model_file(&self, binding: &LibraryCellInstance) -> bool {
        rspice_design::hierarchy::placed_from_a_model_file(self.library_manager.catalog(), binding)
    }

    /// The model file `binding` was placed from, or the symbol it places was
    /// made from, when it was made from one and can be read.
    pub(crate) fn model_file_of_cell(&self, binding: &LibraryCellInstance) -> Option<String> {
        if self.placed_from_a_model_file(binding) {
            return Some(binding.library.clone());
        }
        if binding.netlist_template.is_none() || binding.is_executable_builtin() {
            return None;
        }
        rspice_simulation::model_sources::symbol_model_library(
            self.library_manager.catalog(),
            binding,
        )
        .ok()
        .flatten()
    }

    /// The definition `component` names among the project's model files, as a
    /// run of the open test finds it. `None` for a part that names none.
    #[must_use]
    pub fn part_definition(&self, component: &Component) -> Option<PartDefinition> {
        component.named_definition()?;
        self.part_definition_in(&self.model_lookup(), component)
    }

    /// [`Self::part_definition`] over `lookup`, the open test's
    /// [`Self::model_lookup`], made once for many parts.
    #[must_use]
    pub fn part_definition_in(
        &self,
        lookup: &ModelLookup,
        component: &Component,
    ) -> Option<PartDefinition> {
        let definition = component.named_definition()?;
        let named = self.model_file_named_by(component);
        let (kind, lookup) =
            lookup.find_as(definition.named_as, &definition.name, named.as_deref());
        Some(PartDefinition {
            name: definition.name,
            named,
            kind,
            lookup,
        })
    }

    /// Whether `component` is a built-in transistor whose model is a
    /// subcircuit, as a process kit writes its transistors.
    #[must_use]
    pub fn is_kit_transistor(&self, component: &Component) -> bool {
        self.is_kit_transistor_in(&self.model_lookup(), component)
    }

    fn is_kit_transistor_in(&self, lookup: &ModelLookup, component: &Component) -> bool {
        matches!(component.kind, ComponentType::Nmos | ComponentType::Pmos)
            && component.library_cell.is_none()
            && self
                .part_definition_in(lookup, component)
                .is_some_and(|definition| definition.kind == DefinitionKind::Subcircuit)
    }

    /// The models of the project's built-in transistors that are
    /// subcircuits, folded, as a design check reads them.
    pub(in crate::workbench) fn kit_transistor_models(&self) -> BTreeSet<String> {
        let lookup = self.model_lookup();
        let active = self.workspace.content.active_key();
        let drawings = self.workspace.content.schematic_buffers.iter();
        std::iter::once(self.schematic.document())
            .chain(
                drawings
                    .filter(|(key, _)| **key != active)
                    .map(|(_, drawing)| drawing.document()),
            )
            .flat_map(|document| &document.components)
            .filter(|component| self.is_kit_transistor_in(&lookup, component))
            .filter_map(Component::named_definition)
            .map(|definition| definition.name.to_ascii_lowercase())
            .collect()
    }

    /// The name a run of the open test writes `component`'s element under,
    /// as the engine knows it: a built-in transistor whose model is a kit's
    /// subcircuit is an instance of it, `XM1` for `M1`, and every other part
    /// is its own element.
    #[must_use]
    pub fn element_run_as(&self, component: &Component) -> String {
        if self.is_kit_transistor(component) {
            rspice_vocabulary::hierarchy_path::written_instance_name(
                "X",
                &component.spice_instance_name(),
            )
        } else {
            component.engine_element_name()
        }
    }

    /// The model file a run reads `definition` from, when it finds it in one.
    #[must_use]
    pub fn library_defining(&self, definition: &PartDefinition) -> Option<&ModelLibrary> {
        self.model_library_manager.library_found(&definition.lookup)
    }

    /// The subcircuit `definition` is, when a run finds it as one.
    #[must_use]
    pub fn subcircuit_defining(
        &self,
        definition: &PartDefinition,
    ) -> Option<&ModelSubcircuitInterface> {
        if definition.kind != DefinitionKind::Subcircuit {
            return None;
        }
        let library = self.library_defining(definition)?;
        let read = self.sections_read(library);
        let named = |subcircuit: &&ModelSubcircuitInterface| {
            subcircuit.name.eq_ignore_ascii_case(&definition.name)
        };
        library
            .subcircuits
            .values()
            .filter(named)
            .find(|subcircuit| ModelLibrary::reads_section(subcircuit.section.as_deref(), &read))
    }
}

/// The model file a part's own `model_library` names.
pub(crate) fn model_library_chosen(component: &Component) -> Option<String> {
    crate::state::parse_params_string(&component.params)
        .remove("model_library")
        .map(|library| library.trim().to_owned())
        .filter(|library| !library.is_empty())
}

impl PartDefinition {
    /// Whether a run finds it in what ships with RSpice.
    #[must_use]
    pub fn ships_with_rspice(&self) -> bool {
        self.lookup.found == Some(ModelSource::RSpiceLibrary)
    }
}
