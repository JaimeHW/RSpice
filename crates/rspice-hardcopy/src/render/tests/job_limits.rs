//! What a job is charged for, and what it is refused for.

use super::*;

/// `sheets` Letter sheets of `lines` lines each, as one job.
fn sheets(format: OutputFormat, sheets: u32, lines: u64) -> (HardcopyPlan, HardcopyScene) {
    let (width, height, gap) = (200_000_u64, 100_000_u64, 5_000_u64);
    let top = |sheet: u32| Length::from_micrometres(u64::from(sheet) * (height + gap));
    let whole = extent(width, u64::from(sheets) * (height + gap) - gap);
    let sections = (0..sheets)
        .map(|sheet| {
            HardcopyContentSection::try_new(
                sheet,
                digest(0x10),
                Length::ZERO,
                top(sheet),
                extent(width, height),
                sheet != 0,
            )
            .unwrap()
        })
        .collect();
    let plan = HardcopyPlan::compile_with_id_and_sections(
        HardcopyPlanId::try_from_uuid(Uuid::from_u128(0x31)).unwrap(),
        source(),
        setup(format, true),
        whole,
        sections,
    )
    .unwrap();
    let stroke = StrokeStyle::try_new(
        SemanticColor::Foreground,
        Length::from_micrometres(250),
        StrokePattern::Solid,
        None,
    )
    .unwrap();
    let mut scene = HardcopyScene::try_new(
        whole,
        HardcopySceneMetadata::try_new("Sheets", "RSpice").unwrap(),
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    for sheet in 0..sheets {
        let primitive_start = scene.primitives.len();
        scene.primitives.extend((0..lines).map(|line| {
            let x = Length::from_micrometres(line * width / lines);
            let y = top(sheet).micrometres();
            ScenePrimitive::Line {
                from: ScenePoint::new(x, Length::from_micrometres(y + 1_000)),
                to: ScenePoint::new(x, Length::from_micrometres(y + height - 1_000)),
                stroke,
            }
        }));
        scene.aggregate_sections.push(AggregateSection {
            ordinal: sheet,
            legend: (0, 0),
            source_key: format!("sheet-{sheet}"),
            display_name: format!("Sheet {sheet}"),
            content_digest: digest(0x10),
            origin: ScenePoint::new(Length::ZERO, top(sheet)),
            extent: extent(width, height),
            page_break_before: sheet != 0,
            primitive_start,
            primitive_end: scene.primitives.len(),
        });
    }
    (plan, scene)
}

/// A hundred dense sheets cost a hundred times one of them, not a hundred
/// times the whole drawing, so they fit even a browser's fixed budget.
#[test]
fn each_sheet_is_charged_for_its_own_drawing() {
    let weighed = |count: u32| {
        let (plan, scene) = sheets(OutputFormat::PdfVector, count, 2_000);
        let pages = plan.pagination().pages().iter().collect::<Vec<_>>();
        assert_eq!(pages.len(), count as usize);
        validate_render_budget(
            &plan,
            &scene,
            &pages,
            Held::EveryPage,
            None,
            JobLimits::Fixed,
        )
    };
    weighed(1).unwrap();
    weighed(100).unwrap();
}

/// A long table is one drawing over many pages. Each page carries the rows it
/// shows, and every row is on a page.
#[test]
fn a_page_of_a_long_table_carries_its_own_rows() {
    let rows = 600_u64;
    let content = extent(150_000, rows * 5_000 + 5_000);
    let texts = (0..rows)
        .map(|row| ScenePrimitive::Text {
            origin: ScenePoint::new(
                Length::from_micrometres(5_000),
                Length::from_micrometres(row * 5_000 + 5_000),
            ),
            text: format!("row {row}."),
            font: SceneFont::Sans,
            size: Length::from_micrometres(3_000),
            color: SemanticColor::Foreground,
            anchor: TextAnchor::Start,
            rotation: SceneTextRotation::Upright,
        })
        .collect();
    let scene = HardcopyScene::try_new(
        content,
        HardcopySceneMetadata::try_new("Table", "RSpice").unwrap(),
        texts,
        Vec::new(),
    )
    .unwrap();
    let plan = plan(OutputFormat::PdfVector, content, true);
    let pages = plan.pagination().pages();
    assert!(pages.len() > 10, "{} pages", pages.len());
    let carried = pages
        .iter()
        .map(|page| {
            page_primitives(&scene, page)
                .unwrap()
                .into_iter()
                .map(|primitive| match primitive {
                    ScenePrimitive::Text { text, .. } => text.clone(),
                    other => panic!("only text was drawn: {other:?}"),
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert!(carried.iter().all(|page| page.len() < 60));
    let every_row = carried
        .iter()
        .flatten()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(every_row.len(), rows as usize);

    let pdf = HardcopyRenderer::render(&plan, &scene).unwrap();
    let parsed = ParsedPdf::load_mem(pdf.single_part().unwrap().bytes()).unwrap();
    let last = pages.len() as u32;
    let text = parsed.extract_text(&[last]).unwrap();
    assert!(text.contains("row 599."), "{text}");
    assert!(!text.contains("row 1."), "{text}");
}

/// On a machine that says its memory, a job is refused for that memory alone,
/// with what it needs and what there is.
#[test]
fn a_job_is_weighed_against_the_machines_memory() {
    let content = extent(100_000, 60_000);
    let compiled = plan(OutputFormat::Png { dpi: 600 }, content, false);
    let ceiling = |bytes| {
        max_raster_dpi(
            &compiled,
            OutputFormat::Png { dpi: 600 },
            JobLimits::Memory(bytes),
        )
    };
    // 93.5 square inches of Letter at eight bytes a pixel.
    assert_eq!(ceiling(128 << 30), Some(MAX_RASTER_DPI));
    assert_eq!(ceiling(4 << 30), Some(2_396));
    assert_eq!(ceiling(256 << 20), Some(599));

    assert_eq!(JobLimits::for_machine(None), JobLimits::Fixed);
    assert_eq!(
        JobLimits::for_machine(Some(16 << 30)),
        JobLimits::Memory(8 << 30)
    );
    let refusal = JobLimits::Memory(1 << 30)
        .admit_raster(300_000_000, 300_000_000, 8)
        .unwrap_err()
        .to_string();
    assert_eq!(
        refusal,
        "this job needs 2.2 GB of memory at once, and this computer can give it 1.0 GB. \
         Print or export fewer pages at a time, or choose a lower resolution"
    );
}

/// A page too large to be drawn whole on the machine comes in pieces from its
/// top down, and they are the page.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_very_large_printer_page_comes_in_pieces() {
    // A0 at 600 dpi on 8 GB, and A3 on the same machine.
    let limits = JobLimits::for_machine(Some(8 << 30));
    assert!(limits.printer_rows_at_once(19_866) < 28_087);
    assert!(limits.printer_rows_at_once(9_921) >= 7_016);

    let content = extent(500_000, 100_000);
    let plan = plan(OutputFormat::NativePrinter, content, true);
    let job = |limits| PrinterPages::prepare(&plan, scene(content), 72, limits, || false).unwrap();
    let (whole, parted) = (job(JobLimits::Fixed), job(JobLimits::Memory(4 << 20)));
    for (whole, parted) in whole.pages().zip(parted.pages()) {
        let pieces = parted
            .rows()
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(pieces.len() > 2, "{} pieces", pieces.len());
        let mut next = 0;
        for piece in &pieces {
            assert_eq!(piece.top(), next);
            next += piece.height();
        }
        assert_eq!((pieces[0].width(), next), parted.size());
        let pieces = pieces.iter().flat_map(PrinterRows::rgba);
        assert!(pieces.eq(printed(whole).rgba()));
    }
}

/// The driver prints nothing outside its printable rectangle, so a page whose
/// ink reaches past it is refused as the job is made, before any page is
/// sent, on whichever side it reaches. The planned margin does not decide it:
/// the same page prints on a rectangle that stops exactly at its ink.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn ink_in_the_printers_margin_is_found_as_the_job_is_made() {
    let content = extent(500_000, 100_000);
    let base = setup(OutputFormat::NativePrinter, true);
    let (width, height) = (792_u32, 612_u32);
    let job = |left: u32, top: u32, right: u32, bottom: u32| {
        let geometry = rspice_hardcopy_contract::PrinterRasterGeometry::try_new(
            width,
            height,
            left,
            top,
            width - left - right,
            height - top - bottom,
        )
        .unwrap();
        let job = PrinterJobSettings::try_new(
            digest(0x44),
            "paper-letter",
            geometry,
            PrinterMediaSource::AutomaticCompatibleTray,
            72,
            DuplexMode::Off,
            1,
            false,
        )
        .unwrap();
        let render = base.render();
        let setup = HardcopySetup::try_new(
            base.physical_page().clone(),
            base.scale(),
            RenderSetup::try_new(
                RenderTarget::SystemPrinter {
                    printer_id: "test-printer".to_owned(),
                    job,
                },
                OutputFormat::NativePrinter,
                render.color_mapping(),
                BackgroundMode::White,
                render.fonts(),
                true,
            )
            .unwrap(),
            DecorationSetup::new(true, true, true),
            base.print_mapping().clone(),
        )
        .unwrap();
        HardcopyRenderer::printer_pages(&plan_from_setup(setup, content), &scene(content), 72)
    };
    let mut ink = [u32::MAX; 4];
    for page in job(0, 0, 0, 0).unwrap().pages() {
        let page = printed(page);
        for (index, pixel) in (0_u32..).zip(page.rgba().chunks_exact(4)) {
            if pixel[..3] != [255; 3] {
                let (x, y) = (index % width, index / width);
                let near = [x, y, width - 1 - x, height - 1 - y];
                for (side, distance) in ink.iter_mut().zip(near) {
                    *side = (*side).min(distance);
                }
            }
        }
    }
    let [left, top, right, bottom] = ink;
    assert!(ink.iter().all(|distance| *distance > 0), "{ink:?}");
    job(left, top, right, bottom).expect("the margins stop at the ink");
    for side in 0..4 {
        let mut margins = ink;
        margins[side] += 1;
        let [left, top, right, bottom] = margins;
        match job(left, top, right, bottom) {
            Err(HardcopyRenderError::InkInPrinterMargin(shortfall)) => {
                let micrometres = |pixels: u32| (u64::from(pixels) * 25_400).div_ceil(72);
                assert_eq!(shortfall.margin_um(), micrometres(margins[side]));
                assert_eq!(shortfall.ink_um(), micrometres(ink[side]));
            }
            other => panic!("side {side} was not refused for its ink: {other:?}"),
        }
    }
}

/// A cancelled job stops at its next page.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_cancelled_printer_job_stops_at_its_next_page() {
    let (plan, scene) = aggregate_plan_and_scene(OutputFormat::NativePrinter);
    let asked = std::cell::Cell::new(0);
    let stopped = PrinterPages::prepare(&plan, scene, 72, JobLimits::Fixed, || {
        asked.set(asked.get() + 1);
        asked.get() == 2
    });
    assert!(matches!(stopped, Err(HardcopyRenderError::Cancelled)));
    assert_eq!(asked.get(), 2);
}

/// A desktop prints as many sheets together as the design has, each on its
/// own page.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_set_of_eighty_sheets_prints_as_one_job() {
    let sheets = (0..80_u128)
        .map(|sheet| {
            resolved_blank_schematic_with_identity(
                &SchematicSheetFormat::default(),
                &format!("sheet-{sheet}"),
                0x8000 + sheet,
                &format!("Sheet {}", sheet + 1),
            )
        })
        .collect::<Vec<_>>();
    let members = sheets
        .iter()
        .map(|sheet| {
            HardcopySourceSetMember::try_new(
                sheet.source_key(),
                sheet.authority().display_name(),
                sheet.authority().document_id(),
                sheet.authority().revision(),
                sheet.authority().content_digest(),
                HardcopyScope::CurrentSheet,
            )
            .unwrap()
        })
        .collect();
    let set = HardcopySourceSet::try_new(
        HardcopyDocumentId::try_from_uuid(Uuid::from_u128(0x5180)).unwrap(),
        ObjectRevision::INITIAL,
        "Eighty sheets",
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::AllSheetsOrPanes,
        members,
    )
    .unwrap();
    let mut sheets = sheets.into_iter();
    let source = resolve_hardcopy_source_set_with(&set, |_| Ok(sheets.next().unwrap())).unwrap();
    let schematic = SchematicHardcopySetup::default();
    let plan = HardcopyPlan::compile_with_sections(
        source.authority().clone(),
        setup_with_schematic_output(OutputFormat::PdfVector, schematic),
        source.content_extent_for_setup(schematic).unwrap(),
        source.hardcopy_sections_for_setup(schematic).unwrap(),
    )
    .unwrap();
    let pdf = HardcopyRenderer::render_resolved(
        &plan,
        &source,
        resolved_metadata(),
        JobLimits::for_machine(Some(8 << 30)),
    )
    .unwrap();
    let parsed = ParsedPdf::load_mem(pdf.single_part().unwrap().bytes()).unwrap();
    assert_eq!(parsed.get_pages().len(), 80);
}
