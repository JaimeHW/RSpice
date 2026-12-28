//! The sources of models a run reads, and which of them have changed since.
//!
//! A run keeps, beside the design it ran, each model file its test reads,
//! each model of the project and each library device its circuit uses, and
//! each Verilog-A source the circuit runs, by the digest of what it held.
//! Whether one has changed is the same digest taken of it now. A file added
//! since is none the run read, so adding one leaves its runs current.

use super::*;
use crate::product::ContentDigest;
use rspice_design::projection::DesignProjection;
use rspice_model_library::ModelLibrary;
use rspice_results::run_receipt::PreparedModelSourceIdentity;
use rspice_results::run_setup::{RunSource, RunSourceKind};
use sha2::Digest as _;

/// The digest of the model file `library` with every file it includes.
fn file_digest(library: &ModelLibrary) -> ContentDigest {
    let mut held = library
        .source_closure
        .iter()
        .map(|pin| pin.digest)
        .collect::<Vec<_>>();
    held.sort_unstable();
    let mut hasher = sha2::Sha256::new();
    for digest in held {
        hasher.update(digest.as_bytes());
    }
    ContentDigest::from_bytes(hasher.finalize().into())
}

/// Whether `library` is read by the models a circuit uses of it rather than
/// whole: the project's own models, each written on its own.
fn read_by_model(library: &ModelLibrary) -> bool {
    library.source_authority.is_project_owned() && library.subcircuits.is_empty()
}

fn text_digest(text: &str) -> ContentDigest {
    ContentDigest::from_bytes(sha2::Sha256::digest(text.as_bytes()).into())
}

/// The models of the project a run's circuit used, `models`, as the run
/// keeps them.
#[must_use]
pub fn project_models_read(models: &[PreparedModelSourceIdentity]) -> Vec<RunSource> {
    models
        .iter()
        .map(|model| RunSource {
            kind: RunSourceKind::ProjectModel,
            name: model.model_name().to_owned(),
            id: Some(model.source_id().as_uuid()),
            digest: model.content_digest(),
        })
        .collect()
}

impl Model {
    /// The sources of models a run of a test making `choices` reads on
    /// `projection`'s design: all but the project's own models, which the
    /// deck it runs names ([`project_models_read`]).
    #[must_use]
    pub fn model_sources_read(
        &self,
        projection: &std::sync::Arc<DesignProjection>,
        choices: &[ModelFileChoice],
    ) -> Vec<RunSource> {
        let catalog = self.model_library_manager.catalog();
        let mut sources = Vec::<RunSource>::new();
        for (library, _) in catalog.sources_read(choices) {
            // A file read under several sections is one file.
            if read_by_model(library) || sources.iter().any(|read| read.name == library.name) {
                continue;
            }
            sources.push(RunSource {
                kind: RunSourceKind::ModelFile,
                name: library.name.clone(),
                id: None,
                digest: file_digest(library),
            });
        }
        // A design whose parts do not agree on their models does not run,
        // and says so as it is prepared.
        let named = rspice_simulation::model_sources::named_model_sources(
            self.library_manager.catalog(),
            projection,
        )
        .unwrap_or_default();
        sources.extend(
            named
                .cards
                .iter()
                .filter_map(|name| catalog.devices().as_kept(name))
                .map(|device| RunSource {
                    kind: RunSourceKind::LibraryDevice,
                    digest: text_digest(&device.text),
                    name: device.name,
                    id: None,
                }),
        );
        sources.extend(
            projection
                .veriloga_sources()
                .iter()
                .map(|source| RunSource {
                    kind: RunSourceKind::VerilogA,
                    name: source.module.clone(),
                    id: Some(source.id.as_uuid()),
                    digest: source.digest,
                }),
        );
        sources
    }

    /// Those of `sources`, which a run read, that no longer hold what it
    /// read: edited, read again from a file that had changed, or gone.
    #[must_use]
    pub fn sources_changed(&self, sources: &[RunSource]) -> Vec<RunSource> {
        let catalog = self.model_library_manager.catalog();
        let models = sources
            .iter()
            .any(|source| source.kind == RunSourceKind::ProjectModel)
            .then(|| catalog.project_model_definition_identities().ok())
            .flatten()
            .unwrap_or_default();
        sources
            .iter()
            .filter(|read| {
                let now = match read.kind {
                    RunSourceKind::ModelFile => catalog.get_library(&read.name).map(file_digest),
                    RunSourceKind::ProjectModel => models
                        .iter()
                        .find(|(source, name, ..)| {
                            read.id == Some(source.as_uuid())
                                && name.eq_ignore_ascii_case(&read.name)
                        })
                        .map(|(.., digest)| *digest),
                    RunSourceKind::LibraryDevice => catalog
                        .devices()
                        .as_kept(&read.name)
                        .map(|device| text_digest(&device.text)),
                    RunSourceKind::VerilogA => self.veriloga_source_now(read),
                };
                now != Some(read.digest)
            })
            .cloned()
            .collect()
    }

    /// What the Verilog-A source a run read as `read` holds now.
    fn veriloga_source_now(&self, read: &RunSource) -> Option<ContentDigest> {
        let id = crate::state::ProjectSourceId::try_from_uuid(read.id?).ok()?;
        self.workspace
            .content
            .project_sources
            .get_bundle(id)
            .map(|source| source.closure_digest())
    }

    /// Whether a Verilog-A source the shown run compiled has been edited
    /// since: its values are then of another module than the one the drawing
    /// now instantiates.
    #[must_use]
    pub fn veriloga_changed_since_shown_run(&self) -> bool {
        self.simulation
            .active_run()
            .is_some_and(|run| self.veriloga_changed_since(run))
    }

    /// Whether a Verilog-A source `run` compiled has been edited since.
    #[must_use]
    pub fn veriloga_changed_since(&self, run: &crate::state::SimulationRun) -> bool {
        run.setup.as_ref().is_some_and(|setup| {
            setup
                .sources
                .iter()
                .filter(|read| read.kind == RunSourceKind::VerilogA)
                .any(|read| self.veriloga_source_now(read) != Some(read.digest))
        })
    }
}
