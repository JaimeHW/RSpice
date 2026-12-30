//! Tests for hardcopy outcome truthfulness.
//!
//! A receipt must describe what actually happened - the right page count and
//! format, a spool acceptance bound to the device that accepted it, and
//! cancellation and failure as explicit validated outcomes rather than
//! silence.

use super::*;

fn digest(byte: u8) -> ContentDigest {
    ContentDigest::from_bytes([byte; 32])
}

fn printer_geometry() -> PrinterRasterGeometry {
    PrinterRasterGeometry::try_new(10_200, 13_200, 0, 0, 10_200, 13_200).unwrap()
}

fn id(value: u128) -> HardcopyDocumentId {
    HardcopyDocumentId::try_from_uuid(Uuid::from_u128(value)).expect("document id")
}

fn source_with(
    document_id: HardcopyDocumentId,
    kind: HardcopyDocumentKind,
    scope: HardcopyScope,
) -> ActiveHardcopySource {
    ActiveHardcopySource::try_new(
        document_id,
        ObjectRevision::INITIAL,
        digest(0x42),
        "top · schematic",
        kind,
        scope,
    )
    .expect("source")
}

fn source() -> ActiveHardcopySource {
    source_with(
        id(1),
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::CurrentSheet,
    )
}

fn one_to_one_setup() -> HardcopySetup {
    HardcopySetup::try_new(
        PhysicalPageSetup::try_new(
            PaperSize::Standard(StandardPaper::Letter),
            PageMargins::uniform(Length::from_micrometres(10_000)),
            Orientation::Landscape,
        )
        .unwrap(),
        ScaleMode::EngineeringOneToOne,
        RenderSetup::try_new(
            RenderTarget::ExportArtifact,
            OutputFormat::PdfVector,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, true),
            true,
        )
        .unwrap(),
        DecorationSetup::new(false, false, false),
        PrintMappingTable::default(),
    )
    .unwrap()
}

fn printer_job() -> PrinterJobSettings {
    PrinterJobSettings::try_new(
        digest(0x35),
        "paper-1",
        printer_geometry(),
        PrinterMediaSource::AutomaticCompatibleTray,
        1_200,
        DuplexMode::Off,
        1,
        false,
    )
    .unwrap()
}

#[test]
fn decimal_lengths_are_exact_and_unit_typed() {
    assert_eq!(
        Length::parse_decimal("0.25", LengthUnit::Inches).unwrap(),
        Length::from_micrometres(6_350)
    );
    assert_eq!(
        Length::parse_decimal("210", LengthUnit::Millimetres).unwrap(),
        Length::from_micrometres(210_000)
    );
    assert!(Length::parse_decimal("1 in", LengthUnit::Inches).is_err());
    assert!(Length::parse_decimal("-1", LengthUnit::Inches).is_err());
}

#[test]
fn scope_is_checked_against_document_kind() {
    assert!(
        ActiveHardcopySource::try_new(
            id(2),
            ObjectRevision::INITIAL,
            digest(1),
            "waveform",
            HardcopyDocumentKind::PlotOrWorksheet,
            HardcopyScope::ActivePlotDocument,
        )
        .is_ok()
    );
    assert!(matches!(
        ActiveHardcopySource::try_new(
            id(3),
            ObjectRevision::INITIAL,
            digest(1),
            "waveform",
            HardcopyDocumentKind::PlotOrWorksheet,
            HardcopyScope::CurrentSheet,
        ),
        Err(HardcopyError::IncompatibleScope { .. })
    ));
}

#[test]
fn custom_paper_keeps_the_unit_it_was_given_in() {
    let paper = CustomPaper::try_new(
        "Engineering custom 11×17",
        Length::parse_decimal("17", LengthUnit::Inches).unwrap(),
        Length::parse_decimal("11", LengthUnit::Inches).unwrap(),
        LengthUnit::Inches,
    )
    .unwrap();
    assert_eq!(paper.display_unit(), LengthUnit::Inches);
}

#[test]
fn decoration_bands_are_reserved_from_printable_geometry() {
    let plan = HardcopyPlan::compile(
        source(),
        HardcopySetup::default(),
        ContentExtent::try_new(
            Length::from_micrometres(400_000),
            Length::from_micrometres(200_000),
        )
        .unwrap(),
    )
    .unwrap();
    let geometry = plan.pagination().geometry();
    assert_eq!(geometry.orientation(), ResolvedOrientation::Landscape);
    assert_eq!(
        geometry.header_band(),
        Length::from_micrometres(HEADER_BAND_UM)
    );
    assert_eq!(
        geometry.provenance_band(),
        Length::from_micrometres(PROVENANCE_BAND_UM)
    );
    assert!(geometry.content_rect().height < geometry.printable_rect().height);
}

/// A range publishes some of the pages. Each keeps the number and place it
/// has among all of them, the count a header reads is still all of them,
/// and a range past the last page stops at it.
#[test]
fn a_page_range_keeps_each_page_numbered_among_all_of_them() {
    let extent = ContentExtent::try_new(
        Length::from_micrometres(800_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let setup = one_to_one_setup;
    let whole = HardcopyPlan::compile(source(), setup(), extent).unwrap();
    let total = whole.pagination().total_page_count();
    assert!(total >= 3, "the drawing takes {total} pages");
    let ranged = |first, last| {
        let setup = setup()
            .with_page_range(Some(PageRange::try_new(first, last).unwrap()))
            .unwrap();
        HardcopyPlan::compile(source(), setup, extent).unwrap()
    };
    let middle = ranged(2, 3);
    let pages = middle.pagination().pages();
    assert_eq!(
        pages.iter().map(|page| page.number()).collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(
        pages[0].coordinate(),
        whole.pagination().pages()[1].coordinate()
    );
    assert_eq!(middle.pagination().total_page_count(), total);
    let tail = ranged(total, total + 5);
    assert_eq!(
        tail.pagination()
            .pages()
            .iter()
            .map(|page| page.number())
            .collect::<Vec<_>>(),
        [total]
    );
}

#[test]
fn a_page_range_starts_at_page_one_and_runs_forwards() {
    assert!(PageRange::try_new(0, 2).is_err());
    assert!(PageRange::try_new(3, 2).is_err());
    assert!(PageRange::try_new(2, 2).is_ok());
}

#[test]
fn automatic_pagination_is_row_major_with_engineering_coordinates() {
    let setup = one_to_one_setup();
    let plan = HardcopyPlan::compile(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(400_000),
            Length::from_micrometres(100_000),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(plan.pagination().columns(), 2);
    assert_eq!(plan.pagination().rows(), 1);
    assert_eq!(plan.pagination().pages()[0].coordinate(), "A1");
    assert_eq!(plan.pagination().pages()[1].coordinate(), "B1");
    assert_eq!(
        plan.pagination().pages()[1].scaled_content_window().x,
        Length::from_micrometres(259_400)
    );
}

#[test]
fn automatic_orientation_follows_selected_content_aspect() {
    let mut setup = one_to_one_setup();
    setup.physical_page.orientation = Orientation::AutomaticPerPage;
    let portrait = HardcopyPlan::compile(
        source(),
        setup.clone(),
        ContentExtent::try_new(
            Length::from_micrometres(100_000),
            Length::from_micrometres(200_000),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        portrait.pagination().geometry().orientation(),
        ResolvedOrientation::Portrait
    );
    let landscape = HardcopyPlan::compile(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(200_000),
            Length::from_micrometres(100_000),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        landscape.pagination().geometry().orientation(),
        ResolvedOrientation::Landscape
    );
}

#[test]
fn aggregate_sections_preserve_mixed_automatic_page_orientations() {
    let mut setup = one_to_one_setup();
    setup.physical_page.orientation = Orientation::AutomaticPerPage;
    let portrait_extent = ContentExtent::try_new(
        Length::from_micrometres(100_000),
        Length::from_micrometres(200_000),
    )
    .unwrap();
    let landscape_extent = ContentExtent::try_new(
        Length::from_micrometres(200_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let sections = vec![
        HardcopyContentSection::try_new(
            0,
            digest(0x10),
            Length::ZERO,
            Length::ZERO,
            portrait_extent,
            false,
        )
        .unwrap(),
        HardcopyContentSection::try_new(
            1,
            digest(0x11),
            Length::ZERO,
            Length::from_micrometres(205_000),
            landscape_extent,
            true,
        )
        .unwrap(),
    ];
    let plan = HardcopyPlan::compile_with_sections(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(200_000),
            Length::from_micrometres(305_000),
        )
        .unwrap(),
        sections,
    )
    .unwrap();
    assert_eq!(plan.pagination().pages().len(), 2);
    assert_eq!(
        plan.pagination().pages()[0].geometry().orientation(),
        ResolvedOrientation::Portrait
    );
    assert_eq!(
        plan.pagination().pages()[1].geometry().orientation(),
        ResolvedOrientation::Landscape
    );
    assert_eq!(plan.pagination().pages()[0].coordinate(), "S1-A1");
    assert_eq!(plan.pagination().pages()[1].coordinate(), "S2-A1");
    assert_eq!(
        plan.pagination().pages()[1].scaled_content_window().y,
        Length::from_micrometres(205_000)
    );
}

#[test]
fn heterogeneous_aggregate_grids_publish_a_truthful_linear_page_summary() {
    let setup = one_to_one_setup();
    let wide_extent = ContentExtent::try_new(
        Length::from_micrometres(400_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let compact_extent = ContentExtent::try_new(
        Length::from_micrometres(100_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let sections = vec![
        HardcopyContentSection::try_new(
            0,
            digest(0x20),
            Length::ZERO,
            Length::ZERO,
            wide_extent,
            false,
        )
        .unwrap(),
        HardcopyContentSection::try_new(
            1,
            digest(0x21),
            Length::ZERO,
            Length::from_micrometres(105_000),
            compact_extent,
            true,
        )
        .unwrap(),
    ];
    let plan = HardcopyPlan::compile_with_sections(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(400_000),
            Length::from_micrometres(205_000),
        )
        .unwrap(),
        sections,
    )
    .unwrap();
    assert_eq!(plan.pagination().pages().len(), 3);
    assert_eq!(plan.pagination().columns(), 1);
    assert_eq!(plan.pagination().rows(), 3);
    assert_eq!(
        usize::from(plan.pagination().columns()) * usize::from(plan.pagination().rows()),
        plan.pagination().pages().len()
    );
    assert_eq!(
        plan.pagination()
            .pages()
            .iter()
            .map(PreviewPage::coordinate)
            .collect::<Vec<_>>(),
        vec!["S1-A1", "S1-B1", "S2-A1"]
    );
    assert_eq!(
        plan.pagination()
            .pages()
            .iter()
            .map(PreviewPage::section_ordinal)
            .collect::<Vec<_>>(),
        vec![0, 0, 1]
    );
}

#[test]
fn native_automatic_orientation_resolves_from_the_sealed_driver_geometry() {
    let setup = HardcopySetup::try_new(
        PhysicalPageSetup::try_new(
            PaperSize::Standard(StandardPaper::Letter),
            PageMargins::uniform(Length::from_micrometres(10_000)),
            Orientation::AutomaticPerPage,
        )
        .unwrap(),
        ScaleMode::EngineeringOneToOne,
        RenderSetup::try_new(
            RenderTarget::SystemPrinter {
                printer_id: "landscape-driver".to_owned(),
                job: PrinterJobSettings::try_new(
                    digest(0x31),
                    "letter",
                    PrinterRasterGeometry::try_new(792, 612, 0, 0, 792, 612).unwrap(),
                    PrinterMediaSource::AutomaticCompatibleTray,
                    72,
                    DuplexMode::Off,
                    1,
                    false,
                )
                .unwrap(),
            },
            OutputFormat::NativePrinter,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, false),
            true,
        )
        .unwrap(),
        DecorationSetup::new(false, false, false),
        PrintMappingTable::default(),
    )
    .unwrap();
    let sections = vec![
        HardcopyContentSection::try_new(
            0,
            digest(0x32),
            Length::ZERO,
            Length::ZERO,
            ContentExtent::try_new(
                Length::from_micrometres(100_000),
                Length::from_micrometres(200_000),
            )
            .unwrap(),
            false,
        )
        .unwrap(),
        HardcopyContentSection::try_new(
            1,
            digest(0x33),
            Length::ZERO,
            Length::from_micrometres(205_000),
            ContentExtent::try_new(
                Length::from_micrometres(200_000),
                Length::from_micrometres(100_000),
            )
            .unwrap(),
            true,
        )
        .unwrap(),
    ];
    let plan = HardcopyPlan::compile_with_sections(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(200_000),
            Length::from_micrometres(305_000),
        )
        .unwrap(),
        sections,
    )
    .unwrap();
    assert!(
        plan.pagination()
            .pages()
            .iter()
            .all(|page| { page.geometry().orientation() == ResolvedOrientation::Landscape })
    );
}

#[test]
fn render_target_background_and_font_combinations_are_validated() {
    assert!(matches!(
        RenderSetup::try_new(
            RenderTarget::SystemPrinter {
                printer_id: "office-a".to_owned(),
                job: printer_job(),
            },
            OutputFormat::PdfVector,
            ColorMapping::Monochrome,
            BackgroundMode::White,
            FontPolicy::new(true, true),
            true,
        ),
        Err(HardcopyError::IncompatibleRenderTarget)
    ));
    assert!(matches!(
        RenderSetup::try_new(
            RenderTarget::ExportArtifact,
            OutputFormat::Png { dpi: 600 },
            ColorMapping::ScreenColors,
            BackgroundMode::Transparent,
            FontPolicy::new(true, false),
            false,
        ),
        Err(HardcopyError::TransparentBackgroundRequiresVectorExport)
    ));
    assert!(matches!(
        RenderSetup::try_new(
            RenderTarget::ExportArtifact,
            OutputFormat::Png { dpi: 600 },
            ColorMapping::ScreenColors,
            BackgroundMode::White,
            FontPolicy::new(true, true),
            false,
        ),
        Err(HardcopyError::SearchableTextRequiresVectorOutput)
    ));
}

#[test]
fn printer_capability_selection_is_validated_and_plan_authenticated() {
    assert!(matches!(
        PrinterJobSettings::try_new(
            digest(0x35),
            "paper-1",
            printer_geometry(),
            PrinterMediaSource::ManualFeed,
            1_200,
            DuplexMode::LongEdge,
            0,
            false,
        ),
        Err(HardcopyError::InvalidCopyCount(0))
    ));
    assert!(matches!(
        PrinterJobSettings::try_new(
            digest(0x35),
            "paper-1",
            printer_geometry(),
            PrinterMediaSource::Roll {
                width: Length::from_micrometres(25_000),
            },
            1_200,
            DuplexMode::Off,
            1,
            false,
        ),
        Err(HardcopyError::InvalidPrinterRollWidth)
    ));

    let plan_id = HardcopyPlanId::try_from_uuid(Uuid::from_u128(61)).unwrap();
    let extent = ContentExtent::try_new(
        Length::from_micrometres(100_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let native_setup = |resolution_dpi| HardcopySetup {
        render: RenderSetup::try_new(
            RenderTarget::SystemPrinter {
                printer_id: "engineering-printer-04".to_owned(),
                job: PrinterJobSettings::try_new(
                    digest(0x35),
                    "paper-1",
                    printer_geometry(),
                    PrinterMediaSource::NamedTray("Letter / A4 tray".to_owned()),
                    resolution_dpi,
                    DuplexMode::ShortEdge,
                    2,
                    true,
                )
                .unwrap(),
            },
            OutputFormat::NativePrinter,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, false),
            true,
        )
        .unwrap(),
        ..Default::default()
    };
    let high_resolution =
        HardcopyPlan::compile_with_id(plan_id, source(), native_setup(1_200), extent).unwrap();
    let standard_resolution =
        HardcopyPlan::compile_with_id(plan_id, source(), native_setup(600), extent).unwrap();
    assert_ne!(
        high_resolution.content_digest(),
        standard_resolution.content_digest()
    );
}

#[test]
fn per_object_print_mapping_covers_mockup_style() {
    let trace = PrintMappingEntry::try_new(
        PrintObjectIdentity::try_new(
            PrintObjectKind::Trace,
            "trace:v(afe_out)",
            "V(afe_out)",
            "cyan solid · 2 px",
        )
        .unwrap(),
        PrintColor::Black,
        PrintRedundancy::SolidLine {
            width: Length::from_micrometres(350),
        },
        true,
    )
    .unwrap();
    let layer = PrintMappingEntry::try_new(
        PrintObjectIdentity::try_new(
            PrintObjectKind::Layer,
            "layer:m4:drawing",
            "M4 drawing",
            "yellow fill",
        )
        .unwrap(),
        PrintColor::GrayPercent(40),
        PrintRedundancy::CrossHatch {
            line_width: Length::from_micrometres(200),
            spacing: Length::from_micrometres(1_500),
        },
        true,
    )
    .unwrap();
    let table = PrintMappingTable::try_new(vec![trace, layer]).unwrap();
    assert_eq!(table.entries().len(), 2);
    assert!(
        table
            .entries()
            .iter()
            .all(PrintMappingEntry::include_in_legend)
    );
}

/// A page of an aggregate holds a legend for what its own section draws and for what every section
/// does, so a long aggregate leaves each page the height of its drawing.
#[test]
fn a_page_reserves_its_legend_for_what_its_own_section_draws() {
    let entry = |name: String| {
        PrintMappingEntry::try_new(
            PrintObjectIdentity::try_new(PrintObjectKind::Trace, &name, &name, "solid").unwrap(),
            PrintColor::Black,
            PrintRedundancy::SourceStyle,
            true,
        )
        .unwrap()
    };
    let mut entries = vec![entry("shared".to_owned())];
    entries.extend((0..60).map(|number| entry(format!("first {number}")).in_section(0)));
    entries.push(entry("second".to_owned()).in_section(1));
    let base = HardcopySetup::default();
    let setup = HardcopySetup::try_new(
        base.physical_page().clone(),
        base.scale(),
        base.render().clone(),
        DecorationSetup::new(true, false, false),
        PrintMappingTable::try_new(entries).unwrap(),
    )
    .unwrap();
    let side = Length::from_micrometres(100_000);
    let extent = ContentExtent::try_new(side, side).unwrap();
    let section = |ordinal: u32, below: Length| {
        HardcopyContentSection::try_new(
            ordinal,
            digest(0x20 + ordinal as u8),
            Length::ZERO,
            below,
            extent,
            ordinal > 0,
        )
        .unwrap()
    };
    let plan = HardcopyPlan::compile_with_sections(
        source(),
        setup,
        ContentExtent::try_new(side, Length::from_micrometres(200_000)).unwrap(),
        vec![section(0, Length::ZERO), section(1, side)],
    )
    .unwrap();
    let bands: Vec<_> = plan
        .pagination()
        .pages()
        .iter()
        .map(|page| {
            let geometry = page.geometry();
            let reserve = |entries| {
                LegendGrid::reserve(geometry.printable_rect().width, entries)
                    .and_then(LegendGrid::band_height)
                    .unwrap()
            };
            (geometry.legend_band(), [61, 2].map(reserve))
        })
        .collect();
    let [(first, [long, _]), (second, [_, short])] = bands.as_slice() else {
        panic!("a page for each section: {bands:?}")
    };
    assert_eq!((first, second), (long, short));
}

#[test]
fn print_mapping_rejects_duplicate_semantic_objects_and_invalid_physical_styles() {
    let object = PrintObjectIdentity::try_new(
        PrintObjectKind::Trace,
        "trace:v(sensor_p)",
        "V(sensor_p)",
        "green solid · 2 px",
    )
    .unwrap();
    let entry = PrintMappingEntry::try_new(
        object,
        PrintColor::GrayPercent(70),
        PrintRedundancy::DashedLine {
            width: Length::from_micrometres(300),
            dash: Length::from_micrometres(2_000),
            gap: Length::from_micrometres(1_000),
        },
        true,
    )
    .unwrap();
    assert!(matches!(
        PrintMappingTable::try_new(vec![entry.clone(), entry],),
        Err(HardcopyError::DuplicatePrintObjectIdentity { .. })
    ));
    assert!(matches!(
        PrintMappingEntry::try_new(
            PrintObjectIdentity::try_new(
                PrintObjectKind::DrcMarker,
                "drc:blocking",
                "DRC blocking",
                "red marker",
            )
            .unwrap(),
            PrintColor::Black,
            PrintRedundancy::TriangleWithId { size: Length::ZERO },
            true,
        ),
        Err(HardcopyError::InvalidPrintFeatureSize { .. })
    ));
}

#[test]
fn fixed_identity_produces_deterministic_plan_digest() {
    let plan_id = HardcopyPlanId::try_from_uuid(Uuid::from_u128(50)).unwrap();
    let extent = ContentExtent::try_new(
        Length::from_micrometres(400_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let first =
        HardcopyPlan::compile_with_id(plan_id, source(), one_to_one_setup(), extent).unwrap();
    let second =
        HardcopyPlan::compile_with_id(plan_id, source(), one_to_one_setup(), extent).unwrap();
    assert_eq!(first.content_digest(), second.content_digest());
    assert_eq!(first.pagination(), second.pagination());
}

#[test]
fn source_content_identity_is_bound_into_plan_digest() {
    let plan_id = HardcopyPlanId::try_from_uuid(Uuid::from_u128(51)).unwrap();
    let extent = ContentExtent::try_new(
        Length::from_micrometres(100_000),
        Length::from_micrometres(100_000),
    )
    .unwrap();
    let first =
        HardcopyPlan::compile_with_id(plan_id, source(), HardcopySetup::default(), extent).unwrap();
    let mut changed = source();
    changed.content_digest = digest(0x99);
    let second =
        HardcopyPlan::compile_with_id(plan_id, changed, HardcopySetup::default(), extent).unwrap();
    assert_ne!(first.content_digest(), second.content_digest());
}

/// The next print starts from the last one's page and printer, and the next
/// export from the last export's, but neither from its copies or its range of
/// pages. A setup that no longer holds is left out, not refused.
#[test]
fn the_last_setups_of_a_document_are_kept_apart_for_print_and_file() {
    let document = source().document_id();
    let job = PrinterJobSettings {
        copies: 12,
        ..printer_job()
    };
    let to_printer = HardcopySetup {
        render: RenderSetup::try_new(
            RenderTarget::SystemPrinter {
                printer_id: "engineering-printer-04".to_owned(),
                job,
            },
            OutputFormat::NativePrinter,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(false, false),
            false,
        )
        .unwrap(),
        ..one_to_one_setup()
    };
    let mut last = LastHardcopySetups::default();
    last.keep(document, &to_printer);
    last.keep(document, &HardcopySetup::default());

    let read: LastHardcopySetups =
        serde_json::from_value(serde_json::to_value(&last).unwrap()).unwrap();
    assert_eq!(read, last);
    assert_eq!(read.filed(document), Some(&HardcopySetup::default()));
    let printed = read.printed(document).expect("the print is remembered");
    assert_eq!(printed.scale(), to_printer.scale());
    let RenderTarget::SystemPrinter { printer_id, job } = printed.render().target() else {
        panic!("the printer is remembered");
    };
    assert_eq!(printer_id, "engineering-printer-04");
    assert_eq!(job.copies(), 1);

    let mut wire = serde_json::to_value(&last).unwrap();
    let kept = &mut wire[document.to_string()]["printed"]["render"]["target"];
    kept["job"]["copies"] = 0.into();
    let read: LastHardcopySetups = serde_json::from_value(wire).unwrap();
    assert_eq!(read.printed(document), None);
    assert!(read.filed(document).is_some());
}

#[test]
fn a_face_names_its_family_version_and_a_plausible_weight() {
    for (family, weight, version) in [
        ("", 400, "Version 1.1"),
        ("IBM Plex Sans", 400, ""),
        ("IBM Plex Sans", 0, "Version 1.1"),
        ("IBM Plex Sans", 1_001, "Version 1.1"),
    ] {
        assert!(
            HardcopyFace::try_new(
                family,
                weight,
                version,
                digest(1),
                HardcopyFaceSource::Bundled
            )
            .is_err(),
            "{family:?} {weight} {version:?}"
        );
    }
}

#[test]
fn an_export_of_other_pages_or_another_format_is_not_the_plans() {
    let plan = HardcopyPlan::compile(
        source(),
        HardcopySetup::default(),
        ContentExtent::try_new(
            Length::from_micrometres(100_000),
            Length::from_micrometres(100_000),
        )
        .unwrap(),
    )
    .unwrap();
    let wrong_pages =
        HardcopyArtifactIdentity::try_new(digest(1), 100, 99, OutputFormat::PdfVector).unwrap();
    assert!(matches!(
        HardcopyOutcome::ArtifactExported {
            artifact: wrong_pages
        }
        .validate(&plan),
        Err(HardcopyError::ArtifactPageCountMismatch { .. })
    ));
    let wrong_format = HardcopyArtifactIdentity::try_new(
        digest(1),
        100,
        plan.pagination().pages().len() as u32,
        OutputFormat::SvgVector,
    )
    .unwrap();
    assert!(matches!(
        HardcopyOutcome::ArtifactExported {
            artifact: wrong_format
        }
        .validate(&plan),
        Err(HardcopyError::ArtifactFormatMismatch)
    ));
}

#[test]
fn native_spool_acceptance_is_truthful_and_device_bound() {
    let setup = HardcopySetup {
        render: RenderSetup::try_new(
            RenderTarget::SystemPrinter {
                printer_id: "engineering-printer-04".to_owned(),
                job: printer_job(),
            },
            OutputFormat::NativePrinter,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, false),
            true,
        )
        .unwrap(),
        ..Default::default()
    };
    let plan = HardcopyPlan::compile(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(100_000),
            Length::from_micrometres(100_000),
        )
        .unwrap(),
    )
    .unwrap();
    let pages = plan.pagination().pages().len() as u32;
    HardcopyOutcome::SpoolAccepted {
        device_id: "engineering-printer-04".to_owned(),
        job_id: Some("spool-job-813".to_owned()),
        pages_accepted: pages,
        source_artifact_digest: digest(0x81),
    }
    .validate(&plan)
    .unwrap();
    assert!(matches!(
        HardcopyOutcome::SpoolAccepted {
            device_id: "different-printer".to_owned(),
            job_id: Some("spool-job-814".to_owned()),
            pages_accepted: pages,
            source_artifact_digest: digest(0x82),
        }
        .validate(&plan),
        Err(HardcopyError::SpoolDeviceMismatch)
    ));
}

#[test]
fn browser_print_handoff_is_distinct_from_artifact_export() {
    let setup = HardcopySetup {
        render: RenderSetup::try_new(
            RenderTarget::BrowserPrintDialog,
            OutputFormat::BrowserPrintDocument,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, true),
            true,
        )
        .unwrap(),
        ..Default::default()
    };
    let plan = HardcopyPlan::compile(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(100_000),
            Length::from_micrometres(100_000),
        )
        .unwrap(),
    )
    .unwrap();
    let pages = plan.pagination().pages().len() as u32;
    assert!(
        HardcopyOutcome::BrowserPrintNavigationAccepted {
            navigation_id: "browser-print-22".to_owned(),
            pages_accepted: pages,
            source_artifact_digest: digest(0x90),
        }
        .validate(&plan)
        .is_ok()
    );
    let artifact = HardcopyArtifactIdentity::try_new(
        digest(0x91),
        1_000,
        pages,
        OutputFormat::BrowserPrintDocument,
    )
    .unwrap();
    assert!(matches!(
        HardcopyOutcome::ArtifactExported { artifact }.validate(&plan),
        Err(HardcopyError::OutcomeRenderTargetMismatch)
    ));
    assert!(matches!(
        HardcopyOutcome::BrowserPrintNavigationAccepted {
            navigation_id: "browser-print-23".to_owned(),
            pages_accepted: pages + 1,
            source_artifact_digest: digest(0x92),
        }
        .validate(&plan),
        Err(HardcopyError::AcceptedPageCountMismatch { .. })
    ));
    assert!(
        HardcopyOutcome::DesktopPrintHandoffAccepted {
            handoff_id: "desktop-print-24".to_owned(),
            pages_accepted: pages,
            source_artifact_digest: digest(0x93),
        }
        .validate(&plan)
        .is_ok()
    );
}

#[test]
fn a_cancelled_print_is_an_outcome_of_its_plan() {
    let plan = HardcopyPlan::compile(
        source(),
        HardcopySetup::default(),
        ContentExtent::try_new(
            Length::from_micrometres(100_000),
            Length::from_micrometres(100_000),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        HardcopyOutcome::Cancelled {
            phase: CancellationPhase::Rendering,
            pages_completed: 0,
            reason: Some("Cancelled by user".to_owned()),
        }
        .validate(&plan)
        .is_ok()
    );
}

#[test]
fn authored_media_resolves_exact_mixed_sheet_size_and_orientation_per_section() {
    let mut setup = one_to_one_setup();
    setup.physical_page.paper = PaperSize::MatchAuthoredSheets(vec![
        AuthoredSheetMedia::try_new(
            0,
            "ISO A4 portrait",
            Length::from_micrometres(210_000),
            Length::from_micrometres(297_000),
        )
        .unwrap(),
        AuthoredSheetMedia::try_new(
            1,
            "ISO A3 landscape",
            Length::from_micrometres(420_000),
            Length::from_micrometres(297_000),
        )
        .unwrap(),
    ]);
    setup.physical_page.margins = PageMargins::uniform(Length::ZERO);
    setup.physical_page.orientation = Orientation::Portrait;
    let portrait_extent = ContentExtent::try_new(
        Length::from_micrometres(210_000),
        Length::from_micrometres(297_000),
    )
    .unwrap();
    let landscape_extent = ContentExtent::try_new(
        Length::from_micrometres(420_000),
        Length::from_micrometres(297_000),
    )
    .unwrap();
    let sections = vec![
        HardcopyContentSection::try_new(
            0,
            digest(0x12),
            Length::ZERO,
            Length::ZERO,
            portrait_extent,
            false,
        )
        .unwrap(),
        HardcopyContentSection::try_new(
            1,
            digest(0x13),
            Length::ZERO,
            Length::from_micrometres(302_000),
            landscape_extent,
            true,
        )
        .unwrap(),
    ];
    let plan = HardcopyPlan::compile_with_sections(
        source(),
        setup,
        ContentExtent::try_new(
            Length::from_micrometres(420_000),
            Length::from_micrometres(599_000),
        )
        .unwrap(),
        sections,
    )
    .unwrap();
    let pages = plan.pagination().pages();
    assert_eq!(pages.len(), 2);
    assert_eq!(
        pages[0].geometry().physical_size(),
        (
            Length::from_micrometres(210_000),
            Length::from_micrometres(297_000)
        )
    );
    assert_eq!(
        pages[1].geometry().physical_size(),
        (
            Length::from_micrometres(420_000),
            Length::from_micrometres(297_000)
        )
    );
    assert_eq!(
        pages[0].geometry().orientation(),
        ResolvedOrientation::Portrait
    );
    assert_eq!(
        pages[1].geometry().orientation(),
        ResolvedOrientation::Landscape
    );
}

#[test]
fn schematic_output_inclusion_contract_round_trips_and_is_required() {
    let base = HardcopySetup::default();
    let schematic = SchematicHardcopySetup::new(
        SchematicHardcopyExtent::CompleteSchematicContent,
        OutsideSheetContentPolicy::ExtendOutput,
        true,
        false,
        true,
        false,
        true,
    );
    let setup = HardcopySetup::try_new_with_schematic(
        base.physical_page().clone(),
        base.scale(),
        base.render().clone(),
        base.decorations().clone(),
        schematic,
        base.print_mapping().clone(),
    )
    .unwrap();

    let mut encoded = serde_json::to_value(&setup).unwrap();
    assert_eq!(
        encoded["schematic"]["outside_content"],
        serde_json::json!("extend-output")
    );
    assert_eq!(
        serde_json::from_value::<HardcopySetup>(encoded.clone()).unwrap(),
        setup
    );

    encoded.as_object_mut().unwrap().remove("schematic");
    assert!(serde_json::from_value::<HardcopySetup>(encoded).is_err());
}

#[test]
fn an_authored_sheet_prints_as_the_page_itself_at_one_to_one() {
    let millimetres = |value: u64| Length::from_micrometres(value * 1_000);
    let setup = HardcopySetup::for_authored_sheets(vec![
        AuthoredSheetMedia::try_new(0, "ISO A4 portrait", millimetres(210), millimetres(297))
            .unwrap(),
        AuthoredSheetMedia::try_new(1, "ISO A3 landscape", millimetres(420), millimetres(297))
            .unwrap(),
    ])
    .unwrap();
    // The title block identifies the sheet, so no band repeats it; a plot
    // keeps all three.
    let bands = |setup: &HardcopySetup| {
        let decorations = setup.decorations();
        [
            decorations.includes_header(),
            decorations.includes_legends(),
            decorations.includes_provenance(),
        ]
    };
    assert_eq!(bands(&setup), [false; 3]);
    assert_eq!(bands(&HardcopySetup::default()), [true; 3]);
    let sheet = setup.schematic();
    assert!(sheet.includes_border() && sheet.includes_title_block() && sheet.includes_zones());
    assert!(!sheet.includes_paper());

    let sections = vec![
        HardcopyContentSection::try_new(
            0,
            digest(0x12),
            Length::ZERO,
            Length::ZERO,
            ContentExtent::try_new(millimetres(210), millimetres(297)).unwrap(),
            false,
        )
        .unwrap(),
        HardcopyContentSection::try_new(
            1,
            digest(0x13),
            Length::ZERO,
            millimetres(302),
            ContentExtent::try_new(millimetres(420), millimetres(297)).unwrap(),
            true,
        )
        .unwrap(),
    ];
    let plan = HardcopyPlan::compile_with_sections(
        source(),
        setup,
        ContentExtent::try_new(millimetres(420), millimetres(599)).unwrap(),
        sections,
    )
    .unwrap();
    let pages = plan.pagination().pages();
    assert_eq!(pages.len(), 2);
    for (page, (width, height)) in pages.iter().zip([(210, 297), (420, 297)]) {
        let (width, height) = (millimetres(width), millimetres(height));
        let geometry = page.geometry();
        assert_eq!(geometry.physical_size(), (width, height));
        assert_eq!(
            geometry.content_rect(),
            PageRect {
                x: Length::ZERO,
                y: Length::ZERO,
                width,
                height,
            },
            "the drawing takes the whole page"
        );
        assert_eq!(
            [
                geometry.header_band(),
                geometry.legend_band(),
                geometry.provenance_band()
            ],
            [Length::ZERO; 3]
        );
        assert_eq!(page.scale(), ScaleRatio::new(1, 1).unwrap());
    }
}
