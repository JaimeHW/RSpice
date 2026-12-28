//! The publish dialog's output contract, in the case that exports the pane
//! the Results workspace has selected.

use crate::feature_tests::hardcopy::{hardcopy_parts, resolve_retained_hardcopy_source};
use crate::workbench::app::RSpiceApp;
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::HardcopyWorkflow;
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::publish::active_retained_source_selection;
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::publish::*;
use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::render_hardcopy_dialog;
use rspice_app_hardcopy::workbench::hardcopy_adapters::sources::ResolvedHardcopyDocument;
use rspice_app_state::product::ContentDigest;
use rspice_hardcopy::render::HardcopySceneMetadata;
use rspice_hardcopy::render::{HardcopyRenderer, JobLimits};
use rspice_hardcopy_contract::DuplexMode;
use rspice_hardcopy_contract::HardcopyOutcome;
use rspice_hardcopy_contract::HardcopyPlan;
use rspice_hardcopy_contract::PrinterJobSettings;
use rspice_hardcopy_contract::PrinterMediaSource;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn results_export_selects_the_active_project_document_pane_authority() {
    use rspice_app_state::product::{AnalysisInstanceId, ContentDigest, DatasetBinding, DatasetId};
    use rspice_app_state::results::visualization_document::{
        ColumnRole, DocumentEdit, PaneDataBinding, SourceColumn, SourceDataset, SourceRow,
        TypedValue, ValueType, VisualizationDocument,
    };
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;

    let binding = DatasetBinding::new(DatasetId::new(), ContentDigest::from_bytes([0x6e; 32]));
    let source = SourceDataset::new(
        binding,
        vec![
            SourceColumn::new("x", "X", ValueType::Real, ColumnRole::Coordinate, None).unwrap(),
            SourceColumn::new("y", "Y", ValueType::Real, ColumnRole::Signal, None).unwrap(),
        ],
        vec![SourceRow::new(vec![
            TypedValue::Real(0.0),
            TypedValue::Real(1.0),
        ])],
    )
    .unwrap();
    let mut document = VisualizationDocument::new("Results export", vec![source]).unwrap();
    let pane_id = document.panes()[0].id;
    document
        .transact(
            document.revision(),
            vec![DocumentEdit::SetPaneSource {
                pane_id,
                viewer_id: "viewer-waveform".to_owned(),
                binding: Some(PaneDataBinding {
                    analysis_id: AnalysisInstanceId::new(),
                    dataset: binding,
                }),
            }],
        )
        .unwrap();
    let document_id = document.id();
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .workspace
        .content
        .visualization_documents
        .push(document);
    app.state.workbench.activate(Workspace::Results);
    app.state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::VisualizationDocument(document_id));
    app.state
        .results
        .results
        .session
        .select_persistent_document_pane(document_id, pane_id);

    let (source_key, scope) = active_retained_source_selection(&hardcopy_parts(&mut app)).unwrap();

    assert!(source_key.contains(&format!(
        ":result-document:{document_id}:pane:{}",
        pane_id.get()
    )));
    assert_eq!(
        scope,
        rspice_hardcopy_contract::HardcopyScope::ActivePlotDocument
    );
}

/// The active document as File > Print opens it: the dialog's own source
/// selection, resolved through the retained path its worker runs.
fn resolve_active_source(app: &mut RSpiceApp) -> Result<ResolvedHardcopyDocument, String> {
    let (source_key, scope) = active_retained_source_selection(&hardcopy_parts(app))?;
    resolve_retained_hardcopy_source(&app.state, &source_key, scope)
        .map_err(|error| error.to_string())
}

#[test]
fn governed_design_print_selects_the_active_sheet_identity() {
    let mut app = RSpiceApp::test_instance();
    let reference = app.state.model.workspace.content.active_view.clone();
    app.state.workbench.documents.activate(
        rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId::CellView(
            reference,
        ),
    );
    let key = app.state.model.workspace.content.active_key();
    let sheet_id = app
        .state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Main", [])
        .unwrap();

    let (source_key, scope) = active_retained_source_selection(&hardcopy_parts(&mut app)).unwrap();

    assert!(source_key.ends_with(&format!(":sheet:{sheet_id}")));
    assert_eq!(scope, rspice_hardcopy_contract::HardcopyScope::CurrentSheet);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn publication_reuses_only_the_exact_sealed_preview_plan() {
    use rspice_app_state::state::{Point, Wire};
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;

    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(71, Point::new(0, 0), Point::new(20, 0)));
    let reference = app.state.model.workspace.content.active_view.clone();
    app.state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let resolved = resolve_active_source(&mut app).expect("active schematic resolves");
    app.state
        .hardcopy
        .hardcopy
        .open_resolved(
            HardcopyWorkflow::Export,
            resolved.clone(),
            None,
            rspice_hardcopy_contract::LengthUnit::Inches,
        )
        .expect("dialog opens");

    let preview = app
        .state
        .hardcopy
        .hardcopy
        .preview_plan
        .as_ref()
        .expect("sealed preview")
        .clone();
    let publication = current_plan(&hardcopy_parts(&mut app), &resolved).expect("unchanged plan");
    assert!(std::sync::Arc::ptr_eq(&preview, &publication));

    app.state.hardcopy.hardcopy.margin_left = "0.5".to_owned();
    assert!(
        current_plan(&hardcopy_parts(&mut app), &resolved)
            .expect_err("unpreviewed settings must fail closed")
            .contains("sealed preview plan")
    );
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn app_state_clone_drops_runtime_hardcopy_authority_and_payloads() {
    use rspice_app_state::state::{Point, Wire};
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
    use rspice_hardcopy_contract::PrinterRasterGeometry;

    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(71, Point::new(0, 0), Point::new(20, 0)));
    let reference = app.state.model.workspace.content.active_view.clone();
    app.state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let resolved = resolve_active_source(&mut app).expect("active schematic resolves");
    app.state
        .hardcopy
        .hardcopy
        .open_resolved(
            HardcopyWorkflow::Export,
            resolved.clone(),
            None,
            rspice_hardcopy_contract::LengthUnit::Inches,
        )
        .expect("dialog opens");
    let plan = app
        .state
        .hardcopy
        .hardcopy
        .preview_plan
        .as_ref()
        .expect("sealed preview")
        .clone();
    let metadata = HardcopySceneMetadata::try_new(resolved.authority().display_name(), "RSpice")
        .expect("metadata");
    app.state.hardcopy.hardcopy.preview = Some(std::sync::Arc::new(
        HardcopyRenderer::render_preview_pages_resolved(
            &plan,
            &resolved,
            metadata,
            &[0],
            72,
            JobLimits::Fixed,
            || false,
        )
        .expect("preview")
        .pop()
        .expect("one requested preview page"),
    ));
    app.state.hardcopy.hardcopy.source_resolution_generation = 19;
    app.state.hardcopy.hardcopy.printer_report = Some(
        rspice_app_hardcopy::workbench::hardcopy_adapters::print::PrinterDiscoveryReport::default(),
    );
    app.state.hardcopy.hardcopy.printer_job = Some(
        PrinterJobSettings::try_new(
            ContentDigest::from_bytes([0x50; 32]),
            "1",
            PrinterRasterGeometry::try_new(1_000, 800, 0, 0, 1_000, 800).unwrap(),
            PrinterMediaSource::AutomaticCompatibleTray,
            600,
            DuplexMode::Off,
            1,
            false,
        )
        .unwrap(),
    );
    app.state.hardcopy.hardcopy.busy = true;
    app.state.hardcopy.hardcopy.error = Some("test error".to_owned());

    let cloned = app.state.clone();
    let hardcopy = &cloned.hardcopy.hardcopy;
    assert!(!hardcopy.open);
    assert!(hardcopy.source.is_none());
    assert!(hardcopy.resolved_document.is_none());
    assert!(hardcopy.preview_plan.is_none());
    assert!(hardcopy.preview.is_none());
    assert!(hardcopy.preview_adjacent.is_none());
    assert_eq!(hardcopy.source_resolution_generation, 0);
    assert!(hardcopy.printer_report.is_none());
    assert!(hardcopy.printer_job.is_none());
    assert!(!hardcopy.busy);
    assert!(hardcopy.error.is_none());
}

#[cfg(not(target_arch = "wasm32"))]
const DECK: &str = "* deck\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n";

#[cfg(not(target_arch = "wasm32"))]
const EDITED_DECK: &str = "* deck\nV1 out 0 2\nR1 out 0 1k\n.op\n.end\n";

/// Export open on the active schematic of a project with a deck open, with
/// a sealed preview plan and no publication started.
#[cfg(not(target_arch = "wasm32"))]
fn export_open_on_a_project_with_a_deck() -> RSpiceApp {
    use rspice_app_state::state::{Point, Wire};
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;

    let mut app = RSpiceApp::test_instance();
    app.state.seed_test_deck(DECK);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(71, Point::new(0, 0), Point::new(20, 0)));
    let reference = app.state.model.workspace.content.active_view.clone();
    app.state.workbench.activate(Workspace::Design);
    app.state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let resolved = resolve_active_source(&mut app).expect("active schematic resolves");
    apply_open_resolved(
        &mut hardcopy_parts(&mut app),
        HardcopyWorkflow::Export,
        resolved,
    )
    .expect("dialog opens");
    app
}

/// The export as it stood before `transaction` committed, still in place
/// after it: open, busy with its job, and holding the same sealed plan.
#[cfg(not(target_arch = "wasm32"))]
fn assert_export_survived(app: &RSpiceApp, plan: &std::sync::Arc<HardcopyPlan>, transaction: &str) {
    let hardcopy = &app.state.hardcopy.hardcopy;
    assert!(hardcopy.open, "{transaction} closed the export");
    assert!(hardcopy.busy, "{transaction} dropped the export's job");
    assert!(
        hardcopy
            .preview_plan
            .as_ref()
            .is_some_and(|kept| std::sync::Arc::ptr_eq(kept, plan)),
        "{transaction} dropped the export's sealed plan"
    );
}

/// An edit of the open deck may not take the export the operator started
/// with it.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_deck_edit_keeps_an_export_in_flight() {
    use rspice_app_code::workbench::documents::netlist_document::edit_deck_file;

    let mut app = export_open_on_a_project_with_a_deck();
    app.state.hardcopy.hardcopy.busy = true;
    let plan = app
        .state
        .hardcopy
        .hardcopy
        .preview_plan
        .clone()
        .expect("sealed preview");

    assert!(edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        EDITED_DECK.to_owned()
    ));
    assert_eq!(
        app.state
            .code
            .netlist
            .decks
            .first()
            .map(|deck| deck.root.text.as_str()),
        Some(EDITED_DECK)
    );
    assert_export_survived(&app, &plan, "a deck edit");
}

/// Reverting a document is a project transaction too, and one with nothing
/// to do with the netlist.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn reverting_a_document_keeps_an_export_in_flight() {
    use crate::workbench::app_state::services_access::{
        accept_loaded_project, confirm_revert_active_document,
    };
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        prepare_revert_active_document, snapshot,
    };
    use rspice_app_state::state::{Point, Wire};

    let mut app = export_open_on_a_project_with_a_deck();
    let baseline = snapshot(&app.state).expect("the project snapshots");
    accept_loaded_project(&mut app.state, baseline, None);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(72, Point::new(0, 10), Point::new(20, 10)));
    app.state.hardcopy.hardcopy.busy = true;
    let plan = app
        .state
        .hardcopy
        .hardcopy
        .preview_plan
        .clone()
        .expect("sealed preview");

    let review =
        prepare_revert_active_document(&app.state).expect("the edited schematic can be reverted");
    confirm_revert_active_document(&mut app.state, &review).expect("the revert commits");
    assert_eq!(
        app.state.model.schematic.document().wires.len(),
        1,
        "the revert restored the accepted schematic"
    );
    assert_export_survived(&app, &plan, "a revert");
}

/// An export started before a deck edit still writes its file and records
/// its receipt, frame by frame, the way the application drives it.
///
/// The export starts where `publish_export` hands over once the save picker
/// has answered: the destination is observed by the application's own export
/// backend and the publication is authenticated from the sealed plan.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_export_started_before_a_deck_edit_lands_its_file_and_receipt() {
    let mut app = export_open_on_a_project_with_a_deck();
    let path = start_pdf_export(&mut app);

    assert!(
        rspice_app_code::workbench::documents::netlist_document::edit_deck_file(
            &mut app.state.model,
            &mut app.state.code.netlist,
            EDITED_DECK.to_owned()
        )
    );

    let ctx = egui::Context::default();
    draw_dialog(&ctx, &mut app);
    let job_active = PENDING_PUBLICATION.with(|slot| slot.borrow().is_some())
        || PUBLICATION.with(|slot| slot.borrow().is_some())
        || FINALIZATION.with(|slot| slot.borrow().is_some());
    assert!(
        app.state.hardcopy.hardcopy.open && app.state.hardcopy.hardcopy.busy && job_active,
        "the frame after the deck edit cancelled the export: {:?}",
        app.state.hardcopy.hardcopy.error
    );
    assert_export_lands(&ctx, &mut app, &path);
}

/// Cancelling a job forgets it while its render still runs. The next one is
/// kept until that render has stopped, then writes its file.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_export_after_a_cancelled_one_waits_for_it_and_lands_its_file() {
    use rspice_app_hardcopy::workbench::app::dialogs::hardcopy::execution::hold_cancelled_render;

    let ctx = egui::Context::default();
    let mut app = export_open_on_a_project_with_a_deck();
    let stopping = hold_cancelled_render();
    let path = start_pdf_export(&mut app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !waits_for_a_cancelled_job() {
        assert!(
            app.state.hardcopy.hardcopy.busy && std::time::Instant::now() < deadline,
            "the export was refused: {:?}",
            app.state.hardcopy.hardcopy.error
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        draw_dialog(&ctx, &mut app);
    }
    draw_dialog(&ctx, &mut app);
    assert!(waits_for_a_cancelled_job(), "the render has not stopped");
    assert!(app.state.hardcopy.hardcopy.busy);

    drop(stopping);
    assert_export_lands(&ctx, &mut app, &path);
}

/// Start the open dialog's export to a new PDF file in the temporary folder.
#[cfg(not(target_arch = "wasm32"))]
fn start_pdf_export(app: &mut RSpiceApp) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "rspice-hardcopy-export-{}-{}.pdf",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let destination = app
        .export_workflow_io
        .observe_destination(&path)
        .expect("the destination is observed");
    let source = app
        .state
        .hardcopy
        .hardcopy
        .resolved_document
        .clone()
        .expect("the dialog holds its source");
    let plan = current_plan(&hardcopy_parts(app), &source).expect("the sealed plan publishes");
    let (_, media_type, _) =
        format_file_contract(plan.setup().render().format()).expect("an export format");
    let metadata = current_metadata(&hardcopy_parts(app)).expect("the identity block is validated");
    app.state.hardcopy.hardcopy.busy = true;
    begin_publication_authentication(
        &mut hardcopy_parts(app),
        PendingNativePublication {
            plan,
            opened_source: source,
            metadata,
            operation: rspice_app_hardcopy::workbench::app::dialogs::hardcopy::execution::ExecutionOperation::Publication,
            destination: NativePublicationDestination::Export {
                path: path.clone(),
                destination,
                media_type,
                multi_part: false,
            },
        },
    )
    .expect("the export starts");
    path
}

#[cfg(not(target_arch = "wasm32"))]
fn draw_dialog(ctx: &egui::Context, app: &mut RSpiceApp) {
    rspice_app_workbench::ui::Theme::default().apply(ctx);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1_440.0, 900.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ui| {
        render_hardcopy_dialog(&mut hardcopy_parts(app), ui)
    });
}

/// Draw the dialog until its export ends, and find the file and the receipt.
#[cfg(not(target_arch = "wasm32"))]
fn assert_export_lands(ctx: &egui::Context, app: &mut RSpiceApp, path: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while app.state.hardcopy.hardcopy.busy {
        assert!(
            std::time::Instant::now() < deadline,
            "the export never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        draw_dialog(ctx, app);
    }

    assert_eq!(app.state.hardcopy.hardcopy.error, None);
    assert!(
        !app.state.hardcopy.hardcopy.open,
        "a finished export closes its dialog"
    );
    let receipt = app
        .state
        .model
        .workspace
        .content
        .hardcopy_receipts
        .latest()
        .expect("the export recorded a receipt");
    assert!(matches!(
        receipt.outcome(),
        HardcopyOutcome::ArtifactExported { .. }
    ));
    assert!(app.state.model.workspace.content.hardcopy_receipts_dirty);
    let written = std::fs::read(path).expect("the export wrote its file");
    std::fs::remove_file(path).expect("remove the exported fixture");
    assert!(written.starts_with(b"%PDF"), "the export wrote a PDF");
}

/// A hardcopy write that failed after its dialog was closed is said, once;
/// one the reader cancelled by closing the dialog is not, and an open dialog
/// shows its own failure.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_hardcopy_that_fails_after_its_dialog_closed_is_reported() {
    let ctx = egui::Context::default();
    let mut app = RSpiceApp::test_instance();
    conclude_native_finalization(
        &mut hardcopy_parts(&mut app),
        Err("Hardcopy export was cancelled before it was written.".to_owned()),
        true,
    );
    app.state.drain_notices(&ctx);
    assert!(app.state.workbench.toasts.queued().is_empty());

    app.state.hardcopy.hardcopy.open = true;
    conclude_native_finalization(
        &mut hardcopy_parts(&mut app),
        Err("The disk is full.".to_owned()),
        false,
    );
    app.state.drain_notices(&ctx);
    assert_eq!(
        app.state.hardcopy.hardcopy.error.as_deref(),
        Some("The disk is full.")
    );
    assert!(app.state.workbench.toasts.queued().is_empty());

    app.state.hardcopy.hardcopy.close();
    conclude_native_finalization(
        &mut hardcopy_parts(&mut app),
        Err("The disk is full.".to_owned()),
        false,
    );
    app.state.drain_notices(&ctx);
    let activity = app.state.workbench.toasts.queued();
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].title(), "Hardcopy failed");
    assert_eq!(activity[0].message(), "The disk is full.");

    // A dialog opened since is another job's: it keeps its own state.
    app.state.hardcopy.hardcopy.open = true;
    app.state.hardcopy.hardcopy.busy = true;
    conclude_native_finalization(
        &mut hardcopy_parts(&mut app),
        Err("The disk is full.".to_owned()),
        true,
    );
    assert!(app.state.hardcopy.hardcopy.busy);
    assert_eq!(app.state.hardcopy.hardcopy.error, None);
}
