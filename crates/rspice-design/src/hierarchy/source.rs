//! Borrowed schematic, catalog and frozen hierarchy authority shared by design queries and netlisting.

use super::{ConfigurationExecutionBinding, ConfigurationExecutionPlan};
use crate::library::{Cell, LibraryCatalog, View, ViewType};
use crate::projection::{ConfigurationExecutionProjection, DesignProjection};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::schematic::component::LibraryCellInstance;
use crate::schematic::design_note::DesignNoteKind;
use crate::schematic::document::SchematicDocument;
use crate::schematic::spice_directive::global_card_names;
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::hierarchy_path::InstancePath;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

/// Borrow the source map's symbol and global declarations without copying it.
trait SchematicBuffers {
    fn resolve_symbol(
        &self,
        libraries: &LibraryCatalog,
        binding: &LibraryCellInstance,
    ) -> Option<ResolvedCellSymbol>;
    fn explicit_global_declarations(&self) -> Vec<String>;
}

impl<S: AsRef<SchematicDocument>> SchematicBuffers for HashMap<String, S> {
    fn resolve_symbol(
        &self,
        libraries: &LibraryCatalog,
        binding: &LibraryCellInstance,
    ) -> Option<ResolvedCellSymbol> {
        crate::symbol_resolver::SymbolResolver::new(libraries, self).resolve_binding(binding)
    }
    fn explicit_global_declarations(&self) -> Vec<String> {
        let documents = self.values().map(AsRef::as_ref);
        let mut declarations = documents
            .flat_map(|document| {
                let labels = document.net_labels.iter();
                let parts = document.components.iter();
                labels
                    .filter_map(crate::schematic::net_label::NetLabel::global_declaration)
                    .chain(parts.flat_map(|part| part.pin_net_declarations()))
            })
            .collect::<Vec<_>>();
        declarations.sort();
        declarations.dedup();
        declarations
    }
}

/// Read-only access to project cell masters for hierarchical netlisting.
///
/// The workspace owns the design as schematic buffers keyed
/// `"library/cell/view"`; this index exposes the schematic views as
/// netlist masters, case-insensitively.
pub struct HierarchySource<'a> {
    masters: HashMap<String, &'a SchematicDocument>,
    /// Every indexed cell view as its buffer key spells it, beside the
    /// document it names: the one way to say which cell view a borrowed
    /// buffer is.
    references: Vec<(CellViewRef, &'a SchematicDocument)>,
    libraries: Option<&'a LibraryCatalog>,
    schematic_buffers: Option<&'a dyn SchematicBuffers>,
    execution_plan: Option<ConfigurationExecutionPlan>,
    /// The nodes the design shares under a plain name, by that name in lower
    /// case: see [`Self::shared_names`].
    shared_names: OnceLock<BTreeMap<String, String>>,
}

/// Whether `name` is one SPICE shares across a whole design by its spelling:
/// `$G_VDD`, as LTspice, QSPICE and PSpice write a global node and as the
/// engine reads one.
fn is_shared_by_spelling(name: &str) -> bool {
    name.get(..2)
        .is_some_and(|start| start.eq_ignore_ascii_case("$G"))
}

/// Whether `name` alone says that it is one node across the whole design: by
/// a trailing `!`, or by a spelling SPICE shares.
pub(crate) fn is_global_by_spelling(name: &str) -> bool {
    name.ends_with('!') || is_shared_by_spelling(name)
}

impl<'a> HierarchySource<'a> {
    /// Index workspace schematic buffers (keys `"library/cell/view"`).
    pub fn from_buffers<S: AsRef<SchematicDocument>>(buffers: &'a HashMap<String, S>) -> Self {
        let mut masters = HashMap::new();
        let mut references = Vec::with_capacity(buffers.len());
        for (key, schematic) in buffers {
            let mut parts = key.split('/');
            let (Some(library), Some(cell), Some(view)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            masters.insert(Self::view_key(library, cell, view), schematic.as_ref());
            references.push((CellViewRef::new(library, cell, view), schematic.as_ref()));
        }
        Self {
            masters,
            references,
            libraries: None,
            schematic_buffers: None,
            execution_plan: None,
            shared_names: OnceLock::new(),
        }
    }

    /// Index schematic buffers and governed library symbol metadata so placed
    /// cell instances can use the same authored terminal geometry as the UI.
    pub fn from_workspace<S: AsRef<SchematicDocument>>(
        libraries: &'a LibraryCatalog,
        buffers: &'a HashMap<String, S>,
    ) -> Self {
        let mut source = Self::from_buffers(buffers);
        source.libraries = Some(libraries);
        source.schematic_buffers = Some(buffers);
        source
    }

    /// Bind a frozen design projection to the generator. The plan is cloned
    /// into this read-only source so later workspace edits cannot change a
    /// deck that is already being prepared.
    pub fn from_design_projection(
        libraries: &'a LibraryCatalog,
        projection: &'a DesignProjection,
    ) -> Self {
        let mut source = Self::from_design_projection_as_drawn(libraries, projection);
        source.execution_plan = Some(projection.plan().clone());
        source
    }

    /// A frozen design projection's buffers without its plan, for netlisting one cell view as drawn, as its own top. The
    /// plan's instance paths run from the configured root, so they name none
    /// of another cell view's own placements.
    pub fn from_design_projection_as_drawn(
        libraries: &'a LibraryCatalog,
        projection: &'a DesignProjection,
    ) -> Self {
        Self::from_workspace(libraries, projection.schematic_buffers())
    }

    /// Seal a resolved plan onto buffers indexed without a projection, for a
    /// test that needs a configuration without the workspace behind one.
    #[cfg(test)]
    pub(crate) fn with_execution_plan(mut self, plan: ConfigurationExecutionPlan) -> Self {
        self.execution_plan = Some(plan);
        self
    }

    /// The same binding for a caller holding the shared execution handle.
    pub fn from_execution_projection(
        libraries: &'a LibraryCatalog,
        projection: &'a ConfigurationExecutionProjection,
    ) -> Self {
        Self::from_design_projection(libraries, projection)
    }

    /// The global node an authored label names, exactly as written: this is
    /// what decides whether a name is global. A label is global when it says
    /// so itself, by a trailing `!` (a supply symbol's declaration carries
    /// one), when SPICE shares its spelling (`$G_VDD`), and when a `.global`
    /// card on a sheet of the design names it.
    pub fn canonical_global_label(&self, name: &str) -> Option<String> {
        (is_global_by_spelling(name)
            || self.shared_names().contains_key(&name.to_ascii_lowercase()))
        .then(|| name.to_owned())
    }

    /// Every `.GLOBAL` node the indexed views declare, sorted and once each.
    pub fn global_net_names(&self) -> Vec<String> {
        self.schematic_buffers
            .map(SchematicBuffers::explicit_global_declarations)
            .unwrap_or_default()
            .into_iter()
            .chain(self.shared_names().values().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The nodes the design shares under a plain name: each label SPICE
    /// shares by its spelling, and each name a `.global` card on one of its
    /// sheets lists. A frozen plan says which drawings are the design's, so
    /// a card on a drawing nothing places shares no name here; without one,
    /// every indexed drawing counts.
    fn shared_names(&self) -> &BTreeMap<String, String> {
        self.shared_names.get_or_init(|| {
            let planned = self.execution_plan.as_ref().map(|plan| {
                plan.occurrences
                    .nodes
                    .iter()
                    .filter_map(|node| node.binding.as_ref())
                    .map(|binding| {
                        let bound = &binding.resolved_reference;
                        Self::view_key(&bound.library, &bound.cell, &bound.view)
                    })
                    .collect::<HashSet<_>>()
            });
            let mut names = BTreeMap::new();
            for (reference, document) in &self.references {
                let key = Self::view_key(&reference.library, &reference.cell, &reference.view);
                if planned
                    .as_ref()
                    .is_some_and(|planned| !planned.contains(&key))
                {
                    continue;
                }
                let labels = document
                    .net_labels
                    .iter()
                    .map(|label| label.name.trim())
                    .filter(|name| is_shared_by_spelling(name))
                    .map(str::to_owned);
                let cards = document
                    .design_notes
                    .iter()
                    .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
                    .flat_map(|note| global_card_names(&note.text));
                for name in labels.chain(cards) {
                    names.entry(name.to_ascii_lowercase()).or_insert(name);
                }
            }
            names
        })
    }

    /// Resolve one exact Library/Cell/View schematic master.
    pub fn master_view(
        &self,
        library: &str,
        cell: &str,
        view: &str,
    ) -> Option<&'a SchematicDocument> {
        self.masters
            .get(&Self::view_key(library, cell, view))
            .copied()
    }

    pub fn execution_binding(
        &self,
        instance_path: &InstancePath,
    ) -> Option<&ConfigurationExecutionBinding> {
        self.execution_plan
            .as_ref()
            .and_then(|plan| plan.binding(instance_path))
    }

    /// Whether `binding` is a part placed from a model file
    /// ([`super::placed_from_a_model_file`]), where the project's design
    /// libraries are known.
    #[must_use]
    pub fn placed_from_a_model_file(&self, binding: &LibraryCellInstance) -> bool {
        self.libraries
            .is_some_and(|libraries| super::placed_from_a_model_file(libraries, binding))
    }

    /// The model file the symbol `binding` places was made from, by the name
    /// the project lists it under, when the symbol was made from one and can
    /// be read.
    #[must_use]
    pub fn symbol_model_library(&self, binding: &LibraryCellInstance) -> Option<String> {
        crate::model_bound_symbol::symbol_model_library(self.libraries?, binding)
            .ok()
            .flatten()
    }

    /// A frozen plan is authoritative even when it rejected an occurrence.
    /// `None` permits placed-binding inspection only when there is no plan.
    pub fn materialized_binding(
        &self,
        path: &InstancePath,
    ) -> Result<Option<&LibraryCellInstance>, String> {
        let Some(plan) = self.execution_plan.as_ref() else {
            return Ok(None);
        };
        plan.binding(path)
            .and_then(ConfigurationExecutionBinding::materialized_binding)
            .map(Some)
            .ok_or_else(|| {
                plan.refusal(path).map_or_else(
                    || format!("{path} is bound to no view that can run"),
                    str::to_owned,
                )
            })
    }

    /// Whether the occurrence at `path` is refused only because its pins no
    /// longer match its cell: its master resolves, and the run's hierarchy
    /// check says what to update.
    pub fn occurrence_is_stale(&self, path: &InstancePath) -> bool {
        self.execution_plan
            .as_ref()
            .is_some_and(|plan| plan.is_stale(path))
    }

    /// The frozen plan this source was bound to, when it carries one. A source
    /// indexed straight from workspace buffers — an inspection of one cell view
    /// rather than an execution — carries none.
    pub const fn execution_plan(&self) -> Option<&ConfigurationExecutionPlan> {
        self.execution_plan.as_ref()
    }

    /// Whether a configuration may rebind this source's instances.
    ///
    /// Every projection seals a plan, but only a configuration re-selects which
    /// view an occurrence binds to. A caller with no instance path cannot ask
    /// the plan what one occurrence resolved to, and answering from the placed
    /// binding instead would judge a master the configuration may have
    /// replaced; such a caller asks this and declines to answer rather than
    /// answering wrongly. Without a configuration the placed binding is the
    /// resolved one, so there is nothing to decline.
    pub fn has_execution_plan(&self) -> bool {
        self.execution_plan
            .as_ref()
            .is_some_and(|plan| plan.configuration_id().is_some())
    }

    /// Which cell view a borrowed document is, when it is one of the very
    /// buffers this source indexes.
    ///
    /// Identity, not content: two cell views may hold equal drawings, and a
    /// caller that hands over an editor copy rather than the indexed buffer is
    /// told nothing rather than told a guess.
    pub fn cellview_of(&self, document: &SchematicDocument) -> Option<CellViewRef> {
        self.references
            .iter()
            .find(|(_, indexed)| std::ptr::eq(*indexed, document))
            .map(|(reference, _)| reference.clone())
    }

    /// The exact cell view a placed binding names. A master is a Library/Cell/
    /// View, so the view is never dropped from the lookup: two views of one
    /// cell are two masters. See [`Self::placed_master`] for the one view a
    /// placement names that is not a master.
    pub fn schematic_master_for_binding(
        &self,
        binding: &LibraryCellInstance,
    ) -> Option<&'a SchematicDocument> {
        let master = Self::placed_master(binding);
        self.master_view(&master.library, &master.cell, &master.view)
    }

    /// The cell view a placed binding instantiates.
    ///
    /// That is the view it names, except a cell's `symbol`: a symbol is how
    /// an instance is drawn, not what it contains, so a placement made from
    /// it instantiates the cell's schematic. The hierarchy resolver binds it
    /// so, and the deck is written from what the resolver binds; a lookup
    /// that took `symbol` literally would find no master where the deck has
    /// one.
    pub fn placed_master(binding: &LibraryCellInstance) -> CellViewRef {
        let view = if binding.view.eq_ignore_ascii_case("symbol") {
            rspice_design_model::cell_view::DEFAULT_SCHEMATIC_VIEW
        } else {
            binding.view.as_str()
        };
        CellViewRef::new(&binding.library, &binding.cell, view)
    }

    /// The view type of one cell view, or the schematic every buffer in this
    /// index is when no library is bound to say otherwise.
    pub fn resolved_view_type(&self, reference: &CellViewRef) -> ViewType {
        self.libraries
            .and_then(|libraries| libraries.get_library(&reference.library))
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .map_or(ViewType::Schematic, |view| view.view_type)
    }

    /// The authoritative cell and view behind one reference, which is where a
    /// declared parameter contract lives. A source with no library bound to it
    /// has no authority to read one from.
    pub fn cell_declaration(
        &self,
        reference: &CellViewRef,
    ) -> Option<(&'a Cell, Option<&'a View>)> {
        let cell = self
            .libraries?
            .get_library(&reference.library)?
            .get_cell(&reference.cell)?;
        Some((cell, cell.get_view(&reference.view)))
    }

    pub fn resolved_symbol_for(&self, binding: &LibraryCellInstance) -> Option<ResolvedCellSymbol> {
        let libraries = self.libraries?;
        let schematic_buffers = self.schematic_buffers?;
        schematic_buffers.resolve_symbol(libraries, binding)
    }

    fn view_key(library: &str, cell: &str, view: &str) -> String {
        format!(
            "{}/{}/{}",
            library.to_ascii_lowercase(),
            cell.to_ascii_lowercase(),
            view.to_ascii_lowercase()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::design_note::DesignNote;
    use crate::schematic::net_label::{NetLabel, SupplyGlyph};
    use rspice_design_model::Point;

    /// LTspice, QSPICE and the engine share `$G_VDD` and a name a `.global`
    /// card lists under the name as written, so a flag of that name on any
    /// sheet is the one net of the design.
    #[test]
    fn a_name_spice_shares_is_global_as_it_is_written() {
        let drawing = |labels: &[&str], card: Option<&str>| {
            let mut document = SchematicDocument::default();
            for (id, name) in (1..).zip(labels) {
                document
                    .net_labels
                    .push(NetLabel::new(id, Point::default(), *name));
            }
            document.design_notes.extend(card.map(|card| {
                DesignNote::new(99, Point::default(), DesignNoteKind::SpiceDirective, card)
                    .expect("a directive note")
            }));
            document
        };
        let mut top = drawing(&["Shared", "$G_REF", "VCC"], Some(".global SHARED"));
        top.net_labels.push(NetLabel::supply(
            50,
            Point::default(),
            "VDD",
            SupplyGlyph::Bar,
        ));
        let buffers = HashMap::from([
            ("work/top/schematic".to_owned(), top),
            (
                "work/block/schematic".to_owned(),
                drawing(&["shared", "VCC"], None),
            ),
        ]);
        let libraries = LibraryCatalog::default();
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        for name in ["shared", "SHARED", "$G_REF", "$g_ref", "VDD!"] {
            assert_eq!(
                hierarchy.canonical_global_label(name).as_deref(),
                Some(name),
                "{name} is one net of the whole design"
            );
        }
        assert_eq!(hierarchy.canonical_global_label("VCC"), None);
        assert_eq!(hierarchy.global_net_names(), ["$G_REF", "SHARED", "VDD!"]);
    }
}
