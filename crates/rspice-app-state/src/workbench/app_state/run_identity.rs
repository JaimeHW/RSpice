//! What a run would execute, named so evidence about it can expire.
//!
//! Preflight retains an immutable report and later queues it without
//! recomputing. That is only sound if the report can say *which* design and
//! *which* plan it was taken against, and notice when either has moved. These
//! derivations produce that identity.
//!
//! The closure matters as much as the root: a hierarchical design changes when
//! any schematic it instantiates changes, so the topology revision is a set of
//! per-reference versions rather than one number. The active editor tab
//! contributes only when it *is* the configured root — another open schematic
//! can never expire or validate evidence for the design being run.
//!
//! This is derived state, not presentation, so it lives with the session data
//! rather than with the dialog that displays a report. Four modules ask the
//! question; none of them should have to name the dialog to get an answer.

use std::collections::BTreeMap;

use rspice_design::schematic::document::SchematicDocument;
use rspice_project::registry::SchematicDocumentContent;
use rspice_simulation_contract::design_configuration::PlanDesign;
use rspice_simulation_contract::options::SimulationOptions;
use sha2::{Digest, Sha256};

use crate::product::{ContentDigest, ObjectRevision, SimulationPlanId};
use crate::state::ComponentType;
use crate::workbench::app_state::model::Model;

/// What the runs of one test solve: its design, and the setup they solve it
/// under.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SolvedTest<'a> {
    /// The test's plan, as it stands; `None` where the project has none.
    pub(crate) plan: Option<(SimulationPlanId, ObjectRevision)>,
    pub(crate) design: PlanDesign<'a>,
    pub(crate) temperature_celsius: f64,
    options: &'a SimulationOptions,
}

impl SolvedTest<'_> {
    /// The `.OPTIONS` card the test's runs are solved under.
    pub(crate) fn options_block(&self) -> String {
        self.options.to_spice_options(self.temperature_celsius)
    }
}

impl Model {
    /// What the runs of the test `test` solve, open or not, or of the open
    /// test where a run names none. `None` once the test has been deleted.
    pub(crate) fn solved_test(&self, test: Option<SimulationPlanId>) -> Option<SolvedTest<'_>> {
        let open = self.active_plan_revision();
        if test.is_none() || test == open.map(|(id, _)| id) {
            return Some(SolvedTest {
                plan: open,
                design: self.sim_setup.design(),
                temperature_celsius: self.sim_setup.reference_pvt.temperature_celsius,
                options: &self.sim_setup.options,
            });
        }
        self.sim_setup
            .inactive_plans
            .iter()
            .find(|plan| Some(plan.id()) == test)
            .map(|plan| SolvedTest {
                plan: Some((plan.id(), plan.revision())),
                design: plan.design(),
                temperature_celsius: plan.reference_pvt().temperature_celsius,
                options: plan.options(),
            })
    }

    /// The root the active plan runs: the cell it simulates.
    pub fn plan_root_reference(&self) -> crate::state::CellViewRef {
        self.workspace.plan_simulation_root(self.sim_setup.design())
    }

    /// The design `subject` is simulated in, where a plan simulates it as
    /// its own: the active plan's first, then each other plan that names it.
    pub(crate) fn design_simulating(
        &self,
        subject: &crate::state::CellViewRef,
    ) -> Option<PlanDesign<'_>> {
        let key = subject.key();
        let is_subject = |cell: &crate::state::CellViewRef| cell.key().eq_ignore_ascii_case(&key);
        if is_subject(&self.plan_root_reference()) {
            return Some(self.sim_setup.design());
        }
        self.sim_setup
            .designs()
            .find(|design| design.cell.is_some_and(is_subject))
    }

    /// Every cell the plans simulate and the project's own top cell, each
    /// once: the drawings that are designs of their own.
    pub fn simulated_cells(&self) -> Vec<crate::state::CellViewRef> {
        let mut cells = vec![self.workspace.content.simulation_root_reference()];
        for design in self.sim_setup.designs() {
            let root = self.workspace.plan_simulation_root(design);
            if !cells
                .iter()
                .any(|cell| cell.key().eq_ignore_ascii_case(&root.key()))
            {
                cells.push(root);
            }
        }
        cells
    }

    /// The top drawing of the design the active plan runs, as the editor
    /// holds it now; the open one where the project has no such drawing.
    pub fn testbench(&self) -> &SchematicDocument {
        self.drawing(&self.plan_root_reference())
            .map_or(self.schematic.document(), |drawing| drawing.document)
    }

    /// The file the design the active plan runs is kept in: the project's,
    /// or, in a project not saved yet, the one its top sheet was opened
    /// from. A run reads the files its test names from beside it and writes
    /// its own there. `None` for a design not saved yet.
    pub fn design_file(&self) -> Option<&std::path::Path> {
        let content = &self.workspace.content;
        let sheet = self
            .workspace
            .schematic_of_root(
                &self.plan_root_reference(),
                &content.active_view,
                &self.schematic,
            )
            .and_then(|sheet| sheet.session)
            .and_then(|session| session.current_file.as_deref());
        content.project.design_file(sheet)
    }

    /// Why the design the active plan runs cannot be netlisted, as Run
    /// checks before it prepares anything; `None` when its drawing has
    /// parts.
    pub fn plan_root_refusal(&self) -> Option<crate::state::workspace::PlanRootRefusal> {
        self.workspace
            .plan_root_refusal(self.sim_setup.design(), &self.schematic)
    }

    /// The executable projection of the design the active plan runs, under
    /// the configuration it names.
    pub fn plan_execution_projection(
        &self,
    ) -> Result<
        crate::state::workspace::ConfigurationExecutionProjection,
        crate::state::workspace::ConfigurationExecutionPlanError,
    > {
        self.blame_unread_library(self.plan_inspect_design_projection())
    }

    /// [`Self::plan_execution_projection`], resolved or not, for a reader
    /// that states what does not resolve.
    pub fn plan_inspect_design_projection(
        &self,
    ) -> Result<
        std::sync::Arc<crate::state::workspace::DesignProjection>,
        crate::state::workspace::ConfigurationExecutionPlanError,
    > {
        self.inspect_projection_of(self.sim_setup.design())
    }

    /// `design` projected, resolved or not.
    fn inspect_projection_of(
        &self,
        design: PlanDesign<'_>,
    ) -> Result<
        std::sync::Arc<crate::state::workspace::DesignProjection>,
        crate::state::workspace::ConfigurationExecutionPlanError,
    > {
        self.workspace.plan_inspect_design_projection(
            design,
            &self.library_manager,
            &self.workspace.content.active_view,
            &self.schematic,
        )
    }

    /// What identifies the design the active plan runs, as
    /// [`Self::plan_inspect_design_projection`] projects it.
    pub fn plan_design_projection_key(
        &self,
    ) -> Option<crate::state::workspace::DesignProjectionKey> {
        self.projection_key_of(self.sim_setup.design())
    }

    /// What identifies `design`, as a test that runs it projects it.
    pub(crate) fn projection_key_of(
        &self,
        design: PlanDesign<'_>,
    ) -> Option<crate::state::workspace::DesignProjectionKey> {
        self.workspace.plan_design_projection_key(
            design,
            &self.library_manager,
            &self.workspace.content.active_view,
            &self.schematic,
        )
    }

    /// Plan identity and revision of the active analysis plan, if one is
    /// configured. `None` means there is nothing to expire against.
    pub fn active_plan_revision(
        &self,
    ) -> Option<(
        crate::product::SimulationPlanId,
        crate::product::ObjectRevision,
    )> {
        self.sim_setup
            .analysis_plan
            .as_ref()
            .map(|plan| (plan.id(), plan.revision()))
    }

    /// Stable identity and revision of the configured execution root, with the
    /// per-reference topology versions of everything it instantiates.
    pub fn configured_topology_revision(&self) -> (String, u64, Vec<(String, u64)>) {
        let root = self.plan_root_reference();
        let closure = self.configured_closure(self.sim_setup.design(), |_, topology_version| {
            topology_version
        });
        let root_key = root.key();
        let revision = closure
            .get(&root_key.to_ascii_lowercase())
            .copied()
            .or_else(|| {
                self.workspace
                    .schematic_of_root(&root, &self.workspace.content.active_view, &self.schematic)
                    .map(|source| source.design.topology_version())
            })
            .unwrap_or(0);
        (root_key, revision, closure.into_iter().collect())
    }

    /// The content of everything `design` is made of, as a run of it would
    /// execute it.
    ///
    /// The topology revision deliberately ignores property edits, and a value
    /// edit is how a run that will not converge is most often repaired. What a
    /// run reported is about the content it solved, so that is what its
    /// evidence expires on.
    pub(crate) fn configured_design_content(
        &self,
        design: PlanDesign<'_>,
    ) -> Result<Vec<(String, ContentDigest)>, String> {
        self.configured_closure(design, |document, _| {
            let encoded = serde_json::to_vec(&SchematicDocumentContent::from(document))
                .map_err(|error| format!("could not encode the configured design: {error}"))?;
            Ok::<_, String>(ContentDigest::from_bytes(Sha256::digest(encoded).into()))
        })
        .into_iter()
        .map(|(reference, digest)| Ok((reference, digest?)))
        .collect()
    }

    /// Every cell view the root of `design` instantiates, each measured by
    /// `measure` from its document and its topology version.
    fn configured_closure<T>(
        &self,
        design: PlanDesign<'_>,
        measure: impl Fn(&SchematicDocument, u64) -> T,
    ) -> BTreeMap<String, T> {
        let root = self.workspace.plan_simulation_root(design);
        let projection = self.blame_unread_library(self.inspect_projection_of(design));
        let mut closure = BTreeMap::new();
        if let Ok(projection) = &projection {
            // Two independent things put a cell view in this closure, and
            // neither implies the other. The design *references* it, which is
            // what the walk below follows — a reference the resolution could
            // not bind still names content a user edits, and dropping it lets
            // a stale report read as current. A resolution *bound* it, which
            // the seeds carry — a configuration can select a view no placed
            // instance names, and that view's content expires the report too.
            let mut references = std::collections::BTreeSet::new();
            let mut pending = vec![root.key().to_ascii_lowercase()];
            pending.extend(
                projection
                    .plan()
                    .distinct_bindings()
                    .map(|binding| binding.resolved_reference().key().to_ascii_lowercase()),
            );
            while let Some(reference) = pending.pop() {
                if !references.insert(reference.clone()) {
                    continue;
                }
                let Some((_, schematic)) = projection
                    .schematic_buffers()
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(&reference))
                else {
                    continue;
                };
                pending.extend(
                    schematic
                        .document()
                        .components
                        .iter()
                        .filter_map(|component| {
                            (component.kind == ComponentType::CellInstance)
                                .then_some(component.library_cell.as_ref())
                                .flatten()
                                .filter(|binding| {
                                    binding.source_path.is_none()
                                        && !binding.is_executable_builtin()
                                })
                                .map(|binding| {
                                    format!(
                                        "{}/{}/schematic",
                                        binding.library.to_ascii_lowercase(),
                                        binding.cell.to_ascii_lowercase()
                                    )
                                })
                        }),
                );
            }
            for reference in references {
                if let Some((_, schematic)) = projection
                    .schematic_buffers()
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(&reference))
                {
                    let measured = measure(schematic.document(), schematic.topology_version());
                    closure.insert(reference, measured);
                }
            }
        } else {
            closure.extend(self.workspace.content.schematic_buffers.iter().map(
                |(key, schematic)| {
                    let measured = measure(schematic.document(), schematic.topology_version());
                    (key.to_ascii_lowercase(), measured)
                },
            ));
            let active = self.schematic.editor_ref().design;
            closure.insert(
                self.workspace
                    .content
                    .active_view
                    .key()
                    .to_ascii_lowercase(),
                measure(active.document(), active.topology_version()),
            );
        }
        closure
    }
}
