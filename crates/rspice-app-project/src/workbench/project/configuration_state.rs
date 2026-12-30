//! What the Project > Configuration page keeps between frames: which
//! configuration is in front of the reader, the edits not yet applied to it,
//! the refusal the last transaction on it stated, and the hierarchy those
//! edits resolve to.
//!
//! The project's configuration catalog stays the authority. Nothing here is
//! saved with the project, and nothing here changes what a run executes: an
//! edit reaches the project only through Apply.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use rspice_design::configuration_set::{BindingTarget, check_definition};
use rspice_design::stamped::Stamped;

use crate::state::workspace::{DesignProjectionCache, DesignProjectionKey, HierarchyResolution};
use crate::state::{
    CellViewRef, ConfigurationCellBinding, ConfigurationPlatform, ConfigurationSetCatalog,
    ConfigurationSetDefinition, ConfigurationSetError, ConfigurationSetId,
    ConfigurationSetOverride, InstancePath, InstancePathPattern, LibraryManager, ProjectWorkspace,
    SchematicState, ViewType, default_view_search_order,
};
use crate::ui::widgets::table::TableState;
use crate::workbench::app::dialogs::project::configuration::ConfigurationCheck;

/// The view-to-use choice that keeps the view list an instance or a cell
/// inherits.
pub(crate) const INHERITED: &str = "Inherited";

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Times this thread walked a configuration's bindings, its instance
    /// paths or the libraries' views to draw the Configuration page, or
    /// the elaborated design to count it for the Overview.
    pub static CONFIGURATION_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn count_scan() {
    #[cfg(any(test, feature = "test-support"))]
    CONFIGURATION_SCANS.with(|scans| scans.set(scans.get() + 1));
}

/// The configuration the page shows. `Default` is the built-in search order
/// a project runs with when no configuration is used for runs; it is not a
/// catalog entry and can be neither renamed nor deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigurationSelection {
    Default,
    Configuration(ConfigurationSetId),
}

/// Edits to one configuration that are not applied yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationDraft {
    pub(crate) id: ConfigurationSetId,
    /// The revision the edits started from. Apply commits against it, so a
    /// change made elsewhere in the meantime is refused, never overwritten.
    pub(crate) base_revision: u64,
    /// The configuration as the project held it at that revision: what a
    /// change made since is told apart from the edits by.
    base: ConfigurationSetDefinition,
    pub(crate) definition: ConfigurationSetDefinition,
}

/// The steps of Undo and Redo among the edits not applied: the whole
/// definition before each edit, newest last. They are of one configuration at
/// one revision, and mean nothing to another.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DraftSteps {
    id: ConfigurationSetId,
    base_revision: u64,
    undo: Vec<ConfigurationSetDefinition>,
    redo: Vec<ConfigurationSetDefinition>,
}

/// Text typed into one of the page's fields and not committed yet. A field
/// commits on Enter or when it loses focus, so typing never re-resolves the
/// design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldEdit {
    /// Which field: its own stable key.
    pub(crate) field: String,
    pub text: String,
    /// Why the text was refused when it was committed. The field keeps what
    /// was typed, and says this under it, until it is corrected or put back.
    pub refusal: Option<String>,
}

/// One change to an instance or pattern binding, made in the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BindingChange {
    Views(crate::ui::widgets::OrderedChipsEdit),
    Stop(Option<String>),
    OnlyOn(Vec<ConfigurationPlatform>),
    /// A pattern binding's pattern.
    Path(String),
    /// Stop naming views, so they are inherited again; the binding's
    /// platforms stay.
    Inherit,
    Remove,
}

/// The two tables under the global bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigurationTab {
    #[default]
    Instances,
    Cells,
}

/// The table row whose properties the inspector shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigurationRow {
    /// One expanded instance, by canonical path.
    Instance(String),
    /// One pattern binding, by its pattern as written.
    Pattern(String),
    /// One library/cell, bound or not.
    Cell { library: String, cell: String },
}

/// A binding Copy binding put aside: what Paste binding gives each row it
/// is pasted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CopiedBinding {
    /// The cell it runs in place of the placed one, if it names one.
    pub(crate) target: Option<BindingTarget>,
    pub(crate) views: Vec<String>,
    pub(crate) stop: Option<String>,
    /// The platforms an instance or pattern binding is limited to; `None`
    /// for a cell binding, which holds none.
    pub(crate) platforms: Option<Vec<ConfigurationPlatform>>,
}

/// The Configuration page's own state.
#[derive(Debug, Clone, Default)]
pub struct ConfigurationPageState {
    /// What the reader picked. `None` follows whatever is used for runs, so
    /// a project opens on the configuration it netlists with.
    selection: Option<ConfigurationSelection>,
    draft: Option<ConfigurationDraft>,
    /// The steps that made the draft, and those Undo took back.
    steps: Option<DraftSteps>,
    /// Why the last apply, activation or deletion was refused. It stays on
    /// the page until the next transaction or a new selection.
    pub refusal: Option<String>,
    /// A configuration the reader picked while the one in front had edits
    /// that are not applied; the page asks before it switches.
    pub(crate) pending_selection: Option<ConfigurationSelection>,
    pub tab: ConfigurationTab,
    /// The row the inspector shows: the lead of the shown table's selection.
    pub row: Option<ConfigurationRow>,
    /// Each table's selection, filter and sideways scroll.
    pub instances_table: TableState,
    pub cells_table: TableState,
    /// The binding Copy binding put aside, for Paste binding.
    pub(crate) copied_binding: Option<CopiedBinding>,
    pub field_edit: Option<FieldEdit>,
    /// Instances opened or closed against the tree's default, by fold key:
    /// the design root is open, and an instance under it shows what it
    /// places once it is opened, as the Hierarchy Editor's tree does.
    toggled: BTreeSet<String>,
    /// Counts the changes to the edits, so the resolution is keyed on which
    /// edits it resolved without comparing them.
    draft_revision: u64,
    resolution: ResolutionCache,
    /// The revision of the configuration the edits could not follow, so the
    /// page does not try again every frame.
    unfollowed: Option<u64>,
    /// The Apply or Use for runs waiting on the check that runs could
    /// execute with what it commits.
    pub(crate) check: Option<ConfigurationCheck>,
    /// Holds each check started from here until the test releases it.
    #[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
    pub check_hold: Option<crate::workbench::app::dialogs::project::CheckpointJobHold>,
}

impl ConfigurationPageState {
    /// The configuration in front of the reader. A picked configuration that
    /// no longer exists falls back to the one used for runs.
    pub fn selection(&self, catalog: &ConfigurationSetCatalog) -> ConfigurationSelection {
        match self.selection {
            Some(ConfigurationSelection::Default) => ConfigurationSelection::Default,
            Some(ConfigurationSelection::Configuration(id)) if catalog.find(id).is_some() => {
                ConfigurationSelection::Configuration(id)
            }
            _ => catalog
                .active_configuration_id()
                .map_or(ConfigurationSelection::Default, |id| {
                    ConfigurationSelection::Configuration(id)
                }),
        }
    }

    /// Put `selection` in front of the reader, dropping any edits to the
    /// configuration it replaces. Callers ask first when those edits are not
    /// applied (see [`Self::request_selection`]).
    pub fn select(&mut self, selection: ConfigurationSelection) {
        if self.selection != Some(selection) {
            self.refusal = None;
            self.row = None;
        }
        if self
            .draft
            .as_ref()
            .is_some_and(|draft| selection != ConfigurationSelection::Configuration(draft.id))
        {
            self.set_draft(None);
        }
        if self
            .steps
            .as_ref()
            .is_some_and(|steps| selection != ConfigurationSelection::Configuration(steps.id))
        {
            self.steps = None;
        }
        self.selection = Some(selection);
        self.pending_selection = None;
    }

    /// The reader picked `selection`. Edits that are not applied are never
    /// dropped silently: with some in front, the switch waits for an answer.
    pub fn request_selection(
        &mut self,
        catalog: &ConfigurationSetCatalog,
        selection: ConfigurationSelection,
    ) {
        if self.is_dirty(catalog) && self.selection(catalog) != selection {
            self.pending_selection = Some(selection);
        } else {
            self.select(selection);
        }
    }

    /// The unapplied edits, if any.
    pub fn draft(&self) -> Option<&ConfigurationDraft> {
        self.draft.as_ref()
    }

    /// The name of the configuration whose edits are not applied, if any.
    pub fn unapplied_edits(&self, catalog: &ConfigurationSetCatalog) -> Option<String> {
        self.draft
            .as_ref()
            .filter(|_| self.is_dirty(catalog))
            .and_then(|draft| catalog.find(draft.id))
            .map(|committed| committed.name().to_owned())
    }

    /// Whether there are edits that Apply would commit.
    pub fn is_dirty(&self, catalog: &ConfigurationSetCatalog) -> bool {
        self.draft.as_ref().is_some_and(|draft| {
            catalog
                .find(draft.id)
                .is_some_and(|committed| committed.definition() != &draft.definition)
        })
    }

    /// The definition the page shows for `id`: the edits when there are
    /// some, otherwise what the project holds.
    pub fn definition<'a>(
        &'a self,
        catalog: &'a ConfigurationSetCatalog,
        id: ConfigurationSetId,
    ) -> Option<&'a ConfigurationSetDefinition> {
        self.draft
            .as_ref()
            .filter(|draft| draft.id == id)
            .map(|draft| &draft.definition)
            .or_else(|| catalog.find(id).map(|committed| committed.definition()))
    }

    /// Edit `id`'s definition. The first edit starts the draft from what the
    /// project holds; an edit that puts it back the way it was ends it. An
    /// edit the configuration could not store is refused here, at the field
    /// that made it: the draft stays as it was and [`Self::refusal`] says
    /// why, so the tables never stop resolving because of one bad entry.
    /// Returns whether the edit was taken.
    pub fn edit(
        &mut self,
        catalog: &ConfigurationSetCatalog,
        id: ConfigurationSetId,
        edit: impl FnOnce(&mut ConfigurationSetDefinition),
    ) -> bool {
        let Some(committed) = catalog.find(id) else {
            return false;
        };
        let before = match &self.draft {
            Some(draft) if draft.id == id => &draft.definition,
            _ => committed.definition(),
        }
        .clone();
        let mut definition = before.clone();
        edit(&mut definition);
        if let Err(error) = check_definition(&definition) {
            self.refusal = Some(plain_refusal(&error));
            return false;
        }
        self.refusal = None;
        if definition == before {
            return true;
        }
        self.hold(committed, definition);
        let base_revision = self
            .draft
            .as_ref()
            .map_or(committed.revision(), |draft| draft.base_revision);
        let steps = self
            .steps
            .take()
            .filter(|steps| steps.id == id && steps.base_revision == base_revision);
        let mut undo = steps.map(|steps| steps.undo).unwrap_or_default();
        undo.push(before);
        self.steps = Some(DraftSteps {
            id,
            base_revision,
            undo,
            redo: Vec::new(),
        });
        true
    }

    /// Hold `definition` as the edits to `committed`, or none where it is
    /// what the project holds.
    fn hold(
        &mut self,
        committed: &rspice_design::configuration_set::ConfigurationSet,
        definition: ConfigurationSetDefinition,
    ) {
        let id = committed.id();
        let (base_revision, base) = match &self.draft {
            Some(draft) if draft.id == id => (draft.base_revision, draft.base.clone()),
            _ => (committed.revision(), committed.definition().clone()),
        };
        self.set_draft(
            (definition != *committed.definition()).then_some(ConfigurationDraft {
                id,
                base_revision,
                base,
                definition,
            }),
        );
    }

    /// The steps among the edits to the configuration in front, where they
    /// are of what the project holds of it now.
    fn steps(&self, catalog: &ConfigurationSetCatalog) -> Option<&DraftSteps> {
        self.steps.as_ref().filter(|steps| {
            self.selection(catalog) == ConfigurationSelection::Configuration(steps.id)
                && catalog.find(steps.id).is_some_and(|committed| {
                    let from = self
                        .draft
                        .as_ref()
                        .map_or(committed.revision(), |draft| draft.base_revision);
                    from == steps.base_revision
                })
        })
    }

    /// Whether Undo (`undo`) or Redo is this page's to answer: it has such a
    /// step among its edits, or edits not applied, which no step of the
    /// project may be taken past.
    pub(crate) fn takes_step(&self, catalog: &ConfigurationSetCatalog, undo: bool) -> bool {
        self.is_dirty(catalog) || self.can_step(catalog, undo)
    }

    /// Whether there is an edit for Undo (`undo`) or Redo to step.
    pub(crate) fn can_step(&self, catalog: &ConfigurationSetCatalog, undo: bool) -> bool {
        self.steps(catalog).is_some_and(|steps| {
            let taken = if undo { &steps.undo } else { &steps.redo };
            !taken.is_empty()
        })
    }

    /// Take back the last edit not applied (`undo`), or put back the last one
    /// taken back.
    pub(crate) fn step(&mut self, catalog: &ConfigurationSetCatalog, undo: bool) {
        if !self.can_step(catalog, undo) {
            return;
        }
        let Some(mut steps) = self.steps.take() else {
            return;
        };
        let (from, to) = if undo {
            (&mut steps.undo, &mut steps.redo)
        } else {
            (&mut steps.redo, &mut steps.undo)
        };
        if let Some(committed) = catalog.find(steps.id)
            && let Some(definition) = from.pop()
            && let Some(current) = self.definition(catalog, steps.id)
        {
            to.push(current.clone());
            self.hold(committed, definition);
            self.refusal = None;
        }
        self.steps = Some(steps);
    }

    /// The configuration `id` was renamed to `name` at `revision` by a
    /// dialog: edits to it keep going from the renamed configuration rather
    /// than becoming edits to a configuration that changed under them.
    pub(crate) fn renamed(&mut self, id: ConfigurationSetId, name: &str, revision: u64) {
        if let Some(draft) = self.draft.as_mut().filter(|draft| draft.id == id) {
            draft.definition.name = name.to_owned();
            draft.base.name = name.to_owned();
            draft.base_revision = revision;
            self.draft_revision += 1;
        }
        if let Some(steps) = self.steps.as_mut().filter(|steps| steps.id == id) {
            steps.base_revision = revision;
            for definition in steps.undo.iter_mut().chain(&mut steps.redo) {
                definition.name = name.to_owned();
            }
        }
    }

    /// Carry the edits over a change the project made to their configuration
    /// since they began, as renaming a cell, a library, a view or an
    /// instance does: each part of the configuration keeps the edit made to
    /// it and takes the project's change where it was not edited. A part
    /// both changed cannot keep both; the edits are then out of date, which
    /// the band says at once (see [`Self::is_out_of_date`]).
    pub(crate) fn follow(&mut self, catalog: &ConfigurationSetCatalog) {
        let Some(draft) = &self.draft else {
            return;
        };
        let Some(committed) = catalog.find(draft.id) else {
            return;
        };
        let revision = committed.revision();
        if revision == draft.base_revision || self.unfollowed == Some(revision) {
            return;
        }
        let current = committed.definition();
        let Some(definition) = carried_over(&draft.base, &draft.definition, current)
            .filter(|definition| check_definition(definition).is_ok())
        else {
            self.unfollowed = Some(revision);
            return;
        };
        let id = draft.id;
        let base = current.clone();
        // The steps follow as the edits do; where one cannot, none is kept.
        let carried = |definitions: &[ConfigurationSetDefinition]| {
            definitions
                .iter()
                .map(|definition| {
                    carried_over(&draft.base, definition, current)
                        .filter(|definition| check_definition(definition).is_ok())
                })
                .collect::<Option<Vec<_>>>()
        };
        self.steps = self
            .steps
            .as_ref()
            .filter(|steps| steps.id == id && steps.base_revision == draft.base_revision)
            .and_then(|steps| {
                Some(DraftSteps {
                    id,
                    base_revision: revision,
                    undo: carried(&steps.undo)?,
                    redo: carried(&steps.redo)?,
                })
            });
        self.set_draft((definition != base).then_some(ConfigurationDraft {
            id,
            base_revision: revision,
            base,
            definition,
        }));
    }

    /// Whether the edits were made to a revision of their configuration
    /// the project has since changed in a way they could not follow, so
    /// Apply cannot commit them.
    pub fn is_out_of_date(&self, catalog: &ConfigurationSetCatalog) -> bool {
        self.draft.as_ref().is_some_and(|draft| {
            catalog
                .find(draft.id)
                .is_some_and(|committed| committed.revision() != draft.base_revision)
        })
    }

    /// Every change to the edits goes through here. A check running for an
    /// Apply or a Use for runs stops: it was of the edits before this one.
    fn set_draft(&mut self, draft: Option<ConfigurationDraft>) {
        self.draft = draft;
        self.draft_revision += 1;
        self.check = None;
    }

    /// Whether an Apply or a Use for runs waits on its check.
    pub fn is_checking(&self) -> bool {
        self.check.is_some()
    }

    /// Drop the edits; the page shows what the project holds again.
    pub(crate) fn revert(&mut self) {
        self.steps = None;
        self.set_draft(None);
        self.refusal = None;
    }

    /// Whether `path`'s children are hidden.
    pub(crate) fn is_collapsed(&self, path: &str) -> bool {
        let key = fold(path);
        (key == "/") == self.toggled.contains(&key)
    }

    pub fn toggle_collapsed(&mut self, path: &str) {
        let key = fold(path);
        if !self.toggled.remove(&key) {
            self.toggled.insert(key);
        }
        self.resolution.visible = None;
    }

    /// The candidate hierarchy for what the page shows: the selection with
    /// its edits applied. It is rebuilt only when the selection, the edits or
    /// the design change, never because a frame was drawn, and a drawing
    /// edit that leaves the hierarchy as it resolved, a part moved or a wire
    /// drawn, keeps it: nothing the page shows moved.
    pub fn resolution(
        &mut self,
        workspace: &ProjectWorkspace,
        libraries: &LibraryManager,
        active_view: &CellViewRef,
        schematic: &SchematicState,
    ) -> Arc<ConfigurationResolution> {
        let catalog: &ConfigurationSetCatalog = &workspace.content.configuration_sets;
        self.follow(catalog);
        let selection = self.selection(catalog);
        let draft = match selection {
            ConfigurationSelection::Configuration(id) => self
                .draft
                .as_ref()
                .filter(|draft| draft.id == id)
                .map(|draft| &draft.definition),
            ConfigurationSelection::Default => None,
        };
        let design = workspace.design_projection_key(libraries, active_view, schematic);
        let library = libraries.catalog().stamp();
        let project_revision = workspace.content.project.revision().get();
        let open = open_views(workspace);
        // Whether the held resolution is of this selection, these edits,
        // these libraries and these open views, and if so whether of this
        // design too.
        let held = self
            .resolution
            .key
            .as_ref()
            .filter(|key| {
                key.selection == selection
                    && key.draft_revision == self.draft_revision
                    && key.library == library
                    && key.project_revision == project_revision
                    && key.open == open
            })
            .map(|key| key.design == design);
        if let (Some(true), Some(value)) = (held, &self.resolution.value) {
            return Arc::clone(value);
        }
        let candidates = self
            .resolution
            .candidates
            .take()
            .unwrap_or_else(|| workspace.candidate_projection_cache());
        let inputs = ResolutionInputs {
            workspace,
            libraries,
            active_view,
            schematic,
            candidates: &candidates,
        };
        let hierarchy = ConfigurationResolution::resolve(&inputs, selection, draft);
        if let (Some(false), Some(value)) = (held, &self.resolution.value)
            && value.hierarchy == hierarchy
        {
            let value = Arc::clone(value);
            self.resolution.candidates = Some(candidates);
            if let Some(key) = &mut self.resolution.key {
                key.design = design;
            }
            return value;
        }
        let value = Arc::new(ConfigurationResolution::build(
            &inputs, hierarchy, selection, draft,
        ));
        self.resolution = ResolutionCache {
            candidates: Some(candidates),
            key: Some(ResolutionKey {
                selection,
                draft_revision: self.draft_revision,
                design,
                library,
                project_revision,
                open,
            }),
            value: Some(Arc::clone(&value)),
            visible: None,
            matching: None,
            builds: self.resolution.builds + 1,
        };
        value
    }

    /// The last resolution built, without rebuilding: what the inspector
    /// reads beside the stage.
    pub(crate) fn last_resolution(&self) -> Option<Arc<ConfigurationResolution>> {
        self.resolution.value.clone()
    }

    /// The tree's rows down to the instances that are open: the design root,
    /// and under each open instance what it places. Kept until the tree or
    /// what is open changes, so a frame pays for the rows it draws, and there
    /// are as many as are open, however many the design expands to.
    pub fn visible_instances(&mut self) -> Arc<[InstanceRow]> {
        if let Some(visible) = &self.resolution.visible {
            return Arc::clone(visible);
        }
        let visible: Arc<[InstanceRow]> = self
            .resolution
            .value
            .as_ref()
            .and_then(|value| value.tree())
            .map(|tree| tree.walk(&|path| !self.is_collapsed(path), &|_| true))
            .unwrap_or_default()
            .into();
        self.resolution.visible = Some(Arc::clone(&visible));
        visible
    }

    /// Every instance `matches` keeps, opened or not, while a filter is set:
    /// a search of the whole design, made once for each filter. Kept until
    /// the tree or the filter changes.
    pub(crate) fn matching_instances(
        &mut self,
        filter: &str,
        matches: &dyn Fn(&InstanceRow) -> bool,
    ) -> Arc<[InstanceRow]> {
        if let Some((kept, rows)) = &self.resolution.matching
            && kept == filter
        {
            return Arc::clone(rows);
        }
        let rows: Arc<[InstanceRow]> = self
            .resolution
            .value
            .as_ref()
            .and_then(|value| value.tree())
            .map(|tree| tree.walk(&|_| true, matches))
            .unwrap_or_default()
            .into();
        self.resolution.matching = Some((filter.to_owned(), Arc::clone(&rows)));
        rows
    }

    /// How many times the candidate hierarchy was built.
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolution_builds(&self) -> u64 {
        self.resolution.builds
    }
}

#[derive(Debug, Clone, Default)]
struct ResolutionCache {
    /// Where the page's candidate projections are remembered, apart from the
    /// project's own.
    candidates: Option<DesignProjectionCache>,
    key: Option<ResolutionKey>,
    value: Option<Arc<ConfigurationResolution>>,
    visible: Option<Arc<[InstanceRow]>>,
    /// The filter the Instances table was last searched with, and what it
    /// found.
    matching: Option<(String, Arc<[InstanceRow]>)>,
    builds: u64,
}

/// Everything the candidate hierarchy depends on. The design key digests the
/// live buffers and the project's authorities, the catalog among them; the
/// library stamp and the project revision cover a design whose authorities
/// cannot be digested, and the tables' view lists, which read the libraries.
/// The open views are the top cells the page offers.
#[derive(Debug, Clone, PartialEq)]
struct ResolutionKey {
    selection: ConfigurationSelection,
    draft_revision: u64,
    design: Option<DesignProjectionKey>,
    library: u64,
    project_revision: u64,
    open: BTreeSet<String>,
}

/// The views open in the workspace, the one in front among them: the
/// top-cell choices the page offers.
fn open_views(workspace: &ProjectWorkspace) -> BTreeSet<String> {
    std::iter::once(workspace.content.active_view.key())
        .chain(workspace.content.schematic_buffers.keys().cloned())
        .collect()
}

/// What the selection, with its edits, resolves every instance to.
#[derive(Debug)]
pub struct ConfigurationResolution {
    /// The resolved hierarchy, or why the candidate cannot resolve one.
    pub(crate) hierarchy: Result<HierarchyResolution, String>,
    /// Every distinct library/cell the expanded design instantiates, in
    /// library/cell order.
    pub(crate) cells: Vec<CellRow>,
    /// Every view name the project's libraries hold.
    pub(crate) view_names: Vec<String>,
    /// What the page draws from the shown definition and the hierarchy,
    /// built with them so a frame only reads it.
    pub(crate) tables: ConfigurationTables,
}

/// The rows, choices and counts the page draws, for the definition it shows
/// (the edits, or what the project holds; none on Default).
#[derive(Debug, Default)]
pub(crate) struct ConfigurationTables {
    /// Whether the shown edits differ from what the project holds.
    pub(crate) dirty: bool,
    /// The top cell picker's choices, the shown top cell first when it is
    /// not one of them, and their labels.
    pub(crate) top_cell_choices: Vec<CellViewRef>,
    pub(crate) top_cell_labels: Vec<String>,
    /// The DUT picker's choices: the top cell itself, `/`, then the
    /// instances it places, the shown DUT first when it is not one of them.
    pub(crate) dut_choices: Vec<String>,
    /// Whether the shown DUT is an instance of the design.
    pub(crate) dut_in_design: bool,
    /// The views the view list can add, and the views the stop list can.
    pub(crate) addable_views: Vec<String>,
    pub(crate) addable_stops: Vec<String>,
    /// The view list a cell without a binding inherits, in the page's words.
    pub(crate) inherited: String,
    /// The views each exact path's own instance binding names, by the
    /// path's fold key: an instance's view to use.
    instance_views: HashMap<String, String>,
    /// The pattern bindings of the shown definition, in its order.
    pub(crate) patterns: Vec<PatternRow>,
    /// Per hierarchy binding: its cell's view-to-use choices, an index into
    /// `view_options`.
    pub(crate) binding_options: Vec<usize>,
    /// Each cell's view-to-use choices: Inherited, then its views.
    pub(crate) view_options: Vec<Vec<String>>,
    /// The Cells table: the design's cells, then the cell bindings that name
    /// none of them.
    pub(crate) cell_rows: Vec<CellTableRow>,
    /// How many cell bindings name no cell of the design.
    pub(crate) bindings_not_in_design: usize,
    /// Instances in the design, unbound ones, and ones bound by fallback.
    pub(crate) total_instances: usize,
    pub(crate) unbound_instances: usize,
    pub(crate) fallback_instances: usize,
}

/// One pattern binding, as the Instances table states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatternRow {
    /// The pattern as written.
    pub(crate) pattern: String,
    /// Its views in the order they are tried, or Inherited.
    pub(crate) views: String,
    /// The one platform it is limited to, if it is.
    pub(crate) only_on: Option<&'static str>,
    pub(crate) key: u64,
}

/// What the page calls the cell `library`/`cell`: a built-in part by its own
/// name, since its cell is the model or subcircuit a deck calls.
pub(crate) fn cell_name<'a>(library: &str, cell: &'a str) -> &'a str {
    crate::state::LibraryCellInstance::part_name_of(library, cell).unwrap_or(cell)
}

/// One row of the Cells table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CellTableRow {
    pub(crate) library: String,
    pub(crate) cell: String,
    /// The key the Cells table finds it by.
    pub(crate) key: u64,
    pub(crate) instances: usize,
    /// The views its instances resolved to, or a dash.
    pub(crate) found: String,
    /// The view its cell binding uses, or Inherited.
    pub(crate) to_use: String,
    /// The cell its cell binding runs in its place, as `library/cell`.
    pub(crate) target: Option<String>,
    pub(crate) in_design: bool,
    /// Its view-to-use choices, an index into `view_options`.
    pub(crate) options: usize,
}

/// One library/cell of the expanded design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CellRow {
    pub(crate) library: String,
    pub(crate) cell: String,
    /// Expanded instances of it.
    pub(crate) instances: usize,
    /// The distinct views its instances resolved to; empty when none did.
    pub(crate) views_found: Vec<String>,
}

/// One instance in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRow {
    /// Canonical instance path; the design root is `/`.
    pub(crate) path: String,
    /// What the tree calls it under its parent: its instance name, or its
    /// whole path when the design does not place its parent.
    pub(crate) name: String,
    /// How far under the root the tree shows it.
    pub(crate) depth: usize,
    /// Index of its grouped binding in the hierarchy's bindings.
    pub(crate) binding: usize,
    /// How many rows sit directly under it.
    pub(crate) children: usize,
}

impl InstanceRow {
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// The resolved hierarchy as the tree the Instances table shows: each
/// occurrence under the one that places it, and each configured path the
/// design does not place under its parent, or under the root when the design
/// does not place that either. Rows are made for what is walked, so the
/// tree costs what is open, not what the design expands to.
pub(crate) struct InstanceTree<'a> {
    hierarchy: &'a HierarchyResolution,
    /// Configured paths the design does not place, once each, in the order
    /// the hierarchy reports them.
    unplaced: Vec<Unplaced>,
}

/// A configured path the design does not place, and where the tree shows it.
struct Unplaced {
    path: InstancePath,
    /// The fold key of the row it shows under.
    parent: String,
    depth: usize,
    binding: usize,
}

impl<'a> InstanceTree<'a> {
    fn new(hierarchy: &'a HierarchyResolution) -> Self {
        let graph = &hierarchy.occurrences;
        let mut unplaced: Vec<Unplaced> = Vec::new();
        for (binding, path) in graph.unplaced() {
            if graph.find(path).is_some()
                || unplaced
                    .iter()
                    .any(|shown| shown.path.fold_key() == path.fold_key())
            {
                continue;
            }
            let placed_parent = path.parent().filter(|parent| graph.find(parent).is_some());
            let (parent, depth) = match (&placed_parent, graph.root()) {
                (Some(parent), _) => (parent.fold_key(), parent.depth() + 1),
                (None, Some(_)) => ("/".to_owned(), 1),
                (None, None) => (String::new(), 0),
            };
            unplaced.push(Unplaced {
                path: path.clone(),
                parent,
                depth,
                binding,
            });
        }
        Self {
            hierarchy,
            unplaced,
        }
    }

    fn unplaced_under<'s>(&'s self, path: &InstancePath) -> impl Iterator<Item = &'s Unplaced> {
        let key = path.fold_key();
        self.unplaced
            .iter()
            .filter(move |shown| shown.parent == key)
    }

    fn placed_row(&self, node: usize, path: &InstancePath) -> InstanceRow {
        let graph = &self.hierarchy.occurrences;
        InstanceRow {
            path: path.to_string(),
            name: path.segments().last().cloned().unwrap_or_default(),
            depth: path.depth(),
            binding: graph.own_row(node).unwrap_or_default(),
            children: graph.placed(node).count() + self.unplaced_under(path).count(),
        }
    }

    fn unplaced_row(shown: &Unplaced) -> InstanceRow {
        InstanceRow {
            path: shown.path.to_string(),
            name: if shown.path.depth() == shown.depth {
                shown.path.segments().last().cloned().unwrap_or_default()
            } else {
                shown.path.to_string()
            },
            depth: shown.depth,
            binding: shown.binding,
            children: 0,
        }
    }

    /// The rows from the root down, each under its parent, entering an
    /// instance only when `open` says so, and keeping the rows `keep` keeps.
    pub(crate) fn walk(
        &self,
        open: &dyn Fn(&str) -> bool,
        keep: &dyn Fn(&InstanceRow) -> bool,
    ) -> Vec<InstanceRow> {
        let graph = &self.hierarchy.occurrences;
        let mut rows = Vec::new();
        let Some(root) = graph.root() else {
            rows.extend(
                self.unplaced
                    .iter()
                    .map(Self::unplaced_row)
                    .filter(|row| keep(row)),
            );
            return rows;
        };
        enum Next<'u> {
            Placed(usize, InstancePath),
            Unplaced(&'u Unplaced),
        }
        let mut stack = vec![Next::Placed(root, InstancePath::root())];
        while let Some(next) = stack.pop() {
            let (node, path) = match next {
                Next::Placed(node, path) => (node, path),
                Next::Unplaced(shown) => {
                    let row = Self::unplaced_row(shown);
                    if keep(&row) {
                        rows.push(row);
                    }
                    continue;
                }
            };
            let row = self.placed_row(node, &path);
            let enter = row.children > 0 && open(&row.path);
            if keep(&row) {
                rows.push(row);
            }
            if !enter {
                continue;
            }
            let mut under = graph
                .placed(node)
                .filter_map(|(name, child)| Some(Next::Placed(child, path.child(name).ok()?)))
                .collect::<Vec<_>>();
            under.extend(self.unplaced_under(&path).map(Next::Unplaced));
            stack.extend(under.into_iter().rev());
        }
        rows
    }

    /// The row for `path`, opened or not.
    pub(crate) fn row_at(&self, path: &str) -> Option<InstanceRow> {
        let parsed = InstancePath::parse(path).ok()?;
        if let Some((node, spelled)) = self.hierarchy.occurrences.find(&parsed) {
            return Some(self.placed_row(node, &spelled));
        }
        self.unplaced
            .iter()
            .find(|shown| shown.path.fold_key() == parsed.fold_key())
            .map(Self::unplaced_row)
    }
}

/// What a resolution reads: the design as it stands, and where candidate
/// projections are remembered.
struct ResolutionInputs<'a> {
    workspace: &'a ProjectWorkspace,
    libraries: &'a LibraryManager,
    active_view: &'a CellViewRef,
    schematic: &'a SchematicState,
    candidates: &'a DesignProjectionCache,
}

impl ConfigurationResolution {
    /// The hierarchy `selection` resolves the design to, with `draft`'s
    /// edits applied.
    fn resolve(
        inputs: &ResolutionInputs<'_>,
        selection: ConfigurationSelection,
        draft: Option<&ConfigurationSetDefinition>,
    ) -> Result<HierarchyResolution, String> {
        let &ResolutionInputs {
            workspace,
            libraries,
            active_view,
            schematic,
            candidates,
        } = inputs;
        let catalog: &ConfigurationSetCatalog = &workspace.content.configuration_sets;
        candidate_catalog(catalog, selection, draft).and_then(|candidate| {
            // The edits resolve against the workspace where it stands, with
            // only the configuration catalog swapped: no copy of the design.
            let projection = if candidate == *catalog {
                workspace.inspect_design_projection(libraries, active_view, schematic)
            } else {
                workspace.inspect_candidate_design_projection(
                    &Stamped::new(candidate),
                    libraries,
                    active_view,
                    schematic,
                    candidates,
                )
            };
            projection
                .map(|projection| projection.hierarchy_resolution().clone())
                .map_err(|error| error.to_string())
        })
    }

    /// What the page shows of `hierarchy`, the one `selection` resolved to.
    fn build(
        inputs: &ResolutionInputs<'_>,
        hierarchy: Result<HierarchyResolution, String>,
        selection: ConfigurationSelection,
        draft: Option<&ConfigurationSetDefinition>,
    ) -> Self {
        let &ResolutionInputs {
            workspace,
            libraries,
            ..
        } = inputs;
        let catalog: &ConfigurationSetCatalog = &workspace.content.configuration_sets;
        let cells = hierarchy.as_ref().map(cell_rows).unwrap_or_default();
        let top_cells = workspace.drawn_cells(libraries);
        let view_names = project_view_names(libraries);
        let shown = match selection {
            ConfigurationSelection::Configuration(id) => {
                draft.or_else(|| catalog.find(id).map(|committed| committed.definition()))
            }
            ConfigurationSelection::Default => None,
        };
        let dirty = match selection {
            ConfigurationSelection::Configuration(id) => draft.is_some_and(|draft| {
                catalog
                    .find(id)
                    .is_some_and(|committed| committed.definition() != draft)
            }),
            ConfigurationSelection::Default => false,
        };
        let tables = ConfigurationTables::build(TableInputs {
            hierarchy: hierarchy.as_ref().ok(),
            cells: &cells,
            top_cells,
            view_names: &view_names,
            libraries,
            definition: shown,
            dirty,
        });
        Self {
            hierarchy,
            cells,
            view_names,
            tables,
        }
    }

    /// The instance tree of the resolved hierarchy.
    pub(crate) fn tree(&self) -> Option<InstanceTree<'_>> {
        self.hierarchy.as_ref().ok().map(InstanceTree::new)
    }

    /// The tree row for `path`, opened or not.
    pub(crate) fn instance(&self, path: &str) -> Option<InstanceRow> {
        self.tree()?.row_at(path)
    }
}

/// What the tables are built from.
struct TableInputs<'a> {
    hierarchy: Option<&'a HierarchyResolution>,
    cells: &'a [CellRow],
    top_cells: Vec<CellViewRef>,
    view_names: &'a [String],
    libraries: &'a LibraryManager,
    definition: Option<&'a ConfigurationSetDefinition>,
    dirty: bool,
}

impl ConfigurationTables {
    fn build(inputs: TableInputs<'_>) -> Self {
        count_scan();
        let TableInputs {
            hierarchy,
            cells,
            top_cells,
            view_names,
            libraries,
            definition,
            dirty,
        } = inputs;
        let tree = hierarchy.map(InstanceTree::new);

        let mut top_cell_choices = top_cells;
        // The root and what it places, whether a row shows them or not.
        let mut dut_choices = tree
            .as_ref()
            .map(|tree| {
                tree.walk(&|path| fold(path) == "/", &|row| {
                    InstancePath::parse(&row.path).is_ok_and(|path| path.depth() <= 1)
                })
            })
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.path)
            .collect::<Vec<_>>();
        let mut dut_in_design = false;
        let mut addable_views = Vec::new();
        let mut addable_stops = Vec::new();
        if let Some(definition) = definition {
            if !top_cell_choices.contains(&definition.root) {
                top_cell_choices.insert(0, definition.root.clone());
            }
            if !dut_choices
                .iter()
                .any(|path| path.eq_ignore_ascii_case(&definition.dut_path))
            {
                dut_choices.insert(0, definition.dut_path.clone());
            }
            dut_in_design = tree
                .as_ref()
                .is_some_and(|tree| tree.row_at(&definition.dut_path).is_some());
            let listed = |list: &[String], name: &str| {
                list.iter().any(|listed| listed.eq_ignore_ascii_case(name))
            };
            addable_views = view_names
                .iter()
                .filter(|name| !listed(&definition.executable_view_policy, name))
                .cloned()
                .collect();
            // Only a view the list searches can stop it.
            addable_stops = definition
                .executable_view_policy
                .iter()
                .filter(|view| !listed(&definition.stop_views, view))
                .cloned()
                .collect();
        }
        let top_cell_labels = top_cell_choices
            .iter()
            .map(CellViewRef::display_path)
            .collect();
        let inherited = definition.map_or_else(
            || {
                let order = default_view_search_order("schematic", false);
                let mut words = vec!["the instance's own view".to_owned()];
                words.extend(order.into_iter().skip(1));
                words.join(", then ")
            },
            |definition| definition.executable_view_policy.join(", then "),
        );

        let instance_views = instance_views(definition);
        let patterns = definition
            .into_iter()
            .flat_map(|definition| &definition.overrides)
            .filter(|binding| is_pattern(binding))
            .map(|binding| PatternRow {
                pattern: binding.instance_path.clone(),
                views: if binding.executable_views.is_empty() {
                    INHERITED.to_owned()
                } else {
                    binding.executable_views.join(", then ")
                },
                only_on: Some(only_on_label(&binding.eligible_platforms))
                    .filter(|only_on| *only_on != ONLY_ON[0]),
                key: pattern_key(&binding.instance_path),
            })
            .collect();

        let mut view_options = Vec::new();
        let mut options_of = HashMap::new();
        let mut options = |library: &str, cell: &str| {
            *options_of
                .entry((library.to_ascii_lowercase(), cell.to_ascii_lowercase()))
                .or_insert_with(|| {
                    let mut choices = vec![INHERITED.to_owned()];
                    choices.extend(cell_view_names(libraries, library, cell));
                    view_options.push(choices);
                    view_options.len() - 1
                })
        };
        let binding_options = hierarchy.map_or_else(Vec::new, |hierarchy| {
            hierarchy
                .bindings
                .iter()
                .map(|binding| options(&binding.reference.library, &binding.reference.cell))
                .collect()
        });

        let mut cell_rows = Vec::with_capacity(cells.len());
        let mut in_design = HashSet::new();
        for row in cells {
            in_design.insert((
                row.library.to_ascii_lowercase(),
                row.cell.to_ascii_lowercase(),
            ));
            // A cell bound to another is searched in that one, so its views
            // are the ones to offer.
            let bound = definition
                .and_then(|definition| cell_binding(definition, &row.library, &row.cell))
                .and_then(|binding| binding.target.as_ref());
            let searched = bound.map_or((row.library.as_str(), row.cell.as_str()), |target| {
                (target.library.as_str(), target.cell.as_str())
            });
            cell_rows.push(CellTableRow {
                library: row.library.clone(),
                cell: row.cell.clone(),
                key: cell_key(&row.library, &row.cell),
                instances: row.instances,
                found: if row.views_found.is_empty() {
                    "\u{2014}".to_owned()
                } else {
                    row.views_found.join(", ")
                },
                to_use: cell_to_use(definition, &row.library, &row.cell),
                target: bound.map(BindingTarget::display_path),
                in_design: true,
                options: options(searched.0, searched.1),
            });
        }
        // The cell bindings that name no cell of the expanded design: kept, as
        // Cadence keeps them, and listed after the cells, but binding nothing.
        let mut bindings_not_in_design = 0;
        for binding in definition
            .into_iter()
            .flat_map(|definition| &definition.cell_bindings)
        {
            if in_design.contains(&(
                binding.library.to_ascii_lowercase(),
                binding.cell.to_ascii_lowercase(),
            )) {
                continue;
            }
            bindings_not_in_design += 1;
            cell_rows.push(CellTableRow {
                library: binding.library.clone(),
                cell: binding.cell.clone(),
                key: cell_key(&binding.library, &binding.cell),
                instances: 0,
                found: "\u{2014}".to_owned(),
                to_use: cell_to_use(definition, &binding.library, &binding.cell),
                target: binding.target.as_ref().map(BindingTarget::display_path),
                in_design: false,
                options: match &binding.target {
                    Some(target) => options(&target.library, &target.cell),
                    None => options(&binding.library, &binding.cell),
                },
            });
        }

        let (total_instances, unbound_instances, fallback_instances) =
            hierarchy.map_or((0, 0, 0), |hierarchy| {
                (
                    hierarchy.total_instances,
                    hierarchy.unresolved_instances(),
                    hierarchy
                        .bindings
                        .iter()
                        .filter(|binding| binding.used_review_fallback)
                        .map(|binding| binding.instance_count)
                        .sum(),
                )
            });
        Self {
            dirty,
            top_cell_choices,
            top_cell_labels,
            dut_choices,
            dut_in_design,
            addable_views,
            addable_stops,
            inherited,
            instance_views,
            patterns,
            binding_options,
            view_options,
            cell_rows,
            bindings_not_in_design,
            total_instances,
            unbound_instances,
            fallback_instances,
        }
    }
}

impl ConfigurationTables {
    /// The key the tables find `row` by, wherever it is shown.
    pub(crate) fn row_key(&self, row: &ConfigurationRow) -> Option<u64> {
        match row {
            ConfigurationRow::Instance(path) => Some(instance_key(path)),
            ConfigurationRow::Pattern(pattern) => Some(pattern_key(pattern)),
            ConfigurationRow::Cell { library, cell } => Some(cell_key(library, cell)),
        }
    }
}

/// A table row's key: what kind of row it is and the name it goes by, read
/// without regard to case, as the configuration reads names.
fn row_key(kind: &str, name: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    kind.hash(&mut hasher);
    name.to_ascii_lowercase().hash(&mut hasher);
    hasher.finish()
}

/// The key the Instances table finds the instance at `path` by.
pub(crate) fn instance_key(path: &str) -> u64 {
    row_key("instance", &fold(path))
}

impl ConfigurationTables {
    /// The views the instance at `path`'s own binding names, in the page's
    /// words, when it names any.
    pub(crate) fn instance_to_use(&self, path: &str) -> Option<&str> {
        self.instance_views.get(&fold(path)).map(String::as_str)
    }
}

fn pattern_key(pattern: &str) -> u64 {
    row_key("pattern", pattern.trim())
}

fn cell_key(library: &str, cell: &str) -> u64 {
    row_key("cell", &format!("{library}/{cell}"))
}

/// The views `library`/`cell`'s own binding uses, or Inherited.
fn cell_to_use(
    definition: Option<&ConfigurationSetDefinition>,
    library: &str,
    cell: &str,
) -> String {
    definition
        .and_then(|definition| cell_binding(definition, library, cell))
        .filter(|binding| !binding.executable_views.is_empty())
        .map_or_else(
            || INHERITED.to_owned(),
            |binding| view_list_label(&binding.executable_views),
        )
}

/// The views each exact path's own instance binding names, by the path's
/// fold key, for the paths whose binding names any: every binding parsed
/// once.
fn instance_views(definition: Option<&ConfigurationSetDefinition>) -> HashMap<String, String> {
    let Some(definition) = definition else {
        return HashMap::new();
    };
    // The first exact binding of a path is its own, as `instance_binding`
    // finds it.
    let mut exact = HashMap::new();
    for binding in &definition.overrides {
        if let Ok(path) = InstancePath::parse(&binding.instance_path) {
            exact.entry(path.fold_key()).or_insert(binding);
        }
    }
    exact
        .into_iter()
        .filter(|(_, binding)| !binding.executable_views.is_empty())
        .map(|(key, binding)| (key, view_list_label(&binding.executable_views)))
        .collect()
}

/// The catalog the page resolves: Default stops using any configuration,
/// and a configuration is used for runs with its edits applied.
fn candidate_catalog(
    catalog: &ConfigurationSetCatalog,
    selection: ConfigurationSelection,
    draft: Option<&ConfigurationSetDefinition>,
) -> Result<ConfigurationSetCatalog, String> {
    let mut candidate = catalog.clone();
    match selection {
        ConfigurationSelection::Default => candidate
            .deactivate()
            .map_err(|error| plain_refusal(&error))?,
        ConfigurationSelection::Configuration(id) => {
            if let Some(definition) = draft
                && let Some(committed) = catalog.find(id)
            {
                match candidate.update(id, committed.revision(), definition.clone()) {
                    Ok(_) | Err(ConfigurationSetError::NoChanges(_)) => {}
                    Err(error) => return Err(plain_refusal(&error)),
                }
            }
            candidate
                .activate(id)
                .map_err(|error| plain_refusal(&error))?;
        }
    }
    Ok(candidate)
}

/// The grouped bindings regrouped by the library/cell the design places,
/// whichever cell a binding runs in its place.
fn cell_rows(hierarchy: &HierarchyResolution) -> Vec<CellRow> {
    let mut cells: std::collections::BTreeMap<(String, String), CellRow> =
        std::collections::BTreeMap::new();
    for binding in &hierarchy.bindings {
        let reference = &binding.reference;
        let placed = binding.placed.as_ref().unwrap_or(reference);
        let row = cells
            .entry((
                placed.library.to_ascii_lowercase(),
                placed.cell.to_ascii_lowercase(),
            ))
            .or_insert_with(|| CellRow {
                library: placed.library.clone(),
                cell: placed.cell.clone(),
                instances: 0,
                views_found: Vec::new(),
            });
        row.instances += binding.instance_count;
        if binding.status.is_resolved()
            && !row
                .views_found
                .iter()
                .any(|view| view.eq_ignore_ascii_case(&reference.view))
        {
            row.views_found.push(reference.view.clone());
        }
    }
    cells.into_values().collect()
}

/// The cell binding for `library`/`cell`, if the definition has one.
pub(crate) fn cell_binding<'a>(
    definition: &'a ConfigurationSetDefinition,
    library: &str,
    cell: &str,
) -> Option<&'a ConfigurationCellBinding> {
    definition.cell_bindings.iter().find(|binding| {
        binding.library.eq_ignore_ascii_case(library) && binding.cell.eq_ignore_ascii_case(cell)
    })
}

/// Apply `change` to the cell binding for `library`/`cell`. A cell with no
/// binding gets one, starting from `inherited`; Remove returns every
/// instance of it to the view list. Platforms belong to instance bindings,
/// so that change leaves a cell binding alone.
pub(crate) fn apply_cell_binding_change(
    definition: &mut ConfigurationSetDefinition,
    library: &str,
    cell: &str,
    inherited: &[String],
    change: BindingChange,
) {
    let position = definition.cell_bindings.iter().position(|binding| {
        binding.library.eq_ignore_ascii_case(library) && binding.cell.eq_ignore_ascii_case(cell)
    });
    let index = match (position, &change) {
        (Some(index), _) => index,
        (None, BindingChange::Views(_) | BindingChange::Stop(_)) => {
            definition.cell_bindings.push(ConfigurationCellBinding {
                library: library.to_owned(),
                cell: cell.to_owned(),
                executable_views: inherited.to_vec(),
                stop_view: None,
                target: None,
            });
            definition.cell_bindings.len() - 1
        }
        (None, _) => return,
    };
    let binding = &mut definition.cell_bindings[index];
    // A binding to another cell that names no views searches with the ones
    // it inherits: an edit starts from those.
    if matches!(change, BindingChange::Views(_) | BindingChange::Stop(_))
        && binding.executable_views.is_empty()
    {
        binding.executable_views = inherited.to_vec();
    }
    match change {
        BindingChange::Views(edit) => {
            edit.apply(&mut binding.executable_views);
            let views = binding.executable_views.clone();
            binding.stop_view = binding
                .stop_view
                .take()
                .filter(|stop| views.iter().any(|view| view.eq_ignore_ascii_case(stop)));
        }
        BindingChange::Stop(stop) => binding.stop_view = stop,
        // Inheriting the views keeps a binding to another cell: its
        // instances then search that cell with the views they inherit.
        BindingChange::Inherit if binding.target.is_some() => {
            binding.executable_views.clear();
            binding.stop_view = None;
        }
        BindingChange::Remove | BindingChange::Inherit => {
            definition.cell_bindings.remove(index);
            return;
        }
        BindingChange::OnlyOn(_) | BindingChange::Path(_) => {}
    }
    // A cell binding holds its views and the cell it binds to: with neither
    // it is none.
    let binding = &definition.cell_bindings[index];
    if binding.executable_views.is_empty() && binding.target.is_none() {
        definition.cell_bindings.remove(index);
    }
}

/// Make `view` the first view every instance of `library`/`cell` tries,
/// keeping the rest of its binding's list behind it, or with `None` stop the
/// cell binding naming views so they inherit the view list again; a binding
/// to another cell stays.
pub fn set_cell_view(
    definition: &mut ConfigurationSetDefinition,
    library: &str,
    cell: &str,
    view: Option<&str>,
) {
    match view {
        None => apply_cell_binding_change(definition, library, cell, &[], BindingChange::Inherit),
        Some(view) => {
            if let Some(binding) = definition.cell_bindings.iter_mut().find(|binding| {
                binding.library.eq_ignore_ascii_case(library)
                    && binding.cell.eq_ignore_ascii_case(cell)
            }) {
                move_to_front(&mut binding.executable_views, view);
            } else {
                definition.cell_bindings.push(ConfigurationCellBinding {
                    library: library.to_owned(),
                    cell: cell.to_owned(),
                    executable_views: vec![view.to_owned()],
                    stop_view: None,
                    target: None,
                });
            }
        }
    }
}

fn fold(path: &str) -> String {
    InstancePath::parse(path).map_or_else(|_| path.to_ascii_lowercase(), |parsed| parsed.fold_key())
}

/// Whether `selection` is what runs use today.
pub(crate) fn used_for_runs(
    catalog: &ConfigurationSetCatalog,
    selection: ConfigurationSelection,
) -> bool {
    match selection {
        ConfigurationSelection::Default => catalog.active_configuration_id().is_none(),
        ConfigurationSelection::Configuration(id) => catalog.active_configuration_id() == Some(id),
    }
}

/// The exact-path instance binding for `path`, if the definition has one.
pub fn instance_binding<'a>(
    definition: &'a ConfigurationSetDefinition,
    path: &str,
) -> Option<&'a ConfigurationSetOverride> {
    count_scan();
    let key = InstancePath::parse(path).ok()?.fold_key();
    definition.overrides.iter().find(|binding| {
        InstancePath::parse(&binding.instance_path).is_ok_and(|exact| exact.fold_key() == key)
    })
}

/// Whether an instance binding names a pattern rather than one instance.
pub(crate) fn is_pattern(binding: &ConfigurationSetOverride) -> bool {
    InstancePath::parse(&binding.instance_path).is_err()
}

/// Make `view` the first view `path`'s own binding tries, keeping the rest
/// of its list behind it, or with `None` stop the binding naming views so
/// `path` inherits them again. A binding's platforms survive either; a new
/// binding runs on every platform.
pub fn set_instance_view(
    definition: &mut ConfigurationSetDefinition,
    path: &str,
    view: Option<&str>,
) {
    let Ok(parsed) = InstancePath::parse(path) else {
        return;
    };
    let key = parsed.fold_key();
    let existing = definition.overrides.iter().position(|binding| {
        InstancePath::parse(&binding.instance_path).is_ok_and(|exact| exact.fold_key() == key)
    });
    match (view, existing) {
        (None, Some(_)) => {
            apply_binding_change(definition, path, &[], BindingChange::Inherit);
        }
        (None, None) => {}
        (Some(view), Some(index)) => {
            move_to_front(&mut definition.overrides[index].executable_views, view);
        }
        (Some(view), None) => definition.overrides.push(ConfigurationSetOverride {
            instance_path: parsed.to_string(),
            executable_views: vec![view.to_owned()],
            stop_view: None,
            eligible_platforms: ConfigurationPlatform::ALL.to_vec(),
            target: None,
        }),
    }
}

/// Put `view` first in `views`, adding it when the list does not hold it.
fn move_to_front(views: &mut Vec<String>, view: &str) {
    views.retain(|listed| !listed.eq_ignore_ascii_case(view));
    views.insert(0, view.to_owned());
}

/// A binding's view list in the page's words: its one view, or every view
/// in the order they are tried.
pub(crate) fn view_list_label(views: &[String]) -> String {
    views.join(", ")
}

/// Apply `change` to the binding stored under `path`. A binding names views
/// only once its view list or stop is edited: a platform set alone leaves the
/// views inherited. Editing the views of a binding that
/// inherits them starts from `inherited`, the list it inherits, so the edit
/// changes only what the reader changed. An instance's own binding that ends
/// up setting nothing is removed.
pub(crate) fn apply_binding_change(
    definition: &mut ConfigurationSetDefinition,
    path: &str,
    inherited: &[String],
    change: BindingChange,
) {
    let exact_key = InstancePath::parse(path).ok().map(|exact| exact.fold_key());
    let position = definition.overrides.iter().position(|binding| {
        binding.instance_path.eq_ignore_ascii_case(path)
            || exact_key.as_ref().is_some_and(|key| {
                InstancePath::parse(&binding.instance_path)
                    .is_ok_and(|exact| &exact.fold_key() == key)
            })
    });
    let index = match (position, &change) {
        (Some(index), _) => index,
        (None, BindingChange::Remove | BindingChange::Path(_) | BindingChange::Inherit) => {
            return;
        }
        (None, _) => {
            definition.overrides.push(ConfigurationSetOverride {
                instance_path: exact_key
                    .as_ref()
                    .and_then(|_| InstancePath::parse(path).ok())
                    .map_or_else(|| path.to_owned(), |exact| exact.to_string()),
                executable_views: Vec::new(),
                stop_view: None,
                eligible_platforms: ConfigurationPlatform::ALL.to_vec(),
                target: None,
            });
            definition.overrides.len() - 1
        }
    };
    let binding = &mut definition.overrides[index];
    if matches!(change, BindingChange::Views(_) | BindingChange::Stop(_))
        && binding.executable_views.is_empty()
    {
        binding.executable_views = inherited.to_vec();
    }
    match change {
        BindingChange::Views(edit) => {
            edit.apply(&mut binding.executable_views);
            let views = binding.executable_views.clone();
            binding.stop_view = binding
                .stop_view
                .take()
                .filter(|stop| views.iter().any(|view| view.eq_ignore_ascii_case(stop)));
        }
        BindingChange::Stop(stop) => binding.stop_view = stop,
        BindingChange::OnlyOn(platforms) => binding.eligible_platforms = platforms,
        BindingChange::Path(pattern) => binding.instance_path = pattern.trim().to_owned(),
        BindingChange::Inherit => {
            binding.executable_views.clear();
            binding.stop_view = None;
        }
        BindingChange::Remove => {
            definition.overrides.remove(index);
            return;
        }
    }
    if exact_key.is_some() && sets_nothing(&definition.overrides[index]) {
        definition.overrides.remove(index);
    }
}

/// Whether a binding names no views, no other cell and no platform
/// restriction: it binds as if it were not there.
fn sets_nothing(binding: &ConfigurationSetOverride) -> bool {
    binding.executable_views.is_empty()
        && binding.target.is_none()
        && ConfigurationPlatform::ALL
            .iter()
            .all(|platform| binding.eligible_platforms.contains(platform))
}

/// The choices for a binding's platform restriction, in the page's words.
pub(crate) const ONLY_ON: [&str; 3] = ["Any platform", "Desktop", "Browser"];

/// The one platform a binding is restricted to, or that it is not.
pub(crate) fn only_on_label(platforms: &[ConfigurationPlatform]) -> &'static str {
    let desktop = platforms.contains(&ConfigurationPlatform::Desktop);
    let browser = platforms.contains(&ConfigurationPlatform::Browser);
    match (desktop, browser) {
        (true, false) => ONLY_ON[1],
        (false, true) => ONLY_ON[2],
        _ => ONLY_ON[0],
    }
}

/// The views an instance inherits when its own binding names none, and the
/// stop that goes with them, in the resolver's order: the most specific other
/// binding that names views, then its cell's binding, then the global list.
/// The stop is that binding's, else the cell binding's.
pub(crate) fn inherited_views(
    definition: &ConfigurationSetDefinition,
    path: &str,
    (library, cell): (&str, &str),
) -> (Vec<String>, Option<String>) {
    count_scan();
    let cell_binding = cell_binding(definition, library, cell);
    let cell_stop = cell_binding.and_then(|binding| binding.stop_view.clone());
    // A cell binding that only binds another cell names no views to inherit.
    let cell_binding = cell_binding.filter(|binding| !binding.executable_views.is_empty());
    let Ok(instance) = InstancePath::parse(path) else {
        return (definition.executable_view_policy.clone(), cell_stop);
    };
    let own = instance.fold_key();
    let governing = definition
        .overrides
        .iter()
        .filter(|binding| !binding.executable_views.is_empty())
        .filter(|binding| {
            !InstancePath::parse(&binding.instance_path).is_ok_and(|exact| exact.fold_key() == own)
        })
        .filter_map(|binding| {
            let pattern = InstancePathPattern::parse(&binding.instance_path).ok()?;
            pattern
                .matches(&instance)
                .then(|| (binding, pattern.specificity()))
        })
        .max_by_key(|(_, specificity)| *specificity)
        .map(|(binding, _)| binding);
    match (governing, cell_binding) {
        (Some(binding), _) => (
            binding.executable_views.clone(),
            binding.stop_view.clone().or(cell_stop),
        ),
        (None, Some(binding)) => (binding.executable_views.clone(), cell_stop),
        (None, None) => (definition.executable_view_policy.clone(), None),
    }
}

/// Every view name the project's libraries hold, once, case-insensitively.
fn project_view_names(libraries: &LibraryManager) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, library) in libraries.libraries_by_key() {
        for cell in library.cells.values() {
            for view in cell.views.values() {
                if !names
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&view.name))
                {
                    names.push(view.name.clone());
                }
            }
        }
    }
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// The views `library`/`cell` holds, by name.
pub(crate) fn cell_view_names(
    libraries: &LibraryManager,
    library: &str,
    cell: &str,
) -> Vec<String> {
    count_scan();
    let mut names = libraries
        .libraries_by_key()
        .filter(|(key, _)| key.eq_ignore_ascii_case(library))
        .flat_map(|(_, found)| found.cells.iter())
        .filter(|(key, _)| key.eq_ignore_ascii_case(cell))
        .flat_map(|(_, found)| found.views.values())
        .filter(|view| view.view_type != ViewType::Symbol)
        .map(|view| view.name.clone())
        .collect::<Vec<_>>();
    names.sort_by_key(|name| name.to_lowercase());
    names
}

/// A refusal from the configuration model, in the page's words: what is
/// wrong and what to do about it.
/// `edited` carried over to `current`: each part as the edits left it where
/// they changed it, and as `current` has it where they did not. `None` when
/// the edits and `current` changed one part two ways.
fn carried_over(
    base: &ConfigurationSetDefinition,
    edited: &ConfigurationSetDefinition,
    current: &ConfigurationSetDefinition,
) -> Option<ConfigurationSetDefinition> {
    fn part<T: PartialEq + Clone>(base: &T, edited: &T, current: &T) -> Option<T> {
        if edited == base {
            Some(current.clone())
        } else if current == base || current == edited {
            Some(edited.clone())
        } else {
            None
        }
    }
    // Every part is named, so a part added to the definition is carried
    // over too, or the build says it is not.
    let ConfigurationSetDefinition {
        name,
        root,
        dut_path,
        executable_view_policy,
        stop_views,
        unresolved_policy,
        black_box_policy,
        overrides,
        cell_bindings,
        model_profile,
        owner,
    } = base;
    Some(ConfigurationSetDefinition {
        name: part(name, &edited.name, &current.name)?,
        root: part(root, &edited.root, &current.root)?,
        dut_path: part(dut_path, &edited.dut_path, &current.dut_path)?,
        executable_view_policy: part(
            executable_view_policy,
            &edited.executable_view_policy,
            &current.executable_view_policy,
        )?,
        stop_views: part(stop_views, &edited.stop_views, &current.stop_views)?,
        unresolved_policy: part(
            unresolved_policy,
            &edited.unresolved_policy,
            &current.unresolved_policy,
        )?,
        black_box_policy: part(
            black_box_policy,
            &edited.black_box_policy,
            &current.black_box_policy,
        )?,
        overrides: part(overrides, &edited.overrides, &current.overrides)?,
        cell_bindings: part(cell_bindings, &edited.cell_bindings, &current.cell_bindings)?,
        model_profile: part(model_profile, &edited.model_profile, &current.model_profile)?,
        owner: part(owner, &edited.owner, &current.owner)?,
    })
}

pub(crate) fn plain_refusal(error: &ConfigurationSetError) -> String {
    fn field(field: &str) -> &'static str {
        match field {
            "configuration.name" => "Name",
            "configuration.dut-path" => "DUT instance",
            "configuration.executable-view-policy" => "View list",
            "configuration.stop-views" => "Stop list",
            "configuration.override.path" => "An instance binding's path",
            "configuration.override.executable-views" => "An instance binding's view list",
            "configuration.override.stop-view" => "An instance binding's stop view",
            "configuration.cell-binding.library" => "A cell binding's library",
            "configuration.cell-binding.cell" => "A cell binding's cell",
            "configuration.cell-binding.executable-views" => "A cell binding's view list",
            "configuration.cell-binding.stop-view" => "A cell binding's stop view",
            "configuration.binding-target.library" => "The library bound to",
            "configuration.binding-target.cell" => "The cell bound to",
            _ => "A field",
        }
    }
    match error {
        ConfigurationSetError::RevisionConflict { .. } => {
            "It changed while you were editing. Revert, then make your edits again.".to_owned()
        }
        ConfigurationSetError::DuplicateName(name) => {
            format!("Another configuration is named {name}. Pick another name.")
        }
        ConfigurationSetError::InvalidText { field: name } => format!(
            "{} must not be empty, or start or end with a space.",
            field(name)
        ),
        ConfigurationSetError::InvalidInstancePath {
            field: name, path, ..
        }
        | ConfigurationSetError::InvalidHierarchyPattern {
            field: name,
            pattern: path,
            ..
        } => format!("{} {path} is not an instance path.", field(name)),
        ConfigurationSetError::EngineSpelledInstancePath {
            field: name,
            path,
            display,
        } => format!(
            "{} {path} is the netlist spelling; write {display}.",
            field(name)
        ),
        ConfigurationSetError::EmptyViewList { field: name } => {
            format!("{} is empty. Add at least one view.", field(name))
        }
        ConfigurationSetError::InvalidViewName {
            field: name,
            view,
            reason,
        } => format!("{}: {view} is not a view name ({reason}).", field(name)),
        ConfigurationSetError::DuplicateView { field: name, view } => {
            format!("{} names {view} twice. Remove one.", field(name))
        }
        ConfigurationSetError::StopViewOutsidePolicy { field: name, view } => format!(
            "{}: {view} is not in its view list. Add it to the view list or remove the stop.",
            field(name)
        ),
        ConfigurationSetError::DuplicateOverridePath(path) => {
            format!("{path} is bound twice. Remove one binding.")
        }
        ConfigurationSetError::AmbiguousOverridePatterns { left, right } => format!(
            "Pattern bindings {left} and {right} match the same instances equally. Make one more specific."
        ),
        ConfigurationSetError::NoEligiblePlatforms(path) => {
            format!(
                "{path} is allowed on no platform. Set Only on to Any platform, Desktop or Browser."
            )
        }
        ConfigurationSetError::PatternBindingTarget(pattern) => format!(
            "{pattern} names instances of many cells, so it cannot bind them to one cell. Bind each instance, or the cell."
        ),
        ConfigurationSetError::DuplicateCellBinding { library, cell } => {
            format!("{library}/{cell} has two cell bindings. Remove one.")
        }
        ConfigurationSetError::InvalidCellBindingName {
            field: name,
            name: value,
            reason,
        } => format!("{}: {value} is not a name ({reason}).", field(name)),
        ConfigurationSetError::ActiveConfigurationRemoval(_) => {
            "Runs use this configuration. Use another one (or Default) for runs, then delete it."
                .to_owned()
        }
        other => other.to_string(),
    }
}

mod binding_target;
pub(crate) use binding_target::{
    TargetChoice, bound_target, placed_cells, placed_pins, rows_label, target_choices, target_fit,
    view_pins,
};

#[cfg(test)]
mod tests;
