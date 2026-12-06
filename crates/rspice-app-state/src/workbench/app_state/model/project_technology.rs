//! What the project's technology binding resolves to.
//!
//! # Proving the contract is done on change, not on a frame
//!
//! The proof hashes every retained byte of the attached model library, so a
//! surface that shows the verdict reads [`Model::project_technology_verdict`],
//! which proves it again only when the project's binding, the model libraries
//! or the validated PDK packages have changed since the last proof. Saving and running prove it
//! afresh through [`Model::validate_project_technology_contract`].

use std::cell::RefCell;
use std::sync::Arc;

use crate::product::{ContentDigest, ObjectRevision};
use crate::state::ProjectTechnologyBinding;
use crate::state::pdk_config::ValidatedPdkTechnologyPackage;

use super::Model;

/// The project's technology contract as last proven, kept beside what it was
/// proven against. Runtime only, and a clone shares the proof: a clone is the
/// same content, so the same verdict.
#[derive(Debug, Clone, Default)]
pub struct ProjectTechnologyVerdict(RefCell<Option<Arc<ProvenContract>>>);

#[derive(Debug)]
struct ProvenContract {
    project_id: crate::product::ProjectId,
    project_revision: ObjectRevision,
    binding: Option<ProjectTechnologyBinding>,
    model_library_stamp: [u64; 3],
    packages: Vec<(ContentDigest, ContentDigest)>,
    verdict: Result<(), String>,
}

impl ProvenContract {
    fn of(model: &Model, verdict: Result<(), String>) -> Self {
        let project = &model.workspace.content.project;
        Self {
            project_id: project.id(),
            project_revision: project.revision(),
            binding: project.technology_binding().cloned(),
            model_library_stamp: model.model_library_manager.content_stamp(),
            packages: package_identities(model).collect(),
            verdict,
        }
    }

    /// Whether every input the proof read still stands as it was proven.
    fn stands(&self, model: &Model) -> bool {
        let project = &model.workspace.content.project;
        self.project_id == project.id()
            && self.project_revision == project.revision()
            && self.model_library_stamp == model.model_library_manager.content_stamp()
            && self.binding.as_ref() == project.technology_binding()
            && package_identities(model).eq(self.packages.iter().copied())
    }
}

/// Each validated PDK package by the digests that name its exact content.
fn package_identities(model: &Model) -> impl Iterator<Item = (ContentDigest, ContentDigest)> + '_ {
    model
        .pdk_config
        .technology_registry
        .validated_packages()
        .iter()
        .map(|package| (package.manifest_digest(), package.archive_digest()))
}

impl Model {
    /// [`Self::validate_project_technology_contract`] as last proven, proven
    /// again only when one of its inputs has changed since. What a surface
    /// paints reads this; what saves or runs proves the contract afresh.
    pub fn project_technology_verdict(&self) -> Result<(), String> {
        if let Some(proven) = self.technology_verdict.0.borrow().as_ref()
            && proven.stands(self)
        {
            return proven.verdict.clone();
        }
        let verdict = self.validate_project_technology_contract();
        *self.technology_verdict.0.borrow_mut() =
            Some(Arc::new(ProvenContract::of(self, verdict.clone())));
        verdict
    }

    /// The reference-process cards a run of the active plan reads: the
    /// libraries the plan binds, joined by the PDK package while the
    /// project's technology is in effect. A technology failing its own
    /// contract has its own finding, so that failure answers nothing here.
    pub fn run_reference_model_cards(&self) -> Result<Vec<String>, String> {
        let technology = self.technology_inputs();
        let sealed = if !technology.project_technology_in_effect() {
            self.model_library_manager
                .seal_execution_sources_for_plan(&self.sim_setup.model_bindings)?
        } else if technology.validate_project_technology_contract().is_ok() {
            technology.seal_project_execution_model_sources()?
        } else {
            return Ok(Vec::new());
        };
        sealed.reference_process_model_cards(self.sim_setup.reference_pvt.process)
    }

    /// What a project pinned to `binding` is told when this computer does
    /// not have its technology installed, in the one sentence the
    /// recovered-work question, the Overview and the Console all use; `None`
    /// when it is installed or pins no PDK.
    pub fn technology_not_installed(&self, binding: &ProjectTechnologyBinding) -> Option<String> {
        let pin = binding.pdk_package()?;
        matches!(
            self.pdk_config
                .technology_registry
                .validate_project_binding(binding),
            Err(rspice_model_library::TechnologyBindingError::PdkPackageUnavailable { .. })
        )
        .then(|| {
            format!(
                "Technology {} is not installed on this computer. Simulation is blocked until \
                 it is installed.",
                pin.display_label()
            )
        })
    }

    /// Resolve the project-owned technology contract against both mutable
    /// execution catalogs. No simulation or governed save may infer authority
    /// from a display label, an active registry package, or model paths alone.
    pub fn validate_project_technology_contract(&self) -> Result<(), String> {
        self.technology_inputs()
            .validate_project_technology_contract()
    }

    /// Resolve the exact currently validated PDK package pinned by this
    /// project for read-only workspace overlays.
    pub fn project_pdk_package(&self) -> Result<Option<&ValidatedPdkTechnologyPackage>, String> {
        self.pdk_config
            .technology_registry
            .project_pdk_package(self.workspace.content.project.technology_binding())
    }
}
