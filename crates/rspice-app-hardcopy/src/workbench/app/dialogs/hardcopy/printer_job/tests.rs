//! What a print job keeps when its printer, document or paper changes.

use super::super::printer_service::Printers;
use super::*;
use crate::product::ObjectRevision;
use crate::state::{SchematicPageOrientation, SchematicPageSize, SchematicSheetFormat};
use crate::workbench::hardcopy_adapters::print::{
    PaperEdges, PrinterCapabilityDescriptor, PrinterResolutionCapability, PrinterTrayCapability,
};
use crate::workbench::hardcopy_adapters::sources::resolve_blank_schematic_sheet_with_format;
use rspice_hardcopy_contract::sources::HardcopySourceIdentity;
use rspice_hardcopy_contract::{HardcopyDocumentId, HardcopyScope, LastHardcopySetups};

/// A printer with Letter and A4, two-sided, at 300 and 1,200 dpi, up to 99
/// copies, which cannot print within 4 mm of the paper's edge.
fn printer(name: &str, trays: &[&str]) -> PrinterCapabilitySnapshot {
    let paper = |id, name, width, height| {
        PrinterPaperCapability::try_new(id, name, width, height)
            .unwrap()
            .with_unprintable_edges(PaperEdges {
                left: 4_000,
                top: 4_000,
                right: 4_000,
                bottom: 4_000,
            })
            .unwrap()
    };
    PrinterCapabilitySnapshot::try_from_descriptor(PrinterCapabilityDescriptor {
        device_id: name.to_owned(),
        display_name: name.to_owned(),
        driver_name: "RSpice test driver".to_owned(),
        port_name: "TESTPORT:".to_owned(),
        driver_spec_version: 1,
        driver_version: 1,
        papers: vec![
            paper(1, "Letter", 215_900, 279_400),
            paper(9, "A4", 210_000, 297_000),
            paper(20, "Letter borderless", 215_900, 279_400),
        ],
        trays: (1..)
            .zip(trays)
            .map(|(id, tray)| PrinterTrayCapability::try_new(id, *tray).unwrap())
            .collect(),
        resolutions: [300, 1_200]
            .map(|dpi| PrinterResolutionCapability::try_new(dpi, dpi).unwrap())
            .to_vec(),
        duplex_modes: vec![DuplexMode::Off, DuplexMode::LongEdge],
        maximum_copies: 99,
        supports_collation: true,
        supports_color: true,
    })
    .unwrap()
}

fn sheet(id: u128, size: SchematicPageSize) -> ResolvedHardcopyDocument {
    let identity = HardcopySourceIdentity::try_new(
        format!("sheet-{id}"),
        HardcopyDocumentId::try_from_uuid(uuid::Uuid::from_u128(id)).unwrap(),
        ObjectRevision::INITIAL,
        "Sheet",
    )
    .unwrap();
    resolve_blank_schematic_sheet_with_format(
        identity,
        HardcopyScope::CurrentSheet,
        Some(&SchematicSheetFormat::standard(
            size,
            SchematicPageOrientation::Landscape,
        )),
    )
    .unwrap()
}

/// A drawing on no sheet, as a plot is on none.
fn without_a_sheet(id: u128) -> ResolvedHardcopyDocument {
    let identity = HardcopySourceIdentity::try_new(
        format!("drawing-{id}"),
        HardcopyDocumentId::try_from_uuid(uuid::Uuid::from_u128(id)).unwrap(),
        ObjectRevision::INITIAL,
        "Drawing",
    )
    .unwrap();
    resolve_blank_schematic_sheet_with_format(identity, HardcopyScope::CurrentSheet, None).unwrap()
}

/// Print, open on an A3 sheet with nothing saved, on a printer with two trays.
fn printing_a3() -> HardcopyDialogState {
    let mut draft = HardcopyDialogState::default();
    draft
        .open_resolved(
            HardcopyWorkflow::Print,
            sheet(1, SchematicPageSize::A3),
            None,
            LengthUnit::Millimetres,
        )
        .unwrap();
    draft.choose_printer(printer("Office", &["Upper", "Lower"]), None);
    assert_eq!(draft.error, None);
    draft
}

fn choose(draft: &mut HardcopyDialogState) {
    draft.printer_choices.media_source = PrinterMediaSource::NamedTray("Lower".to_owned());
    draft.printer_choices.resolution_dpi = Some(300);
    draft.printer_choices.duplex = DuplexMode::LongEdge;
    draft.printer_choices.copies = 3;
    draft.printer_choices.collate = true;
    draft.refresh_preview();
    assert_chosen(draft);
}

fn assert_chosen(draft: &HardcopyDialogState) {
    assert_eq!(draft.error, None);
    assert!(draft.preview_plan.is_some(), "Print is not offered");
    assert_eq!(draft.printer_id, "Office");
    let job = draft.printer_job.as_ref().expect("the printer has a job");
    assert_eq!(
        job.media_source(),
        &PrinterMediaSource::NamedTray("Lower".to_owned())
    );
    assert_eq!(job.resolution_dpi(), 300);
    assert_eq!(job.duplex(), DuplexMode::LongEdge);
    assert_eq!((job.copies(), job.collate()), (3, true));
}

/// Another sheet, or another extent of this one, prints on the same printer
/// with the same settings, and a page nobody changed is fitted to the
/// printer's paper for the new sheet.
#[test]
fn another_source_keeps_the_printer_and_is_fitted_to_its_paper() {
    let mut draft = printing_a3();
    choose(&mut draft);
    draft.color_mapping = ColorMapping::Monochrome;

    let next = sheet(2, SchematicPageSize::UsLedger);
    let authority = next.authority().clone();
    draft
        .change_source(next, None, LengthUnit::Millimetres)
        .unwrap();
    assert_chosen(&draft);
    assert_eq!(draft.source.as_ref(), Some(&authority));
    assert_eq!(draft.color_mapping, ColorMapping::Monochrome);
    assert_eq!(draft.paper, PaperDraft::Standard(StandardPaper::Letter));
    assert_eq!(draft.scale, ScaleMode::FitPrintableArea);
    assert_eq!(draft.margin_left, "4.1");
}

/// A page the reader laid out goes along to the next source.
#[test]
fn a_page_the_reader_changed_goes_along_to_another_source() {
    let mut draft = printing_a3();
    draft.paper = PaperDraft::Standard(StandardPaper::Letter);
    draft.orientation = Orientation::Portrait;
    draft.margin_left = "25".to_owned();
    draft.scale = ScaleMode::CustomPercent {
        hundredths_percent: 5_000,
    };
    draft.custom_scale_percent = "50".to_owned();
    draft.include_header = true;
    choose(&mut draft);

    draft
        .change_source(
            sheet(2, SchematicPageSize::UsLedger),
            None,
            LengthUnit::Millimetres,
        )
        .unwrap();
    assert_chosen(&draft);
    assert_eq!(draft.paper, PaperDraft::Standard(StandardPaper::Letter));
    assert_eq!(draft.orientation, Orientation::Portrait);
    assert_eq!(draft.margin_left, "25");
    assert_eq!(draft.custom_scale_percent, "50");
    assert!(draft.include_header);
}

/// A paper the printer lacks leaves no job, and one it has brings the job
/// back as it was, without choosing the printer again.
#[test]
fn a_paper_the_printer_has_brings_its_job_back() {
    let mut draft = printing_a3();
    choose(&mut draft);
    draft.paper = PaperDraft::Standard(StandardPaper::Tabloid);
    draft.refresh_preview();
    assert_eq!(draft.printer_job, None);
    assert_eq!(
        draft.error.as_deref(),
        Some("this printer takes no Tabloid paper; choose a Size it takes")
    );
    draft.paper = PaperDraft::Standard(StandardPaper::Letter);
    draft.refresh_preview();
    assert_chosen(&draft);
}

/// A printer takes of the choices what it has, and one that has them all
/// takes them again.
#[test]
fn a_choice_a_printer_lacks_stays_for_one_that_has_it() {
    let mut draft = printing_a3();
    choose(&mut draft);
    draft.printer_choices.copies = 200;
    draft.choose_printer(printer("Lab", &[]), None);
    let job = draft.printer_job.as_ref().unwrap();
    assert_eq!(
        job.media_source(),
        &PrinterMediaSource::AutomaticCompatibleTray
    );
    assert_eq!(job.copies(), 99, "more than the printer makes");
    draft.printer_choices.copies = 3;
    draft.choose_printer(printer("Office", &["Upper", "Lower"]), None);
    assert_chosen(&draft);
}

/// The paper named in the driver's own dialog is the one printed on, though
/// another has its size, until the page is laid on another size.
#[test]
fn the_drivers_own_paper_is_told_from_one_of_its_size() {
    let mut draft = printing_a3();
    draft.paper = PaperDraft::Standard(StandardPaper::Letter);
    draft.choose_printer(
        printer("Office", &["Upper"]),
        Some((
            PrinterDriverSettingsSuggestion {
                paper_platform_id: Some(20),
                orientation: None,
                media_source: PrinterMediaSource::AutomaticCompatibleTray,
                resolution_dpi: None,
                duplex: DuplexMode::Off,
                copies: 1,
                collate: false,
            },
            None,
        )),
    );
    let paper = |draft: &HardcopyDialogState| {
        let job = draft.printer_job.as_ref().unwrap();
        job.selected_paper_id().to_owned()
    };
    assert_eq!(paper(&draft), "20");
    draft.paper = PaperDraft::Standard(StandardPaper::A4);
    draft.refresh_preview();
    assert_eq!(paper(&draft), "9");
}

#[test]
fn a_new_job_starts_at_600_dpi_or_the_finest_that_is_usual() {
    let usual = |offered: &[u16]| usual_resolution(offered.iter().copied());
    assert_eq!(usual(&[300, 600, 1_200]), Some(600));
    assert_eq!(usual(&[300, 720, 1_200, 2_400]), Some(1_200));
    assert_eq!(usual(&[2_400, 4_800]), Some(2_400));
    assert_eq!(usual(&[]), None);
}

/// A page nobody changed starts on the paper of where it goes: a printer's,
/// a drawing's own in a file, and for anything else A4 or US Letter as the
/// project reads its lengths. One the reader changed stays.
#[test]
fn a_page_starts_on_the_paper_of_where_it_goes_until_it_is_changed() {
    let paper = |draft: &HardcopyDialogState| draft.paper.clone();
    let opened = |document: ResolvedHardcopyDocument, unit: LengthUnit| {
        let mut draft = HardcopyDialogState::default();
        draft
            .open_resolved(HardcopyWorkflow::Print, document, None, unit)
            .unwrap();
        draft
    };
    let a4 = PaperDraft::Standard(StandardPaper::A4);
    let letter = PaperDraft::Standard(StandardPaper::Letter);

    let mut draft = opened(without_a_sheet(3), LengthUnit::Inches);
    assert_eq!(paper(&draft), letter);
    draft = opened(without_a_sheet(3), LengthUnit::Millimetres);
    assert_eq!(paper(&draft), a4);
    draft.take_printer(PrinterDescription {
        capabilities: printer("Office", &[]),
        default_paper: Some(1),
    });
    assert_eq!(paper(&draft), letter, "the printer starts on Letter");
    assert!(draft.printer_job.is_some());
    draft.format = OutputFormat::PdfVector;
    draft.follow_target();
    assert_eq!(paper(&draft), a4);

    let mut draft = opened(sheet(4, SchematicPageSize::A3), LengthUnit::Millimetres);
    draft.format = OutputFormat::PdfVector;
    draft.follow_target();
    draft.error = None;
    let page = draft.page_layout().unwrap();
    draft.take_printer(PrinterDescription {
        capabilities: printer("Office", &[]),
        default_paper: Some(1),
    });
    assert_eq!(draft.page_layout().unwrap(), page, "a file keeps its page");
    draft.printers.none_because("no printers");
    draft.take_printer_answers();
    assert_eq!(draft.error, None, "a file needs no printer");
    assert_eq!(paper(&draft), PaperDraft::MatchAuthoredSheets);

    draft.paper = PaperDraft::Standard(StandardPaper::A2);
    draft.format = OutputFormat::NativePrinter;
    draft.take_printer(PrinterDescription {
        capabilities: printer("Office", &[]),
        default_paper: Some(1),
    });
    assert_eq!(paper(&draft), PaperDraft::Standard(StandardPaper::A2));
}

fn description(name: &str) -> PrinterDescription {
    PrinterDescription {
        capabilities: printer(name, &[]),
        default_paper: Some(1),
    }
}

/// A page printed before opens on the paper it was printed on, while its
/// printer is there. Once that is gone, it starts on the paper of the printer
/// it goes to, as a page never printed.
#[test]
fn a_page_printed_before_keeps_its_paper_while_its_printer_is_there() {
    let mut printing = printing_a3();
    printing.paper = PaperDraft::Standard(StandardPaper::A4);
    printing.margin_left = "15".to_owned();
    choose(&mut printing);
    let printed = printing.build_setup().unwrap();
    let document = printing.source.as_ref().unwrap().document_id();
    let mut last = LastHardcopySetups::default();
    last.keep(document, &printed);

    let again = |printers| {
        let mut draft = HardcopyDialogState::default();
        draft
            .open_resolved(
                HardcopyWorkflow::Print,
                sheet(1, SchematicPageSize::A3),
                last.printed(document),
                LengthUnit::Millimetres,
            )
            .unwrap();
        draft.printers = Printers::standing_in(printers);
        draft.take_printer_answers();
        draft
    };
    let kept = again(vec![
        ("Attic", Ok(description("Attic"))),
        ("Office", Ok(description("Office"))),
    ]);
    assert_eq!(kept.printer_id, "Office");
    assert_eq!(kept.paper, PaperDraft::Standard(StandardPaper::A4));
    assert_eq!(kept.margin_left, "15");
    assert_eq!(kept.printer_choices.duplex, DuplexMode::LongEdge);
    assert_eq!(kept.printer_choices.copies, 1);

    let moved = again(vec![("Attic", Ok(description("Attic")))]);
    assert_eq!(moved.printer_id, "Attic");
    assert_eq!(moved.paper, PaperDraft::Standard(StandardPaper::Letter));
}

/// While its driver is asked how it lays the page out, the last page stays on
/// the desk and nothing can be printed; the answer to the page as it is now
/// is what makes the job, whatever was asked for before.
#[test]
fn a_page_waits_for_its_printers_answer_with_the_last_one_still_shown() {
    let mut draft = printing_a3();
    let shown = draft.preview_plan.clone().expect("a page is shown");
    draft.printers = Printers::standing_in(vec![("Office", Ok(description("Office")))]);
    draft.orientation = Orientation::Portrait;
    draft.refresh_preview();
    draft.paper = PaperDraft::Standard(StandardPaper::Letter);
    draft.refresh_preview();
    assert!(draft.waits_for_printer() && draft.looks_for_its_printer());
    assert!(draft.printer_job.is_none());
    assert_eq!(draft.error, None);
    assert_eq!(draft.preview_plan.as_ref(), Some(&shown));

    // The first answer is about a page that is no longer set up.
    draft.printers.let_answer();
    assert!(draft.printers.mode_came());
    draft.refresh_preview();
    assert!(draft.waits_for_printer() && draft.printer_job.is_none());
    draft.printers.let_answer();
    assert!(draft.printers.mode_came());
    draft.refresh_preview();
    assert!(!draft.waits_for_printer());
    let job = draft.printer_job.as_ref().expect("the printer has a job");
    assert_eq!(job.selected_paper_id(), "1");
    assert_ne!(draft.preview_plan.as_ref(), Some(&shown));
}

/// The page goes to the printer the system prints on. One that cannot be used
/// is named with why, and leaves the others to choose from.
#[test]
fn a_printer_that_cannot_be_used_says_why_and_leaves_the_others() {
    let mut draft = HardcopyDialogState::default();
    draft
        .open_resolved(
            HardcopyWorkflow::Print,
            sheet(5, SchematicPageSize::A3),
            None,
            LengthUnit::Millimetres,
        )
        .unwrap();
    draft.printers = Printers::standing_in(vec![
        ("Office", Err("it is switched off".to_owned())),
        ("Attic", Ok(description("Attic"))),
    ]);
    draft.take_printer_answers();
    assert_eq!(draft.printer_id, "Office");
    assert_eq!(
        draft.error.as_deref(),
        Some("Office cannot be used: it is switched off")
    );
    assert_eq!(draft.printers.names(), ["Office", "Attic"]);

    draft.ask_printer("Attic");
    draft.take_printer_answers();
    assert!(
        draft.waits_for_printer(),
        "its driver is asked for the page"
    );
    draft.printers.let_answer();
    draft.take_printer_answers();
    assert_eq!(draft.error, None);
    assert!(draft.printer_job.is_some() && draft.preview_plan.is_some());
}

/// What was set in the driver's own window goes with every job of that
/// printer, and with no other's; the way the paper was turned there turns the
/// page.
#[test]
fn what_the_drivers_own_window_set_stays_with_its_printer() {
    let mut draft = printing_a3();
    let office = printer("Office", &["Upper", "Lower"]);
    let set = DriverSettings::new(office.content_digest(), &[7; 300]);
    assert_eq!(draft.page_orientation(), ResolvedOrientation::Landscape);
    draft.choose_printer(
        office.clone(),
        Some((
            PrinterDriverSettingsSuggestion {
                paper_platform_id: Some(9),
                orientation: Some(ResolvedOrientation::Portrait),
                media_source: PrinterMediaSource::AutomaticCompatibleTray,
                resolution_dpi: Some(300),
                duplex: DuplexMode::Off,
                copies: 2,
                collate: false,
            },
            Some(set.clone()),
        )),
    );
    assert_eq!(draft.orientation, Orientation::Portrait);
    draft.printer_choices.copies = 3;
    draft.refresh_preview();
    assert_eq!(draft.printer_choices.on(&office).driver, Some(set.clone()));
    assert_eq!(draft.printer_job.as_ref().unwrap().copies(), 3);

    let lab = printer("Lab", &[]);
    draft.choose_printer(lab.clone(), None);
    assert_eq!(draft.printer_choices.on(&lab).driver, None);
    draft.choose_printer(office.clone(), None);
    assert_eq!(draft.printer_choices.on(&office).driver, Some(set));
}
