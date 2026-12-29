//! What a placed part names among the project's model files, and where a run
//! of the open test finds it: the one answer the inspector, the parts index
//! and the Project page give.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rspice_design::drc::PinOrderChange;
use rspice_design::schematic::component::{Component, LibraryCellInstance};
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::document::SchematicDocument;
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
        rspice_design::model_bound_symbol::symbol_model_library(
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

    /// Whether a SPICE directive on the open drawing, or on a top drawing a
    /// test simulates, defines what `component`, a part of the open drawing,
    /// names. A run reads it there before it looks in any model file, unless
    /// the part names a file.
    #[must_use]
    pub fn defined_on_a_sheet(&self, component: &Component) -> bool {
        let Some(definition) = component.named_definition() else {
            return false;
        };
        let name = definition.name.to_ascii_uppercase();
        self.model_file_named_by(component).is_none()
            && (definitions_on_sheet(self.schematic.document()).contains(&name)
                || self
                    .simulated_cells()
                    .iter()
                    .filter_map(|top| self.drawing(top))
                    .any(|top| definitions_on_sheet(top.document).contains(&name)))
    }

    /// Whether a SPICE directive on the top drawing of the open test holds
    /// the element line of `name`.
    #[must_use]
    pub fn written_in_a_directive(&self, name: &str) -> bool {
        self.drawing(&self.plan_root_reference())
            .into_iter()
            .flat_map(|drawing| &drawing.document.design_notes)
            .filter(|note| note.kind == crate::state::DesignNoteKind::SpiceDirective)
            .flat_map(|note| note.text.lines())
            .filter_map(|line| line.split_whitespace().next())
            .any(|word| word.eq_ignore_ascii_case(name))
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
        self.drawings()
            .iter()
            .flat_map(|drawing| &drawing.document.components)
            .filter(|component| self.is_kit_transistor_in(&lookup, component))
            .filter_map(Component::named_definition)
            .map(|definition| definition.name.to_ascii_lowercase())
            .collect()
    }

    /// The subcircuits of the project's model files that parts were placed
    /// with in another order of pins than a run of the open test reads them
    /// in, each order once, as a design check reads them. A linked file that
    /// changed is judged by the pins the last look at it read, since a run
    /// reads it as it is on disk.
    pub(in crate::workbench) fn pin_order_changes(&self) -> Vec<PinOrderChange> {
        let lookup = self.model_lookup();
        let mut changes = Vec::new();
        for drawing in self.drawings() {
            for component in &drawing.document.components {
                let Some(binding) = component.library_cell.as_ref() else {
                    continue;
                };
                if binding.terminal_order.is_empty() || !self.placed_from_a_model_file(binding) {
                    continue;
                }
                let Some(definition) = self.part_definition_in(&lookup, component) else {
                    continue;
                };
                let (Some(library), Some(subcircuit)) = (
                    self.library_defining(&definition),
                    self.subcircuit_defining(&definition),
                ) else {
                    continue;
                };
                let read = self.pins_run(library, subcircuit);
                if !PinOrderChange::reorders(&binding.terminal_order, read) {
                    continue;
                }
                let file = subcircuit
                    .file_path
                    .as_deref()
                    .and_then(std::path::Path::file_name)
                    .map_or_else(
                        || library.name.clone(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                changes.push(PinOrderChange {
                    library: binding.library.clone(),
                    subcircuit: binding
                        .module_name
                        .clone()
                        .unwrap_or_else(|| binding.cell.clone()),
                    placed: binding.terminal_order.clone(),
                    read: read.to_vec(),
                    section: subcircuit.section.clone(),
                    file,
                });
            }
        }
        // In one order whichever drawing is in front, so the check's inputs
        // are the same.
        changes.sort();
        changes.dedup();
        changes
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

    /// The model file a run reads `definition` from, when it finds it in one,
    /// or the RSpice library's named devices, when it is one of them.
    #[must_use]
    pub fn library_defining(&self, definition: &PartDefinition) -> Option<&ModelLibrary> {
        let manager = &self.model_library_manager;
        manager.library_found(&definition.lookup).or_else(|| {
            (definition.ships_with_rspice() && definition.kind == DefinitionKind::Model)
                .then(|| manager.devices().library())
                .filter(|library| {
                    (library.models.values())
                        .any(|model| model.name.eq_ignore_ascii_case(&definition.name))
                })
        })
    }

    /// The card of `component`, a functional part that is a named device, as
    /// the project defines it, when a run of the open test reads one of the
    /// project's own. None when the run reads the card the placement keeps.
    #[must_use]
    pub fn project_card(&self, component: &Component) -> Option<String> {
        let binding = component.library_cell.as_ref()?;
        binding.functional_device()?;
        let definition = self.part_definition(component)?;
        let library = self
            .model_library_manager
            .library_found(&definition.lookup)?;
        let index = self.parts_index();
        let text = (index.part_named(&library.name, &definition.name)?.text).clone()?;
        let part = &binding.builtin_functional.as_ref()?.stable_id;
        crate::state::part_of_card(&text)
            .is_some_and(|of| of.stable_id == *part)
            .then_some(text)
    }

    /// Whether anything a run reads defines the device `component`, a
    /// functional part, names: the project, or the card it keeps.
    #[must_use]
    pub fn finds_functional_device(&self, component: &Component) -> bool {
        let Some(definition) = self.part_definition(component) else {
            return false;
        };
        match definition.lookup.found {
            Some(ModelSource::RSpiceLibrary) | None => (component.library_cell.as_ref())
                .and_then(LibraryCellInstance::device_card)
                .is_some_and(|card| !card.version.is_empty()),
            Some(_) => self.project_card(component).is_some(),
        }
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
        library
            .subcircuits_named(&definition.name, &self.sections_read(library))
            .into_iter()
            .next()
    }
}

/// The models and subcircuits the SPICE directives on `document` define, in
/// upper case. What a subcircuit defines inside itself is its own.
#[must_use]
pub fn definitions_on_sheet(document: &SchematicDocument) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for note in &document.design_notes {
        if note.kind != crate::state::DesignNoteKind::SpiceDirective {
            continue;
        }
        let mut inside = 0_usize;
        for (_, keyword, card) in rspice_simulation::netlist_gen::directive_cards(&note.text) {
            if matches!(keyword.as_str(), ".model" | ".subckt")
                && inside == 0
                && let Some(name) = card.split_whitespace().nth(1)
            {
                names.insert(name.to_ascii_uppercase());
            }
            match keyword.as_str() {
                ".subckt" => inside += 1,
                ".ends" => inside = inside.saturating_sub(1),
                _ => {}
            }
        }
    }
    names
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
