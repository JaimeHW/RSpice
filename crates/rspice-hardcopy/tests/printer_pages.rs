//! A printer job takes the memory of one page, however many it has.
//!
//! One test in its own binary, so the allocator it counts with sees only
//! this print.
#![cfg(not(target_arch = "wasm32"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use rspice_hardcopy::render::{HardcopyRenderer, HardcopySceneMetadata, JobLimits};
use rspice_hardcopy::sources::{
    ResolvedHardcopyDocument, ResultsQuickViewPresentation, resolve_results_strips,
};
use rspice_hardcopy_contract::{
    BackgroundMode, ColorMapping, DecorationSetup, DuplexMode, FontPolicy, HardcopyPlan,
    HardcopyPlanId, HardcopyScope, HardcopySetup, Length, Orientation, OutputFormat, PageMargins,
    PageRange, PaperSize, PhysicalPageSetup, PrinterJobSettings, PrinterMediaSource,
    PrinterRasterGeometry, RenderSetup, RenderTarget, ScaleMode, StandardPaper,
};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnAxis, DrawnCurve, DrawnJoin, DrawnPane, DrawnStrip,
};
use rspice_results::run::{SimulationRun, SimulationRunLifecycle};
use rspice_results::waveform::RetainedWaveform;
use rspice_vocabulary::product::{ContentDigest, DatasetId, ProjectId, RunId};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            if size >= layout.size() {
                let live =
                    LIVE.fetch_add(size - layout.size(), Ordering::Relaxed) + size - layout.size();
                PEAK.fetch_max(live, Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(layout.size() - size, Ordering::Relaxed);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The most memory held at once since the last call, above what was held
/// when it was made.
fn peak_since(baseline: usize) -> usize {
    PEAK.load(Ordering::Relaxed).saturating_sub(baseline)
}

fn reset_peak() -> usize {
    let live = LIVE.load(Ordering::Relaxed);
    PEAK.store(live, Ordering::Relaxed);
    live
}

const MEGABYTE: usize = 1 << 20;

fn strip(run: &SimulationRun) -> DrawnStrip {
    let signal = &run.analyses[0].waveforms[0];
    DrawnStrip {
        analysis_id: 1,
        title: "Transient".to_owned(),
        abscissa: DrawnAbscissa {
            quantity: "time".to_owned(),
            unit: "s".to_owned(),
            logarithmic: false,
            window: signal.x.ends().expect("the record has points"),
        },
        lanes: Vec::new(),
        panes: vec![DrawnPane {
            axes: vec![DrawnAxis {
                key: "V".to_owned(),
                unit: "V".to_owned(),
                logarithmic: false,
                range: None,
                curves: vec![DrawnCurve {
                    identity: signal.name.clone(),
                    label: signal.name.clone(),
                    family: None,
                    ink: [0x1f, 0x5f, 0xbf],
                    dash: None,
                    join: DrawnJoin::Line,
                    x: signal.x.clone(),
                    y: signal.y.clone(),
                    sum_of: Vec::new(),
                }],
            }],
        }],
        interpolation: Default::default(),
        cursors: [None; 2],
        markers: Vec::new(),
        notes: Vec::new(),
    }
}

fn resolved_plot() -> ResolvedHardcopyDocument {
    let time = (0..1_000)
        .map(|index| index as f64 * 1.0e-6)
        .collect::<Vec<_>>();
    let value = time.iter().map(|t| (t * 2.0e4).sin()).collect::<Vec<_>>();
    let analysis = AnalysisResult::new(1, AnalysisType::Transient, "Transient", 0.0)
        .with_waveforms(vec![RetainedWaveform::new("V(out)", time, value)]);
    let mut run: SimulationRun = SimulationRun::from_persisted_identity(
        1,
        "Run 1".to_owned(),
        0.0,
        RunId::new(),
        DatasetId::new(),
        None,
        None,
    );
    run.analyses.push(analysis);
    run.lifecycle = SimulationRunLifecycle::Completed;
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(
        r#"{
        "viewer": "Waves",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#,
    )
    .expect("the presentation is well formed");
    resolve_results_strips(
        "printer-pages".to_owned(),
        ProjectId::new(),
        HardcopyScope::ActivePlotDocument,
        &run,
        &presentation,
        &[strip(&run)],
    )
    .expect("the trace resolves")
}

/// The first `pages` Letter pages of `source`, enlarged over more than them,
/// for a printer that cannot print within 4 mm of the paper's edge.
fn plan(source: &ResolvedHardcopyDocument, dpi: u16, pages: u32) -> HardcopyPlan {
    let (width, height) = (u32::from(dpi) * 11, u32::from(dpi) * 17 / 2);
    let margin = u32::from(dpi) * 4 * 10 / 254;
    let geometry = PrinterRasterGeometry::try_new(
        width,
        height,
        margin,
        margin,
        width - 2 * margin,
        height - 2 * margin,
    )
    .unwrap();
    let job = PrinterJobSettings::try_new(
        ContentDigest::from_bytes([7; 32]),
        "1",
        geometry,
        PrinterMediaSource::AutomaticCompatibleTray,
        dpi,
        DuplexMode::Off,
        1,
        false,
    )
    .unwrap();
    let setup = HardcopySetup::try_new(
        PhysicalPageSetup::try_new(
            PaperSize::Standard(StandardPaper::Letter),
            PageMargins::uniform(Length::from_micrometres(10_000)),
            Orientation::Landscape,
        )
        .unwrap(),
        ScaleMode::CustomPercent {
            hundredths_percent: 60_000,
        },
        RenderSetup::try_new(
            RenderTarget::SystemPrinter {
                printer_id: "Printer".to_owned(),
                job,
            },
            OutputFormat::NativePrinter,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, false),
            true,
        )
        .unwrap(),
        DecorationSetup::new(true, true, true),
        source.default_print_mapping().clone(),
    )
    .unwrap()
    .with_page_range(Some(PageRange::try_new(1, pages).unwrap()))
    .unwrap();
    HardcopyPlan::compile_with_id(
        HardcopyPlanId::try_from_uuid(uuid::Uuid::from_u128(4)).unwrap(),
        source.authority().clone(),
        setup,
        source.content_extent(),
    )
    .unwrap()
}

/// Twenty pages are held no longer than one: the peak of the whole job stays
/// with that of its first page.
#[test]
fn a_long_print_takes_the_memory_of_one_page() {
    const DPI: u16 = 150;
    let source = resolved_plot();
    let print = |pages: u32| {
        let plan = plan(&source, DPI, pages);
        assert_eq!(plan.pagination().pages().len(), pages as usize);
        let baseline = reset_peak();
        let job = HardcopyRenderer::printer_pages_resolved(
            &plan,
            &source,
            HardcopySceneMetadata::try_new("V(out)", "RSpice").unwrap(),
            DPI,
            JobLimits::for_machine(Some(8 << 30)),
            || false,
        )
        .expect("the job is made");
        let printed = job
            .pages()
            .flat_map(|page| page.rows().expect("the page is drawn"))
            .filter(|rows| rows.as_ref().is_ok_and(|rows| rows.top() == 0))
            .count();
        assert_eq!(printed, pages as usize);
        peak_since(baseline)
    };
    let (one, twenty) = (print(1), print(20));
    eprintln!(
        "one page {} MB, twenty {} MB",
        one / MEGABYTE,
        twenty / MEGABYTE
    );
    assert!(
        twenty < one + one / 2,
        "one page took {} MB, twenty {} MB",
        one / MEGABYTE,
        twenty / MEGABYTE
    );
}
