//! The Print and Export dialog decides once, then renders what it decided.
//!
//! The preview worker is bounded: two rotating texture slots, no launch over
//! an active worker, and a cancel that completes before the dialog can
//! reopen.

use super::*;

/// The field must refuse what the publisher would refuse, and for the
/// same reason. A ceiling of `None` means the plan has not compiled yet,
/// so only the contract's own range is known.
#[test]
fn a_resolution_outside_the_offered_range_is_refused() {
    assert_eq!(parse_raster_dpi("300", Some(600)), Ok(300));
    assert_eq!(parse_raster_dpi("  600 ", Some(600)), Ok(600));
    assert!(parse_raster_dpi("601", Some(600)).is_err());
    assert!(parse_raster_dpi("71", Some(600)).is_err());
    assert!(parse_raster_dpi("", Some(600)).is_err());
    assert!(parse_raster_dpi("600dpi", Some(600)).is_err());
    assert!(parse_raster_dpi("-300", Some(600)).is_err());
    // Without a compiled plan the contract is the only authority.
    assert_eq!(parse_raster_dpi("9600", None), Ok(MAX_RASTER_DPI));
    assert!(parse_raster_dpi("9601", None).is_err());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn rapid_preview_invalidation_never_launches_over_an_active_worker() {
    assert_eq!(
        preview_schedule_decision(None, 10),
        PreviewScheduleDecision::Launch
    );
    assert_eq!(
        preview_schedule_decision(Some(10), 10),
        PreviewScheduleDecision::Wait
    );
    for generation in 11..1_000 {
        assert_eq!(
            preview_schedule_decision(Some(10), generation),
            PreviewScheduleDecision::CancelAndWait
        );
    }
    assert_eq!(
        preview_schedule_decision(None, 999),
        PreviewScheduleDecision::Launch
    );
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn closing_preview_cancels_and_clears_worker_before_reopen() {
    let (_sender, receiver) = std::sync::mpsc::sync_channel(1);
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    PREVIEW_WORKER.with(|runtime| {
        runtime.borrow_mut().active = Some(ActivePreviewWorker {
            generation: 41,
            receiver,
            cancelled: cancelled.clone(),
        });
    });

    cancel_preview_worker();

    assert!(cancelled.load(std::sync::atomic::Ordering::Acquire));
    PREVIEW_WORKER.with(|runtime| {
        assert!(runtime.borrow().active.is_none());
    });
    assert_eq!(
        preview_schedule_decision(None, 42),
        PreviewScheduleDecision::Launch
    );
}

/// The cells a print of the whole design leaves out are named, and counted
/// where they are many.
#[test]
fn the_cells_a_print_leaves_out_are_named() {
    let note = |cells: &[&str]| {
        let cells: Vec<String> = cells.iter().map(|&cell| cell.to_owned()).collect();
        labels::left_out_note(&cells)
    };
    assert_eq!(note(&[]), None);
    assert_eq!(
        note(&["bias"]).as_deref(),
        Some("bias has no drawing and is left out.")
    );
    assert_eq!(
        note(&["a", "b", "c"]).as_deref(),
        Some("a, b and c have no drawing and are left out.")
    );
    assert_eq!(
        note(&["a", "b", "c", "d", "e"]).as_deref(),
        Some("a, b, c and 2 more have no drawing and are left out.")
    );
}

#[test]
fn document_type_choice_prefers_active_extent_over_selection() {
    use crate::workbench::hardcopy_adapters::sources::{
        RetainedHardcopySourceAvailability, RetainedHardcopySourceDescriptor,
    };
    use rspice_hardcopy_contract::{HardcopyDocumentKind, HardcopyScope};

    let candidate = RetainedHardcopySourceDescriptor {
        source_key: "project:test:schematic".to_owned(),
        display_name: "top / schematic".to_owned(),
        document_kind: HardcopyDocumentKind::SchematicOrSymbol,
        allowed_scopes: vec![
            HardcopyScope::Selection,
            HardcopyScope::CurrentSheet,
            HardcopyScope::AllSheetsOrPanes,
        ],
        availability: RetainedHardcopySourceAvailability::Available,
        cells_without_drawing: Vec::new(),
    };
    let candidates = vec![candidate];
    let choice = source_choice_for_active_extent(&candidates, candidates.first()).unwrap();
    assert_eq!(choice.0, "project:test:schematic");
    assert_eq!(choice.1, HardcopyScope::CurrentSheet);
}

/// The Margins row lights the choice the operator made. Narrow keeps its
/// meaning, the narrowest the chosen printer prints, as the paper changes
/// under it, and stays chosen with its margins while the printer takes no
/// paper of the size chosen, where the dialog refuses to print and says so.
#[test]
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn narrow_margins_stay_chosen_as_the_paper_changes() {
    use crate::state::{SchematicPageOrientation, SchematicPageSize, SchematicSheetFormat};
    use crate::workbench::hardcopy_adapters::print::{
        PaperEdges, PrinterCapabilityDescriptor, PrinterCapabilitySnapshot, PrinterPaperCapability,
        PrinterResolutionCapability, resolve_native_printer_mode,
    };
    use crate::workbench::hardcopy_adapters::sources::resolve_blank_schematic_sheet_with_format;
    use egui::accesskit::{Role, Toggled};
    use rspice_hardcopy_contract::HardcopyDocumentId;
    use rspice_hardcopy_contract::sources::HardcopySourceIdentity;

    // What the Margins row lights, and where each of its choices sits.
    fn margins_row(
        ctx: &Context,
        draft: &mut HardcopyDialogState,
        events: Vec<egui::Event>,
    ) -> Vec<(String, bool, egui::Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1400.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                main_body(ui, draft);
            });
        });
        output.textures_delta.clear();
        output
            .platform_output
            .accesskit_update
            .expect("AccessKit tree update")
            .nodes
            .into_iter()
            .filter(|(_, node)| node.role() == Role::RadioButton)
            .filter_map(|(_, node)| {
                let label = node.label()?.to_owned();
                let bounds = node.bounds()?;
                ["Normal", "Narrow", "Custom"]
                    .contains(&label.as_str())
                    .then(|| {
                        (
                            label,
                            node.toggled() == Some(Toggled::True),
                            egui::pos2(
                                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                                ((bounds.y0 + bounds.y1) / 2.0) as f32,
                            ),
                        )
                    })
            })
            .collect()
    }
    fn lit(row: &[(String, bool, egui::Pos2)]) -> Vec<&str> {
        row.iter()
            .filter(|(_, lit, _)| *lit)
            .map(|(label, ..)| label.as_str())
            .collect()
    }
    fn left_margin(draft: &HardcopyDialogState) -> Length {
        Length::parse_decimal(&draft.margin_left, draft.display_unit).unwrap()
    }

    let identity = HardcopySourceIdentity::try_new(
        "unsaved-sheet",
        HardcopyDocumentId::try_from_uuid(uuid::Uuid::from_u128(0x4d41_5247)).unwrap(),
        crate::product::ObjectRevision::INITIAL,
        "Unsaved sheet",
    )
    .unwrap();
    let sheet = resolve_blank_schematic_sheet_with_format(
        identity,
        HardcopyScope::CurrentSheet,
        Some(&SchematicSheetFormat::standard(
            SchematicPageSize::A3,
            SchematicPageOrientation::Landscape,
        )),
    )
    .unwrap();
    let mut draft = HardcopyDialogState::default();
    draft
        .open_resolved(HardcopyWorkflow::Print, sheet, None, LengthUnit::Inches)
        .unwrap();
    draft.format = OutputFormat::NativePrinter;
    draft.embed_fonts = false;
    draft.searchable_text = false;
    draft.set_display_unit(LengthUnit::Inches).unwrap();
    draft.printer_id = "Office inkjet".to_owned();
    // Letter prints to within 3 mm of its edge and A4 to within 5 mm; there
    // is no A3.
    let edges = |um| PaperEdges {
        left: um,
        top: um,
        right: um,
        bottom: um,
    };
    let capabilities =
        PrinterCapabilitySnapshot::try_from_descriptor(PrinterCapabilityDescriptor {
            device_id: "office-inkjet".to_owned(),
            display_name: "Office inkjet".to_owned(),
            driver_name: "RSpice test driver".to_owned(),
            port_name: "TESTPORT:".to_owned(),
            driver_spec_version: 1,
            driver_version: 1,
            papers: vec![
                PrinterPaperCapability::try_new(1, "Letter", 215_900, 279_400)
                    .unwrap()
                    .with_unprintable_edges(edges(3_000))
                    .unwrap(),
                PrinterPaperCapability::try_new(9, "A4", 210_000, 297_000)
                    .unwrap()
                    .with_unprintable_edges(edges(5_000))
                    .unwrap(),
            ],
            trays: Vec::new(),
            resolutions: vec![PrinterResolutionCapability::try_new(300, 300).unwrap()],
            duplex_modes: vec![DuplexMode::Off],
            maximum_copies: 1,
            supports_collation: false,
            supports_color: true,
        })
        .unwrap();
    let geometry = resolve_native_printer_mode(
        &capabilities,
        "1",
        300,
        rspice_hardcopy_contract::ResolvedOrientation::Landscape,
        None,
    )
    .unwrap();
    draft.printer_job = Some(
        PrinterJobSettings::try_new(
            capabilities.content_digest(),
            "1",
            geometry,
            PrinterMediaSource::AutomaticCompatibleTray,
            300,
            DuplexMode::Off,
            1,
            false,
        )
        .unwrap(),
    );
    draft.printer_capabilities = Some(capabilities);
    draft.paper = PaperDraft::Standard(StandardPaper::Letter);
    draft.orientation = Orientation::Landscape;

    let ctx = Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let choose = |draft: &mut HardcopyDialogState, choice: &str| {
        let at = margins_row(&ctx, draft, Vec::new())
            .into_iter()
            .find(|(label, ..)| label == choice)
            .expect("the Margins row offers the choice")
            .2;
        margins_row(&ctx, draft, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            margins_row(
                &ctx,
                draft,
                vec![egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        lit(&margins_row(&ctx, draft, Vec::new()))
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(choose(&mut draft, "Normal"), ["Normal"]);
    // 3 mm reads as 0.12 in, rounded out to the hundredth the row reads.
    assert_eq!(choose(&mut draft, "Narrow"), ["Narrow"]);
    assert_eq!(left_margin(&draft), Length::from_micrometres(3_048));

    // A4 prints no nearer its edge than 5 mm: Narrow follows it.
    draft.paper = PaperDraft::Standard(StandardPaper::A4);
    assert!(draft.remake_printer_job());
    assert_eq!(lit(&margins_row(&ctx, &mut draft, Vec::new())), ["Narrow"]);
    assert_eq!(left_margin(&draft), Length::from_micrometres(5_080));

    // The printer takes no A3: nothing says how near its edge it would
    // print, so Narrow stays chosen with the margins it had, and the dialog
    // names the paper the printer lacks.
    draft.paper = PaperDraft::MatchAuthoredSheets;
    assert!(!draft.remake_printer_job());
    assert_eq!(lit(&margins_row(&ctx, &mut draft, Vec::new())), ["Narrow"]);
    assert_eq!(left_margin(&draft), Length::from_micrometres(5_080));
    draft.refresh_preview();
    assert_eq!(
        draft.error.as_deref(),
        Some("this printer takes no ISO A3 paper; choose a Size it takes")
    );
}
