//! The design a simulation plan runs: the cell it simulates, and the
//! project's configurations as the plan names them.
//!
//! A plan simulates the project's top cell unless it names another, and
//! follows the configuration the project marks "Used for runs" unless it
//! names one of its own. Every run-side reader asks here, so the root a
//! run checks, the hierarchy it elaborates, the deck it netlists and the
//! configuration it records are the plan's, and the project's top cell and
//! mark are left where the Project pages put them.

use std::cell::RefCell;
use std::ops::Deref;

use rspice_design::configuration_set::{ConfigurationSetCatalog, ConfigurationSetId};
use rspice_design::projection::ProjectionSource;
use rspice_design::stamped::Stamped;
use rspice_simulation_contract::design_configuration::PlanDesign;

use super::*;

/// Why the design a plan runs cannot be netlisted, known before anything is
/// prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRootRefusal {
    /// The project no longer holds the design's drawing.
    Gone { cell: String },
    /// The design's drawing has no parts.
    NoParts { cell: String },
}

impl PlanRootRefusal {
    /// The cell the plan runs.
    #[must_use]
    pub fn cell(&self) -> &str {
        match self {
            Self::Gone { cell } | Self::NoParts { cell } => cell,
        }
    }

    /// The sentence Run refuses the plan with.
    #[must_use]
    pub fn run_sentence(&self) -> String {
        match self {
            Self::Gone { cell } => format!(
                "This test simulates '{cell}', which is no longer in the project. Choose the \
                 cell it simulates again."
            ),
            Self::NoParts { cell } => {
                format!("'{cell}' has no parts yet; place one before running.")
            }
        }
    }
}

/// The configuration catalog a plan's runs elaborate under.
#[derive(Debug)]
pub enum PlanConfigurationSets<'a> {
    /// The project's own, as it stands.
    Project(&'a Stamped<ConfigurationSetCatalog>),
    /// A copy with the plan's configuration marked for runs.
    Plan(Stamped<ConfigurationSetCatalog>),
}

impl Deref for PlanConfigurationSets<'_> {
    type Target = Stamped<ConfigurationSetCatalog>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Project(catalog) => catalog,
            Self::Plan(catalog) => catalog,
        }
    }
}

/// The stamp of the project's catalog, the configuration marked in it, and the
/// view made of the two.
type KeptView = (
    u64,
    Option<ConfigurationSetId>,
    Stamped<ConfigurationSetCatalog>,
);

/// The plan's view of the catalog, kept under one stamp for as long as the
/// project's catalog and the configuration marked in it stand, so the
/// projections and checks keyed on it are reused rather than redone every
/// frame.
#[derive(Debug, Clone, Default)]
pub(super) struct PlanConfigurationMemo(RefCell<Option<KeptView>>);

impl ProjectWorkspace {
    /// The catalog a plan naming `design` runs under, or why it cannot run.
    pub fn plan_configuration_sets(
        &self,
        design: PlanDesign<'_>,
    ) -> Result<PlanConfigurationSets<'_>, PlanConfigurationError> {
        let configuration = self.content.plan_configuration(design)?;
        let stamp = self.content.configuration_sets.stamp();
        if let Some((memo_stamp, memo_configuration, catalog)) =
            &*self.session.plan_configuration.0.borrow()
            && *memo_stamp == stamp
            && *memo_configuration == configuration
        {
            return Ok(PlanConfigurationSets::Plan(catalog.clone()));
        }
        let Some(candidate) = self.content.configuration_sets_with(configuration)? else {
            return Ok(PlanConfigurationSets::Project(
                &self.content.configuration_sets,
            ));
        };
        let candidate = Stamped::from(candidate);
        *self.session.plan_configuration.0.borrow_mut() =
            Some((stamp, configuration, candidate.clone()));
        Ok(PlanConfigurationSets::Plan(candidate))
    }

    /// The root a plan naming `design` runs: the cell it names, else its
    /// configuration's root, the project's top cell under the built-in
    /// default. A plan whose configuration cannot be run is refused where it
    /// would run; until then it is described by the cell it names, or the
    /// project's own root.
    pub fn plan_simulation_root(&self, design: PlanDesign<'_>) -> CellViewRef {
        if let Some(cell) = design.cell {
            return cell.clone();
        }
        self.plan_configuration_sets(design).map_or_else(
            |_| self.content.simulation_root_reference(),
            |catalog| self.content.plan_root_under(design, &catalog),
        )
    }

    /// Every cell view the project has a drawing of, in the order of their
    /// keys: what a test can simulate and a configuration can start from.
    /// Looked up from the drawings the project holds, which are few beside
    /// the cells of its libraries, so a page can ask on every frame.
    pub fn drawn_cells(&self, libraries: &LibraryManager) -> Vec<CellViewRef> {
        let catalog = libraries.catalog();
        let drawn = |reference: &CellViewRef| {
            catalog
                .get_library(&reference.library)
                .and_then(|library| library.get_cell(&reference.cell))
                .and_then(|cell| cell.get_view(&reference.view))
                .is_some_and(|view| {
                    matches!(view.view_type, ViewType::Schematic | ViewType::Testbench)
                })
        };
        let mut cells = self
            .content
            .schematic_buffers
            .keys()
            .filter_map(|key| CellViewRef::from_key(key))
            .chain([self.content.active_view.clone()])
            .filter(drawn)
            .collect::<Vec<_>>();
        cells.sort_by_cached_key(|cell| cell.key().to_lowercase());
        cells.dedup_by(|a, b| a.key().eq_ignore_ascii_case(&b.key()));
        cells
    }

    /// Whether a plan naming `design` runs exactly the design the project
    /// itself is read as: its top cell, under its mark for runs.
    pub(crate) fn runs_the_projects_design(&self, design: PlanDesign<'_>) -> bool {
        matches!(
            self.plan_configuration_sets(design),
            Ok(PlanConfigurationSets::Project(_))
        ) && design.cell.is_none_or(|cell| {
            cell.key()
                .eq_ignore_ascii_case(&self.content.simulation_root_reference().key())
        })
    }

    /// Why the design a plan naming `design` runs cannot be netlisted: the
    /// project no longer holds it, or its drawing has no parts. `None` when
    /// it has parts. Run, the Netlist page and Export ask this of the plan's
    /// root, never of the drawing open in Design, which `active_schematic`
    /// is.
    pub fn plan_root_refusal(
        &self,
        design: PlanDesign<'_>,
        active_schematic: &SchematicState,
    ) -> Option<PlanRootRefusal> {
        let root = self.plan_simulation_root(design);
        match self.schematic_of_root(&root, &self.content.active_view, active_schematic) {
            None => Some(PlanRootRefusal::Gone { cell: root.cell }),
            Some(schematic) if schematic.document().components.is_empty() => {
                Some(PlanRootRefusal::NoParts { cell: root.cell })
            }
            Some(_) => None,
        }
    }

    /// The projection of the design a plan naming `design` runs, resolved
    /// or not, for a reader that states what does not resolve.
    pub fn plan_inspect_design_projection(
        &self,
        design: PlanDesign<'_>,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Result<std::sync::Arc<DesignProjection>, ConfigurationExecutionPlanError> {
        if self.runs_the_projects_design(design) {
            return self.inspect_design_projection(libraries, active_reference, active_schematic);
        }
        let catalog = self.plan_configuration_sets(design).map_err(|error| {
            ConfigurationExecutionPlanError::PlanConfiguration(error.to_string())
        })?;
        let root = self.content.plan_root_under(design, &catalog);
        // Known before every drawing is read for it.
        if !self.holds_schematic(&root, active_reference) {
            return Err(ConfigurationExecutionPlanError::MissingRoot(
                root.display_path(),
            ));
        }
        self.candidate_context(&catalog, root, self.plan_cache(&catalog))
            .inspect_design_projection(libraries.catalog(), active_reference, active_schematic)
    }

    /// What identifies the projection
    /// [`Self::plan_inspect_design_projection`] gives, for what is derived
    /// from it: `None` where the plan's configuration cannot be run or the
    /// design has no key.
    pub fn plan_design_projection_key(
        &self,
        design: PlanDesign<'_>,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Option<DesignProjectionKey> {
        if self.runs_the_projects_design(design) {
            return self.design_projection_key(libraries, active_reference, active_schematic);
        }
        let catalog = self.plan_configuration_sets(design).ok()?;
        let root = self.content.plan_root_under(design, &catalog);
        self.candidate_context(&catalog, root, self.plan_cache(&catalog))
            .design_projection_key(libraries.catalog(), active_reference, active_schematic)
    }

    /// Where the projections made under a plan's `catalog` are kept: with
    /// the project's own, whose drawings they share, under its own catalog.
    fn plan_cache(&self, catalog: &PlanConfigurationSets<'_>) -> &DesignProjectionCache {
        match catalog {
            PlanConfigurationSets::Project(_) => &self.session.design_projection_cache,
            PlanConfigurationSets::Plan(_) => &self.session.plan_projection_cache,
        }
    }

    /// Whether the project has a drawing of `root`: the one in front, or one
    /// it keeps.
    fn holds_schematic(&self, root: &CellViewRef, active_reference: &CellViewRef) -> bool {
        let key = root.key();
        active_reference.key().eq_ignore_ascii_case(&key)
            || self
                .content
                .schematic_buffers
                .keys()
                .any(|held| held.eq_ignore_ascii_case(&key))
    }

    /// The executable projection of the design a plan naming `design` runs.
    pub fn plan_execution_projection(
        &self,
        design: PlanDesign<'_>,
        libraries: &LibraryManager,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Result<ConfigurationExecutionProjection, ConfigurationExecutionPlanError> {
        self.plan_inspect_design_projection(design, libraries, active_reference, active_schematic)?
            .into_execution()
    }
}

/// Whether the configuration a run recorded still stands as it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedConfigurationStanding {
    /// The project holds it at the revision the run elaborated, or the run
    /// used the built-in default, which never changes.
    AsRun,
    /// The project holds it at another revision.
    Changed,
    /// The project no longer holds it.
    Deleted,
}

/// How the configuration a run recorded stands in `catalog` now.
pub fn recorded_configuration_standing(
    catalog: &ConfigurationSetCatalog,
    recorded: &rspice_results::run_receipt::RunConfiguration,
) -> RecordedConfigurationStanding {
    let Some(id) = recorded.id else {
        return RecordedConfigurationStanding::AsRun;
    };
    match catalog.find(id) {
        None => RecordedConfigurationStanding::Deleted,
        Some(configuration) if configuration.revision() != recorded.revision => {
            RecordedConfigurationStanding::Changed
        }
        Some(_) => RecordedConfigurationStanding::AsRun,
    }
}

/// How the configuration a run recorded reads now: its name when it ran, and
/// whether the project has changed or deleted it since, so a result from a
/// configuration that moved never passes for one from the current design.
pub fn recorded_configuration_words(
    catalog: &ConfigurationSetCatalog,
    recorded: &rspice_results::run_receipt::RunConfiguration,
) -> String {
    match recorded_configuration_standing(catalog, recorded) {
        RecordedConfigurationStanding::AsRun => recorded.name.clone(),
        RecordedConfigurationStanding::Changed => format!("{} (changed)", recorded.name),
        RecordedConfigurationStanding::Deleted => format!("{} (deleted)", recorded.name),
    }
}
