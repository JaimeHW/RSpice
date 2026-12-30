//! Canonical document fingerprint collection for save and dirty-state comparison.

use super::{
    ConfigurationShares, DocumentFingerprints, ProjectDocumentId, ResultFingerprintCache,
    SchematicDocumentContent, ViewDocumentContent, cell_view_digest, configuration_digest,
    design_management_digest, digest, library_catalog_digest, project_descriptor_digest,
    reference_from_key, result_fingerprint, sheets_digest,
};
use crate::workspace::WorkspaceContent;
use crate::{ProjectExecutionContext, ProjectFile, ProjectModelLibrary};
use rspice_design::deck::DeckText;
use rspice_design::library::View;
use rspice_design::project_sources::{
    ProjectSourceBundle, ProjectSourceOwner, ProjectSourceRegistry,
};
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::cell_view::CellViewRef;
use rspice_simulation_contract::plan_payload::SimulationPlanPayloadRecord;
use rspice_simulation_contract::setup_state::SimulationSetup;
use rspice_vocabulary::product::ContentDigest;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[cfg(any(test, feature = "document-fingerprint-observation"))]
thread_local! {
    /// Full document fingerprint passes, including retained sample scans.
    pub static FINGERPRINT_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Whole working-project captures: one per
    /// [`crate::ProjectWorkingSet::capture`].
    pub static PROJECT_CAPTURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Project documents digested from their content, one by one.
    pub static DOCUMENT_DIGESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Drawings the working project's held digests digested from their
    /// content, rather than read from where they stand in their history.
    pub static DRAWING_DIGESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set while a check recomputes work that was already counted.
    static UNOBSERVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Count one pass of `counter`, unless it runs inside [`unobserved`].
#[cfg(any(test, feature = "document-fingerprint-observation"))]
pub(crate) fn observe(counter: &'static std::thread::LocalKey<std::cell::Cell<usize>>) {
    if !UNOBSERVED.with(std::cell::Cell::get) {
        counter.with(|count| count.set(count.get() + 1));
    }
}

/// Run `work` without counting its captures and fingerprint passes, so the
/// counts stay what the application itself asked for. For a check that
/// recomputes an answer it is about to compare with one already counted.
pub fn unobserved<R>(work: impl FnOnce() -> R) -> R {
    #[cfg(any(test, feature = "document-fingerprint-observation"))]
    {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                UNOBSERVED.with(|flag| flag.set(self.0));
            }
        }
        let _restore = Restore(UNOBSERVED.with(|flag| flag.replace(true)));
        work()
    }
    #[cfg(not(any(test, feature = "document-fingerprint-observation")))]
    work()
}

pub fn document_fingerprints(project: &ProjectFile) -> Result<DocumentFingerprints, String> {
    Ok(DocumentFingerprints::from_documents(document_digests(
        project,
    )?))
}

pub fn document_fingerprints_with_results_cache(
    project: &ProjectFile,
    cache: &ResultFingerprintCache,
) -> Result<DocumentFingerprints, String> {
    Ok(DocumentFingerprints::from_documents(
        document_digests_with_results_cache(project, Some(cache))?,
    ))
}

pub fn content_digest(project: &ProjectFile) -> Result<ContentDigest, String> {
    document_fingerprints(project).map(|fingerprints| fingerprints.content_digest())
}

pub fn document_digests(
    project: &ProjectFile,
) -> Result<HashMap<ProjectDocumentId, ContentDigest>, String> {
    document_digests_with_results_cache(project, None)
}

fn document_digests_with_results_cache(
    project: &ProjectFile,
    results_cache: Option<&ResultFingerprintCache>,
) -> Result<HashMap<ProjectDocumentId, ContentDigest>, String> {
    #[cfg(any(test, feature = "document-fingerprint-observation"))]
    observe(&FINGERPRINT_PASSES);
    let mut documents = HashMap::new();
    let mut insert = |id: ProjectDocumentId, digest: ContentDigest| {
        #[cfg(any(test, feature = "document-fingerprint-observation"))]
        observe(&DOCUMENT_DIGESTS);
        documents.insert(id, digest);
    };
    let ProjectFile {
        workspace,
        libraries,
        simulation_results,
        result_signal_sets,
        result_expressions,
        execution_context,
        // The format a save writes, whatever the file was read as.
        version: _,
        // What this load found, which is never written.
        simulation_results_warning: _,
        load_repairs: _,
        // Edits not in the project's own documents: the libraries kept in
        // folders and the model editor each say what is unsaved in them.
        unsaved_library_files: _,
        unsaved_model_edit: _,
        // This computer's, never written.
        path_variables: _,
    } = project;
    let content = WorkspaceContent::from(workspace);
    insert(
        ProjectDocumentId::ProjectConfiguration,
        configuration_digest(ConfigurationShares {
            descriptor: project_descriptor_digest(content.project)?,
            catalog: library_catalog_digest(libraries)?,
            configuration_sets: digest(content.configuration_sets)?,
            design_management: design_management_digest(&**content.design_management)?,
            design_rules: digest(content.design_rules)?,
            settings: settings_digest(&content)?,
        }),
    );
    insert(
        ProjectDocumentId::SimulationPlan,
        simulation_plan_digest(
            execution_context
                .as_ref()
                .map(|context| &context.simulation_plan),
            content.simulation_plan_payloads,
        )?,
    );
    insert(
        ProjectDocumentId::ModelCatalog,
        model_catalog_digest(execution_context.as_ref())?,
    );
    insert(
        ProjectDocumentId::ResultHistory,
        match results_cache {
            Some(cache) => cache.digest(
                simulation_results,
                content.visualization_documents,
                (result_signal_sets, result_expressions),
            )?,
            None => result_fingerprint::digest(
                simulation_results,
                content.visualization_documents,
                (result_signal_sets, result_expressions),
            )?,
        },
    );
    insert(
        ProjectDocumentId::StimulusLibrary,
        stimulus_library_digest(content.stimulus_library)?,
    );
    insert(
        ProjectDocumentId::NetlistSource,
        netlist_source_digest(&content)?,
    );

    let mut references = HashSet::new();
    for key in content.schematic_buffers.keys() {
        if let Some(reference) = reference_from_key(key) {
            references.insert(reference);
        }
    }
    for (library_key, library) in libraries.libraries_by_key() {
        for (cell_key, cell) in &library.cells {
            for view_key in cell.views.keys() {
                references.insert(CellViewRef::new(library_key, cell_key, view_key));
            }
        }
    }
    let owns_sources = owns_cell_view_sources(content.project_sources);
    for reference in references {
        let key = reference.key();
        let parts = [
            drawing_digest(content.schematic_buffers.get(&key))?,
            view_digest(
                libraries
                    .get_library(&reference.library)
                    .and_then(|library| library.get_cell(&reference.cell))
                    .and_then(|cell| cell.get_view(&reference.view)),
            )?,
            source_digest(content.project_sources, owns_sources, &reference)?,
            sheets_digest(content.design_management.sheet_catalog(&key))?,
        ];
        insert(
            ProjectDocumentId::CellView(reference),
            cell_view_digest(&parts),
        );
    }

    Ok(documents)
}

/// The persisted simulation plan and every plan's payload, in plan order.
pub(super) fn simulation_plan_digest(
    plan: Option<&SimulationSetup>,
    payloads: &[SimulationPlanPayloadRecord],
) -> Result<ContentDigest, String> {
    let mut payloads = payloads
        .iter()
        .map(|record| (record.plan_id, &record.payload))
        .collect::<Vec<_>>();
    payloads
        .sort_by(|(left, _), (right, _)| left.as_uuid().as_bytes().cmp(right.as_uuid().as_bytes()));
    digest(&(plan, payloads))
}

/// The model catalog, in the project's order, and the texts the project
/// keeps of the RSpice library's devices that are not this build's: a text
/// this build ships too is written with the drawing that names the device,
/// and changes nothing here.
pub(super) fn model_catalog_digest(
    context: Option<&ProjectExecutionContext>,
) -> Result<ContentDigest, String> {
    digest(&context.map(|context| {
        let older = (context.library_devices.iter())
            .filter(|device| !device.is_this_builds())
            .collect::<Vec<_>>();
        let libraries = (context.model_libraries.iter())
            .map(library_share)
            .collect::<Vec<_>>();
        (libraries, older)
    }))
}

/// What a model file counts for in the catalog's digest. The bytes it keeps
/// count by the digests its pins hold of them, which a capture checks them
/// against, and so do the definitions, which are those bytes read; a file
/// that keeps no bytes counts by the definitions it holds.
fn library_share(library: &ProjectModelLibrary) -> impl Serialize + '_ {
    let ProjectModelLibrary {
        name,
        pdk_name,
        technology_node,
        root_path,
        source_authority,
        source_closure,
        source_contents,
        source_edges,
        models,
        top_level_models,
        section_models,
        subcircuits,
        model_definition_metadata,
        datasheets,
        corners,
        declared_sections,
        skipped_definitions,
        version,
    } = library;
    let definitions = source_contents.is_empty().then_some((
        models,
        top_level_models,
        section_models,
        subcircuits,
        declared_sections,
        skipped_definitions,
    ));
    (
        (name, pdk_name, technology_node, version),
        (root_path, source_authority, source_closure, source_edges),
        (model_definition_metadata, datasheets, corners),
        definitions,
    )
}

/// The stimulus definitions ride the project document rather than a
/// sidecar, so without an identity of their own an edited library would move
/// the saved file while every document in this registry still read clean:
/// "no unsaved changes" over a library that had just been republished.
pub(super) fn stimulus_library_digest(
    library: &rspice_design::stimulus_library::library::StimulusLibrary,
) -> Result<ContentDigest, String> {
    digest(library)
}

/// The settings the configuration document holds that no share of their own
/// is kept for: the preferred-value series, what is chosen for the
/// published page, what each drawing was last printed and exported with, and
/// which project of the cloud the file is.
pub(super) fn settings_digest(content: &WorkspaceContent<'_>) -> Result<ContentDigest, String> {
    digest(&(
        content.standard_value_series,
        content.publication,
        content.last_hardcopy_setups,
        content.cloud,
    ))
}

/// The decks and the project-wide sources, each text a deck keeps named by
/// its digest, which the text takes once.
pub(super) fn netlist_source_digest(
    content: &WorkspaceContent<'_>,
) -> Result<ContentDigest, String> {
    netlist_source_digest_with(content, false)?
        .ok_or_else(|| "a deck's text gave no digest".to_owned())
}

/// [`netlist_source_digest`]; with `taken`, from the digests the texts have
/// taken already, and `None` when a text has taken none.
pub(super) fn netlist_source_digest_with(
    content: &WorkspaceContent<'_>,
    taken: bool,
) -> Result<Option<ContentDigest>, String> {
    let named = |text: &DeckText| {
        let digest = if taken {
            text.digest_taken()
        } else {
            Some(text.digest())
        };
        digest.map(|digest| DeckText::from(digest.to_string()))
    };
    let decks = content
        .decks
        .iter()
        .map(|deck| {
            let mut deck = deck.clone();
            if let Some(stored) = deck.stored_deck_mut() {
                stored.text = named(&stored.text)?;
                for file in &mut stored.files {
                    file.text = named(&file.text)?;
                }
            }
            Some(deck)
        })
        .collect::<Option<Vec<_>>>();
    let Some(decks) = decks else {
        return Ok(None);
    };
    let project_wide_sources = content
        .project_sources
        .iter_bundles()
        .filter(|bundle| matches!(bundle.owner(), ProjectSourceOwner::ProjectWide))
        .map(ProjectSourceBundle::authored_content)
        .collect::<Vec<_>>();
    digest(&(decks, project_wide_sources)).map(Some)
}

/// A cell view's drawing share: the document a save writes of it.
pub(super) fn drawing_digest(schematic: Option<&Schematic>) -> Result<ContentDigest, String> {
    digest(&schematic.map(|schematic| SchematicDocumentContent::from(schematic.document())))
}

/// A cell view's entry in its library.
pub(super) fn view_digest(view: Option<&View>) -> Result<ContentDigest, String> {
    digest(&view.map(ViewDocumentContent::from))
}

/// Whether any project source is owned by a cell view: when none is, every
/// cell view's source share is the empty one.
pub(super) fn owns_cell_view_sources(sources: &ProjectSourceRegistry) -> bool {
    sources
        .iter_bundles()
        .any(|bundle| matches!(bundle.owner(), ProjectSourceOwner::CellView { .. }))
}

/// A cell view's project source share: the source it owns, as authored.
pub(super) fn source_digest(
    sources: &ProjectSourceRegistry,
    owns_sources: bool,
    reference: &CellViewRef,
) -> Result<ContentDigest, String> {
    let bundle = owns_sources
        .then(|| sources.bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone())))
        .flatten();
    digest(&bundle.map(ProjectSourceBundle::authored_content))
}
