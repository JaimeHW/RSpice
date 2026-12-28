//! What the netlist surface's cases seed: a generated primary retained in
//! the model, and a manual-deck run sealed into history. The surface's own
//! cases and the source feature's whole-application tests share them.

// Test-only code compiled under test-support, outside the parent's cfg(test) exemption.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable
)]

use super::generation;

pub fn retain_generated(
    model: &mut rspice_app_state::workbench::app_state::model::Model,
    _netlist: &mut crate::workbench::documents::netlist_document::NetlistDocumentState,
    source: &str,
) {
    let input_digest = crate::product::ContentDigest::from_bytes([0x41; 32]);
    let source = source.to_owned();
    let provenance = crate::state::GeneratedProvenance::try_new(
        "rspice-netlist-generator/v1",
        crate::state::GenerationInput::new(
            model.workspace.content.project.revision(),
            input_digest,
        ),
    )
    .expect("provenance");
    let source_map = generation::generated_source_map(&model.plan_root_reference(), &source, &[])
        .expect("source map");
    let artifact = crate::state::GeneratedArtifact::try_from_utf8(
        provenance,
        source.clone().into_bytes(),
        Vec::new(),
        source_map,
    )
    .expect("artifact");
    let document = generation::publish_generated_document(
        model,
        artifact,
        crate::product::ObjectRevision::INITIAL,
        crate::workbench::MessageCatalog::new(
            crate::workbench::localization::UiTextLocale::EnglishUnitedStates,
        ),
    )
    .expect("canonical generated fixture");
    model.netlist_artifacts.generated_source = source;
    model.netlist_artifacts.generated_document = Some(document);
    model.netlist_artifacts.generated_input_digest = Some(input_digest);
    model.netlist_artifacts.current_generation_input_digest = Some(input_digest);
}

/// Seal one manual-deck run into history the way a dispatch does, so the
/// strip has a real receipt to read its digest and revision back off.
pub fn seal_manual_run(
    model: &mut rspice_app_state::workbench::app_state::model::Model,
    run_number: u64,
    deck_digest: u8,
    revision: u64,
) {
    let project_revision =
        crate::product::ObjectRevision::new(revision).expect("non-zero revision");
    let task = crate::state::PreparedRunTaskReceipt::new(
        crate::product::AnalysisInstanceId::new(),
        project_revision,
        Vec::new(),
        0,
        crate::product::ContentDigest::from_bytes([0x11; 32]),
    )
    .expect("valid task receipt");
    let receipt = crate::state::PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
        source_domain: crate::state::AnalysisResultSourceDomain::ManualDeck,
        simulation_plan_id: None,
        project_revision,
        prepared_snapshot_digest: crate::product::ContentDigest::from_bytes([0x22; 32]),
        source_content_digest: crate::product::ContentDigest::from_bytes([deck_digest; 32]),
        source_check_receipt: crate::state::PreparedSourceCheckReceipt::ManualSourceCheck(
            crate::product::ContentDigest::from_bytes([0x33; 32]),
        ),
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: rspice_results::specification::PreparedSpecificationPolicy::default(),
        tasks: vec![task],
    })
    .expect("valid manual deck receipt");
    let mut run = crate::state::SimulationRun::new(run_number);
    run.restore_provenance(crate::state::SimulationRunProvenance::Prepared(Box::new(
        receipt,
    )))
    .expect("fresh run accepts its receipt");
    model.simulation.retained.runs.push(run);
}

/// Keep run `run` as the last run of the deck opened first, which read
/// `text`.
pub fn keep_deck_run(
    netlist: &crate::workbench::documents::netlist_document::NetlistDocumentState,
    runs: &mut rspice_app_runs::workbench::slots::runs::RunsState,
    run: u64,
    text: &str,
) {
    let deck = netlist.decks.first().expect("a deck is open").id;
    runs.manual_run.keep(
        deck,
        rspice_app_runs::simulation::manual_run::DeckRun::new(run, text),
    );
}
