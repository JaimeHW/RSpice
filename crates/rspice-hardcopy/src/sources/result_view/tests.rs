use super::*;
use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnAxis, DrawnCurve, DrawnJoin, DrawnLane, DrawnLevel, DrawnNote,
    DrawnNoteAnchor, DrawnPane, DrawnSpan, DrawnStrip,
};
use rspice_results::eye_fold::{EyeClockSignal, EyeFold, EyeTimebase};
use rspice_results::fft::settings::{SpectrumAmplitude, SpectrumSampling, SpectrumWindow};
use rspice_results::harmonic_spectrum::lines::CoefficientLine;
use rspice_results::run::SimulationRunLifecycle;

#[test]
fn quick_view_binding_requires_one_successful_terminal_analysis_and_valid_controls() {
    let analysis =
        AnalysisResult::new(7, AnalysisType::Transient, "Transient", 0.0).with_waveforms(vec![
            RetainedWaveform::new("V(out)", vec![0.0, 1.0], vec![2.0, 3.0]),
        ]);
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
    assert!(matches!(
        RetainedQuickViewSource::try_new(&run, 7, |_| true),
        Err(HardcopySourceError::UnretainedResult(_))
    ));
    run.lifecycle = SimulationRunLifecycle::Completed;
    assert!(matches!(
        RetainedQuickViewSource::try_new(&run, 8, |_| true),
        Err(HardcopySourceError::UnretainedResult(_))
    ));
    assert!(RetainedQuickViewSource::try_new(&run, 7, |_| true).is_ok());
    // Schema 8 controls written before the service extraction. Optional overlay
    // and histogram viewport/measurement fields retain their original defaults.
    let legacy = r#"{
        "viewer": "Waves",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#;
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(legacy).unwrap();
    assert!(matches!(
        resolve_results_strips(
            "stack".to_owned(),
            ProjectId::new(),
            HardcopyScope::Selection,
            &run,
            &presentation,
            &[]
        ),
        Err(HardcopySourceError::UnsupportedScope(
            HardcopyScope::Selection
        ))
    ));
    let project = ProjectId::new();
    let mut strip = strip_of(vec![axis(
        "V",
        vec![curve("V(out)", BLUE, &[0.0, 1.0], &[2.0, 3.0])],
    )]);
    strip.abscissa.window = (0.0, 1.0);
    let resolve = |presentation: &ResultsQuickViewPresentation| {
        resolve_results_strips(
            "retained-wave".to_owned(),
            project,
            HardcopyScope::ActivePlotDocument,
            &run,
            presentation,
            std::slice::from_ref(&strip),
        )
    };
    let resolved = resolve(&presentation).unwrap();
    let HardcopySemanticDocument::Plot(plot) = resolved.semantic_document() else {
        panic!("expected plot")
    };
    assert_eq!(
        plot.traces[0].source_samples,
        vec![
            (0.0f64.to_bits(), 2.0f64.to_bits()),
            (1.0f64.to_bits(), 3.0f64.to_bits())
        ]
    );
    let mut encoded = serde_json::to_value(&presentation).unwrap();
    encoded["histogram_x"] = serde_json::json!([2.0, 1.0]);
    let invalid = serde_json::from_value(encoded).unwrap();
    assert!(matches!(
        resolve(&invalid),
        Err(HardcopySourceError::InvalidPreparedWorkerSnapshot(_))
    ));

    run.analyses[0].success = false;
    assert!(matches!(
        RetainedQuickViewSource::try_new(&run, 7, |_| true),
        Err(HardcopySourceError::UnretainedResult(_))
    ));
    run.analyses[0].success = true;
    run.analyses.push(run.analyses[0].clone());
    assert!(matches!(
        RetainedQuickViewSource::try_new(&run, 7, |_| true),
        Err(HardcopySourceError::AmbiguousRetainedAnalysis(7))
    ));
    run.analyses.pop();
    run.analyses[0].waveforms[0] = RetainedWaveform::new("V(out)", vec![0.0, 1.0], vec![2.0]);
    assert!(matches!(
        RetainedQuickViewSource::try_new(&run, 7, |_| true),
        Err(HardcopySourceError::InvalidVisualizationSource(_))
    ));
}

/// The S-parameter sheet prints each coefficient it draws in dB, as ADS
/// prints dB(S(i,j)), and leaves the phase and noise columns off its one
/// ordinate.
#[test]
fn the_s_parameter_sheet_prints_its_coefficients_in_decibels() {
    let coefficient = |name: &str, magnitude: [f64; 2]| {
        RetainedWaveform::new(format!("|{name}|"), vec![1.0e9, 2.0e9], magnitude.to_vec())
            .with_complex_components(name, magnitude.to_vec(), vec![0.0, 0.0])
    };
    let analysis =
        AnalysisResult::new(3, AnalysisType::SParameter, "SP", 0.0).with_waveforms(vec![
            coefficient("S11", [0.5, 0.25]),
            coefficient("S21", [10.0, 1.0]),
            RetainedWaveform::new("phase(S21)", vec![1.0e9, 2.0e9], vec![0.0, 0.0]),
            RetainedWaveform::new("F", vec![1.0e9, 2.0e9], vec![1.5, 1.6]),
        ]);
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
    let source = RetainedQuickViewSource::try_new(&run, 3, |_| true).unwrap();
    let plot = quick_network_plot(
        &source,
        &RetainedQuickViewOverlay::default(),
        ReaderUnits::default(),
    )
    .unwrap();
    let labels = plot
        .traces
        .iter()
        .map(|trace| trace.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["|S11| (dB)", "|S21| (dB)"]);
    let decibels = |trace: &SemanticPlotTrace| {
        trace
            .source_samples
            .iter()
            .map(|(_, y)| f64::from_bits(*y))
            .collect::<Vec<_>>()
    };
    let s21 = decibels(&plot.traces[1]);
    assert!(
        (s21[0] - 20.0).abs() < 1e-12 && s21[1].abs() < 1e-12,
        "{s21:?}"
    );
    let s11 = decibels(&plot.traces[0]);
    assert!((s11[0] - 20.0 * 0.5f64.log10()).abs() < 1e-12, "{s11:?}");
}

/// A coefficient that is zero at a frequency has no decibels there and is a
/// gap in its curve, as on the sheet; one that is zero throughout, as the S12
/// of an ideal isolator is, is left off and the rest still print.
#[test]
fn an_s_parameter_of_zero_is_a_gap_and_not_a_refused_page() {
    let frequency = vec![1.0e9, 2.0e9, 3.0e9];
    let coefficient = |name: &str, magnitude: [f64; 3]| {
        RetainedWaveform::new(format!("|{name}|"), frequency.clone(), magnitude.to_vec())
            .with_complex_components(name, magnitude.to_vec(), vec![0.0; 3])
    };
    let printed = |waveforms| {
        let analysis =
            AnalysisResult::new(3, AnalysisType::SParameter, "SP", 0.0).with_waveforms(waveforms);
        let run = completed(analysis);
        let source = RetainedQuickViewSource::try_new(&run, 3, |_| true).unwrap();
        quick_network_plot(
            &source,
            &RetainedQuickViewOverlay::default(),
            ReaderUnits::default(),
        )
    };
    let plot = printed(vec![
        coefficient("S11", [0.5, 0.0, 0.25]),
        coefficient("S12", [0.0; 3]),
        coefficient("S21", [1.0, 1.0, 1.0]),
    ])
    .unwrap();
    let labels = plot
        .traces
        .iter()
        .map(|trace| trace.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["|S11| (dB)", "|S21| (dB)"]);
    assert_eq!(plot.traces[0].paths.len(), 2, "the line breaks at 2 GHz");
    assert!(printed(vec![coefficient("S12", [0.0; 3])]).is_err());
}

/// A completed run of one analysis.
fn completed(analysis: AnalysisResult) -> SimulationRun {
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
    run
}

/// The words a printed plot states its axes in: the abscissa's caption, and
/// for each strip, top to bottom, the value on its top tick.
fn stated_axes(plot: &SemanticPlot) -> (Vec<String>, Vec<String>) {
    let captions = plot
        .captions
        .iter()
        .map(|caption| caption.text.clone())
        .collect();
    let tops = plot
        .frames
        .iter()
        .map(|frame| {
            plot.axis_ticks
                .iter()
                .filter(|tick| {
                    tick.axis == SemanticAxisKind::Vertical
                        && !tick.label.is_empty()
                        && (frame.minimum.y_um..=frame.maximum.y_um).contains(&tick.start.y_um)
                })
                .min_by_key(|tick| tick.start.y_um)
                .map(|tick| tick.label.clone())
                .unwrap_or_default()
        })
        .collect();
    (captions, tops)
}

/// A spectrum prints with the window the sheet took it with, a Kaiser
/// window's own β included, and states it with the record and resolution.
#[test]
fn a_printed_spectrum_keeps_and_states_the_sheets_window() {
    use rspice_results::fft::window::{KaiserBeta, WindowFunction};
    let time = (0..4_096)
        .map(|index| f64::from(index) * 1.0e-6)
        .collect::<Vec<_>>();
    let values = time.iter().map(|t| (t * 6.0e4).sin()).collect::<Vec<_>>();
    let run = completed(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient", 0.0)
            .with_waveforms(vec![RetainedWaveform::new("V(out)", time, values)]),
    );
    let presentation = ResultsQuickViewPresentation::try_new(
        ResultViewer::Fft,
        RetainedQuickViewOverlays::default(),
        QuickHistogramSettings {
            x: None,
            y: None,
            selected: 0,
            measurement: None,
            bin_count: 20,
            custom_range: false,
            custom_min: 0.0,
            custom_max: 1.0,
            mode: rspice_results::histogram::HistogramDisplayMode::Count,
        },
    )
    .and_then(|presentation| {
        presentation.with_spectrum(QuickSpectrum {
            settings: SpectrumSettings {
                source: Some("V(out)".to_owned()),
                window: SpectrumWindow::Kaiser,
                kaiser_beta: 12.0,
                amplitude: SpectrumAmplitude::Peak,
                ..SpectrumSettings::default()
            },
            ..QuickSpectrum::default()
        })
    })
    .unwrap();
    let restored: ResultsQuickViewPresentation =
        serde_json::from_slice(&serde_json::to_vec(&presentation).unwrap()).unwrap();
    assert_eq!(
        restored.spectrum.settings.window_function(),
        WindowFunction::Kaiser(KaiserBeta::new(12.0).unwrap())
    );
    let source = RetainedQuickViewSource::try_new(&run, 1, |_| true).unwrap();
    let plot = quick_fft_plot(&restored, &source).unwrap();
    let settings = plot
        .captions
        .iter()
        .find(|caption| caption.text.starts_with("Kaiser"))
        .map(|caption| caption.text.clone())
        .unwrap_or_default();
    assert!(
        settings.starts_with("Kaiser \u{3b2} 12 \u{b7} peak \u{b7} ")
            && settings.contains(" samples \u{b7} RBW "),
        "{settings}"
    );
}

/// The polar page reads as the sheet: angles signed about 0°, and the
/// sheet's rings fitted to the locus, each named up the 90° spoke.
#[test]
fn a_printed_polar_reads_its_angles_and_rings_as_the_sheet() {
    let frequency = vec![1.0, 10.0, 100.0];
    let run = completed(
        AnalysisResult::new(2, AnalysisType::Ac, "AC", 0.0).with_waveforms(vec![
            RetainedWaveform::new("V(out)", frequency, vec![7.3, 5.0, 1.0])
                .with_complex_components("V(out)", vec![7.3, 0.0, -1.0], vec![0.0, 5.0, 0.0]),
        ]),
    );
    let source = RetainedQuickViewSource::try_new(&run, 2, |_| true).unwrap();
    let plot = quick_polar_plot(&source).unwrap();
    let captions = plot
        .captions
        .iter()
        .map(|caption| caption.text.as_str())
        .collect::<Vec<_>>();
    for label in [
        "0\u{b0}",
        "90\u{b0}",
        "180\u{b0}",
        "\u{2212}90\u{b0}",
        "\u{2212}150\u{b0}",
    ] {
        assert!(captions.contains(&label), "{label} in {captions:?}");
    }
    assert!(!captions.contains(&"210\u{b0}"), "{captions:?}");
    // A peak of 7.3 is ruled in four rings of 2, as the sheet rules it, not
    // out to 10.
    for ring in ["2", "4", "6", "8"] {
        assert!(captions.contains(&ring), "{ring} in {captions:?}");
    }
    assert!(!captions.contains(&"10"), "{captions:?}");
}

/// A stored series a page needs whole is asked of the reader service, as the
/// sheets ask, and is the series the store holds.
#[test]
fn a_stored_source_is_asked_of_the_reader_service() {
    use rspice_results::waveform::{
        ColumnSource, Read, ReadService, ReadValue, StoredWindow, WindowLead, perform, read_through,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Asked(AtomicUsize);
    impl ReadService for Asked {
        fn request(
            &self,
            _run: u64,
            values: &WaveformValues,
            x: &WaveformValues,
            read: Read,
        ) -> Option<ReadValue> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(perform(values, x, read))
        }
    }
    struct Column(Vec<f64>);
    impl ColumnSource for Column {
        fn name(&self) -> &str {
            "column"
        }
        fn store(&self) -> String {
            "run.rsr".to_owned()
        }
        fn rows(&self) -> u64 {
            self.0.len() as u64
        }
        fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
            let first = usize::try_from(first).map_err(|error| error.to_string())?;
            out.copy_from_slice(&self.0[first..first + out.len()]);
            Ok(())
        }
    }
    let stored = |values: &[f64]| {
        WaveformValues::stored(
            std::sync::Arc::new(Column(values.to_vec())),
            StoredWindow {
                first: 0,
                rows: values.len() as u64,
                lead: WindowLead::None,
            },
        )
        .unwrap()
    };
    static SERVICE: Asked = Asked(AtomicUsize::new(0));
    let (time, level) = ([0.0, 1.0, 2.0], [3.0, 4.0, 5.0]);
    let mut waveform = RetainedWaveform::new("V(out)", time.to_vec(), level.to_vec());
    waveform.x = stored(&time);
    waveform.y = stored(&level);
    let (x, y) = read_through(&SERVICE, || whole_pair(&waveform)).unwrap();
    assert_eq!((&x[..], &y[..]), (&time[..], &level[..]));
    assert_eq!(SERVICE.0.load(Ordering::SeqCst), 2);
}

/// A polar locus of a stored sweep is asked of the reader service a column
/// at a time, and no stored column is read on the thread that prints it.
#[test]
fn a_printed_polar_asks_the_reader_service_for_a_stored_locus() {
    use rspice_results::waveform::column_work::ColumnWork;
    use rspice_results::waveform::{
        ColumnSource, Read, ReadService, ReadValue, StoredWindow, WindowLead, perform, read_through,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Reads on a thread of its own, as the service does.
    struct Asked(AtomicUsize);
    impl ReadService for Asked {
        fn request(
            &self,
            _run: u64,
            values: &WaveformValues,
            x: &WaveformValues,
            read: Read,
        ) -> Option<ReadValue> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::thread::scope(|scope| scope.spawn(|| perform(values, x, read)).join().ok())
        }
    }
    struct Column(Vec<f64>);
    impl ColumnSource for Column {
        fn name(&self) -> &str {
            "column"
        }
        fn store(&self) -> String {
            "run.rsr".to_owned()
        }
        fn rows(&self) -> u64 {
            self.0.len() as u64
        }
        fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
            let first = usize::try_from(first).map_err(|error| error.to_string())?;
            out.copy_from_slice(&self.0[first..first + out.len()]);
            Ok(())
        }
    }
    let stored = |values: &[f64]| {
        WaveformValues::stored(
            std::sync::Arc::new(Column(values.to_vec())),
            StoredWindow {
                first: 0,
                rows: values.len() as u64,
                lead: WindowLead::None,
            },
        )
        .unwrap()
    };
    static SERVICE: Asked = Asked(AtomicUsize::new(0));
    let (real, imaginary) = ([7.3, 0.0, -1.0], [0.0, 5.0, 0.0]);
    let mut waveform = RetainedWaveform::new("V(out)", vec![1.0, 10.0, 100.0], vec![7.3, 5.0, 1.0])
        .with_complex_components("V(out)", real.to_vec(), imaginary.to_vec());
    let complex = waveform.complex.as_mut().unwrap();
    (complex.real, complex.imag) = (stored(&real), stored(&imaginary));
    let run = completed(
        AnalysisResult::new(2, AnalysisType::Ac, "AC", 0.0).with_waveforms(vec![waveform]),
    );
    let source = RetainedQuickViewSource::try_new(&run, 2, |_| true).unwrap();
    let before = ColumnWork::read();
    let plot = read_through(&SERVICE, || quick_polar_plot(&source)).unwrap();
    let work = before.since();
    assert_eq!(
        (work.stored_views, work.stored_reads),
        (0, 0),
        "a stored column was read on the thread that prints"
    );
    assert_eq!(SERVICE.0.load(Ordering::SeqCst), 2);
    let printed = real
        .iter()
        .zip(&imaginary)
        .map(|(re, im)| (re.to_bits(), im.to_bits()))
        .collect::<Vec<_>>();
    assert_eq!(plot.traces[0].source_samples, printed);
}

/// The words on pages of tables, in the order they are set.
fn words_on(pages: &[HardcopySemanticDocument]) -> Vec<&str> {
    let items = pages.iter().flat_map(|page| match page {
        HardcopySemanticDocument::ResultSummary(page) => page.items.as_slice(),
        _ => &[],
    });
    items
        .flat_map(|item| match item {
            LaidSummary::Title { text, .. } | LaidSummary::TableTitle { text, .. } => {
                vec![text.as_str()]
            }
            LaidSummary::Row { cells, .. } => cells
                .iter()
                .flat_map(|cell| &cell.lines)
                .map(String::as_str)
                .collect(),
        })
        .collect()
}

/// A table sheet prints the tables it showed under the analysis's name,
/// and never tables read off another analysis.
#[test]
fn a_table_sheet_prints_the_tables_it_showed() {
    let table = SemanticTable {
        title: "2 rows".to_owned(),
        columns: vec!["Row".to_owned(), "V(out)".to_owned()],
        rows: vec![
            vec!["0".to_owned(), "0.000 V".to_owned()],
            vec!["1".to_owned(), "1.000 V".to_owned()],
        ],
    };
    let shown = |analysis_id| QuickSheetReading {
        analysis_id,
        tables: vec![table.clone()],
        figures: Vec::new(),
    };
    let pages = table_pages(ResultViewer::Table, (2, "TRAN"), &shown(Some(2)));
    assert_eq!(pages.len(), 1);
    assert_eq!(
        words_on(&pages),
        [
            "TRAN", "2 rows", "Row", "V(out)", "0", "0.000 V", "1", "1.000 V"
        ]
    );
    for elsewhere in [shown(Some(3)), QuickSheetReading::default()] {
        assert!(table_pages(ResultViewer::Table, (2, "TRAN"), &elsewhere).is_empty());
    }
}

/// The tables a sheet shows beside its plot print after it, each page on a
/// sheet of its own that says which of them it is.
#[test]
fn the_tables_beside_a_plot_print_after_it() {
    let run = completed(AnalysisResult::new(5, AnalysisType::Noise, "NOISE", 0.0));
    let strip = DrawnStrip {
        analysis_id: 5,
        title: "Noise".to_owned(),
        ..strip_of(vec![axis(
            "V",
            vec![curve("onoise", [1, 2, 3], &[0.0, 1.0], &[1.0, 2.0])],
        )])
    };
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(
        r#"{
        "viewer": "NoiseContrib",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#,
    )
    .unwrap();
    let presentation = presentation
        .with_sheet_reading(QuickSheetReading {
            analysis_id: Some(5),
            tables: vec![SemanticTable {
                title: "Contributors".to_owned(),
                columns: vec!["Device".to_owned(), "Share (%)".to_owned()],
                rows: vec![vec!["R1".to_owned(), "97.5".to_owned()]],
            }],
            figures: Vec::new(),
        })
        .unwrap();
    let resolved = crate::sources::resolve_results_strips(
        "noise".to_owned(),
        ProjectId::new(),
        HardcopyScope::ActivePlotDocument,
        &run,
        &presentation,
        &[strip],
    )
    .unwrap();
    let HardcopySemanticDocument::Aggregate(pages) = resolved.semantic_document() else {
        panic!("the plot and its table are two pages")
    };
    let [plot, table] = pages.children.as_slice() else {
        panic!("{} pages", pages.children.len())
    };
    assert!(matches!(*plot.document, HardcopySemanticDocument::Plot(_)));
    assert!(
        plot.display_name.ends_with("(1 of 2)"),
        "{}",
        plot.display_name
    );
    assert!(
        table.display_name.ends_with("(2 of 2)"),
        "{}",
        table.display_name
    );
    assert_eq!(
        words_on(std::slice::from_ref(&*table.document)),
        ["Noise", "Contributors", "Device", "Share (%)", "R1", "97.5"]
    );
}

/// A table too long for one page prints as the print dialog plans it: a
/// page to a sheet.
#[test]
fn a_long_printed_table_prints_a_page_to_a_sheet() {
    use crate::render::{HardcopyRenderer, HardcopySceneMetadata, JobLimits};
    use rspice_hardcopy_contract::{
        BackgroundMode, ColorMapping, DecorationSetup, FontPolicy, HardcopyPlan, HardcopySetup,
        Length, Orientation, OutputFormat, PageMargins, PaperSize, PhysicalPageSetup, RenderSetup,
        RenderTarget, ScaleMode, StandardPaper,
    };
    let run = completed(
        AnalysisResult::new(2, AnalysisType::Transient, "TRAN", 0.0).with_waveforms(vec![
            RetainedWaveform::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0]),
        ]),
    );
    let source = RetainedQuickViewSource::try_new(&run, 2, |_| true).unwrap();
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(
        r#"{
        "viewer": "Table",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#,
    )
    .unwrap();
    let presentation = presentation
        .with_sheet_reading(QuickSheetReading {
            analysis_id: Some(2),
            tables: vec![SemanticTable {
                title: "200 rows".to_owned(),
                columns: vec!["Row".to_owned(), "V(out)".to_owned()],
                rows: (0..200)
                    .map(|row| vec![row.to_string(), format!("{row}.000 mV")])
                    .collect(),
            }],
            figures: Vec::new(),
        })
        .unwrap();
    let resolved = resolve_results_quick_view_parts(
        "table".to_owned(),
        ProjectId::new(),
        HardcopyScope::ActivePlotDocument,
        &source,
        &presentation,
    )
    .unwrap();
    let setup = HardcopySetup::try_new(
        PhysicalPageSetup::try_new(
            PaperSize::Standard(StandardPaper::Letter),
            PageMargins::uniform(Length::from_micrometres(10_000)),
            Orientation::Landscape,
        )
        .unwrap(),
        ScaleMode::FitPrintableArea,
        RenderSetup::try_new(
            RenderTarget::ExportArtifact,
            OutputFormat::PdfVector,
            ColorMapping::PrintSafeEngineeringPalette,
            BackgroundMode::White,
            FontPolicy::new(true, true),
            true,
        )
        .unwrap(),
        DecorationSetup::new(true, true, true),
        resolved.default_print_mapping().clone(),
    )
    .unwrap();
    let sections = resolved
        .hardcopy_sections_for_setup(setup.schematic())
        .unwrap();
    assert!(sections.len() > 1, "{} sections", sections.len());
    let extent = resolved
        .content_extent_for_setup(setup.schematic())
        .unwrap();
    let plan = HardcopyPlan::compile_with_sections(
        resolved.authority().clone(),
        setup,
        extent,
        sections.clone(),
    )
    .unwrap();
    let publication = HardcopyRenderer::render_resolved(
        &plan,
        &resolved,
        HardcopySceneMetadata::try_new("Table", "RSpice tests").unwrap(),
        JobLimits::Fixed,
    )
    .unwrap();
    let pdf = lopdf::Document::load_mem(publication.single_part().unwrap().bytes()).unwrap();
    assert_eq!(pdf.get_pages().len(), sections.len());
}

/// The figures a card shows print on one line, and a name the card gives
/// twice running reads once, with both its readings.
#[test]
fn a_cards_figures_print_on_one_line() {
    let figures = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, reading)| ((*name).to_owned(), (*reading).to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fact_row(&figures(&[
            ("Fundamental", "1.000 kHz"),
            ("THD", "0.1230 %"),
            ("THD", "\u{2212}58.20 dB"),
        ]))
        .as_deref(),
        Some("Fundamental 1.000 kHz \u{b7} THD 0.1230 %, \u{2212}58.20 dB")
    );
    assert_eq!(
        fact_row(&figures(&[
            ("THD", "No harmonics"),
            ("THD", "No harmonics")
        ]))
        .as_deref(),
        Some("THD No harmonics")
    );
    assert_eq!(fact_row(&[]), None);
}

/// Data at 1 ns a bit, ten samples to the bit, each edge halfway 0.05 ns
/// before a bit ends, and a clock that rises 0.45 ns into every bit.
fn data_and_clock() -> SimulationRun {
    let bits = b"1011000111010010111101010011001011011000";
    let level = |high: bool| if high { 1.0 } else { 0.0 };
    let time = (0..400)
        .map(|sample| f64::from(sample) * 0.1e-9)
        .collect::<Vec<_>>();
    let data = (0..400).map(|sample| level(bits[sample / 10] == b'1'));
    let clock = (0..400).map(|sample| level(sample % 10 >= 5));
    completed(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient", 0.0).with_waveforms(vec![
            RetainedWaveform::new("V(other)", time.clone(), vec![0.25; 400]),
            RetainedWaveform::new("V(clk)", time.clone(), clock.collect::<Vec<_>>()),
            RetainedWaveform::new("V(data)", time, data.collect::<Vec<_>>()),
        ]),
    )
}

/// The eye of V(data) printed as `fold` folds it.
fn printed_eye(fold: EyeFold) -> Result<SemanticPlot, HardcopySourceError> {
    let run = data_and_clock();
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(
        r#"{
        "viewer": "Eye",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#,
    )
    .unwrap();
    let presentation = presentation
        .with_eye(
            EyeFold {
                source: Some("V(data)".to_owned()),
                ..fold
            },
            RetainedQuickViewport::default(),
        )
        .unwrap();
    let source = RetainedQuickViewSource::try_new(&run, 1, |_| true).unwrap();
    quick_eye_plot(&presentation, &source)
}

/// An eye folded at the data's own period has every edge at one place in the
/// bit. The page puts it where the sheet's fold does: half a bit in for a
/// recovered period, 0.95 less 0.25 for a stated one from 0.25 ns on, and
/// for the clock, whose acquisitions start 0.3 ns after it rises, 0.95 less
/// 0.75.
#[test]
fn a_printed_eye_is_folded_as_its_sheet_folds_it() {
    let recovered = EyeFold::default();
    let stated = EyeFold {
        timebase: EyeTimebase::Explicit {
            unit_interval: 1.0e-9,
        },
        offset: Some(0.25e-9),
        ..EyeFold::default()
    };
    let clocked = EyeFold {
        offset: Some(0.3e-9),
        clock: Some(EyeClockSignal {
            signal: "V(clk)".to_owned(),
            threshold: 0.5,
        }),
        ..EyeFold::default()
    };
    for (fold, expected) in [(recovered, 0.5), (stated, 0.7), (clocked, 0.2)] {
        let plot = printed_eye(fold.clone()).unwrap();
        assert!(plot.traces.len() > 30, "{fold:?}: {}", plot.traces.len());
        let mut edges = 0;
        for (x, y) in plot.traces.iter().flat_map(|trace| &trace.source_samples) {
            let (x, y) = (f64::from_bits(*x), f64::from_bits(*y));
            if (0.2..0.8).contains(&y) {
                edges += 1;
                let at = x.rem_euclid(1.0);
                assert!((at - expected).abs() < 0.06, "{fold:?}: an edge at {at}");
            }
        }
        assert!(edges > 30, "{fold:?}: {edges}");
    }
}

/// An eye its sheet cannot fold is refused in the sheet's words.
#[test]
fn a_printed_eye_that_does_not_fold_says_why() {
    let missing = EyeFold {
        clock: Some(EyeClockSignal {
            signal: "V(strobe)".to_owned(),
            threshold: 0.5,
        }),
        ..EyeFold::default()
    };
    let refusal = printed_eye(missing).unwrap_err();
    assert!(
        matches!(&refusal, HardcopySourceError::InvalidVisualizationSource(reason)
            if reason == "The clock signal V(strobe) is not in this result"),
        "{refusal}"
    );
}

/// A 1 V sine at 16 384 Hz over 4096 samples 2\u{207b}\u{b2}\u{2070} s apart, cut into two records of
/// 2048, each a whole number of its periods and each padded to twice its
/// length. Its power is 0.5 V\u{b2} in one bin of 512 Hz, so its density stands
/// 10 log(0.5/512) = \u{2212}30.10 dB over 1 V/\u{221a}Hz, and the bins are 256 Hz apart
/// from the first above DC to half the sample rate. Without a density, a
/// logarithmic axis or a zoom, the page runs to eleven times the sine's
/// frequency, and zoomed it holds the zoom.
#[test]
fn a_printed_spectrum_is_taken_and_drawn_by_its_sheets_settings() {
    let step = 2.0_f64.powi(-20);
    let time = (0..=4096)
        .map(|sample| f64::from(sample) * step)
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|t| (std::f64::consts::TAU * 16_384.0 * t).sin())
        .collect::<Vec<_>>();
    let run = completed(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient", 0.0)
            .with_waveforms(vec![RetainedWaveform::new("V(out)", time, values)]),
    );
    let source = RetainedQuickViewSource::try_new(&run, 1, |_| true).unwrap();
    let printed = |settings: SpectrumSettings, window: RetainedQuickViewport| {
        let presentation: ResultsQuickViewPresentation = serde_json::from_str(
            r#"{
            "viewer": "Fft",
            "histogram_selected": 0, "histogram_bin_count": 20,
            "histogram_custom_range": false, "histogram_custom_min": 0.0,
            "histogram_custom_max": 1.0, "histogram_mode": "count"
        }"#,
        )
        .unwrap();
        let presentation = presentation
            .with_spectrum(QuickSpectrum { settings, window })
            .unwrap();
        quick_fft_plot(&presentation, &source).unwrap()
    };
    let samples = |plot: &SemanticPlot, trace: usize| {
        plot.traces[trace]
            .source_samples
            .iter()
            .map(|(x, y)| (f64::from_bits(*x), f64::from_bits(*y)))
            .collect::<Vec<_>>()
    };
    let whole = SpectrumSettings {
        window: SpectrumWindow::Rectangular,
        sampling: SpectrumSampling::Count(4096),
        ..SpectrumSettings::default()
    };

    let density = printed(
        SpectrumSettings {
            averages: 2,
            padding: 2,
            scale: SpectrumScale::Psd,
            log_frequency: true,
            phase: true,
            ..whole.clone()
        },
        RetainedQuickViewport::default(),
    );
    let level = samples(&density, 0);
    let (at, peak) = level
        .iter()
        .copied()
        .fold((0.0, f64::NEG_INFINITY), |best, point| {
            if point.1 > best.1 { point } else { best }
        });
    assert_eq!(at, 16_384.0);
    assert!((peak + 30.103).abs() < 0.01, "{peak}");
    assert_eq!(level[0].0, 256.0);
    assert_eq!(level.last().unwrap().0, 524_288.0);
    let labels = density.traces.iter().map(|trace| trace.label.as_str());
    assert_eq!(labels.collect::<Vec<_>>(), ["V(out)", "phase(V(out))"]);
    let states = |plot: &SemanticPlot, text: &str| {
        let captions = plot.captions.iter().map(|caption| &caption.text);
        let ticks = plot.axis_ticks.iter().map(|tick| &tick.label);
        captions.chain(ticks).any(|stated| stated.contains(text))
    };
    assert!(states(&density, "dBV/\u{221a}Hz"));
    assert!(states(&density, "2 averages \u{b7} padding \u{d7}2"));

    // How far across the frame the tone's peak stands.
    let peak_stands = |plot: &SemanticPlot| {
        let points = plot.traces[0].paths.iter().flatten();
        let peak = points.min_by_key(|point| point.y_um).unwrap();
        (peak.x_um - PLOT_INSET_UM) as f64 / PlotArea::PAGE.plot_width as f64
    };
    // Eleven times the tone's frequency fit the width until it is zoomed.
    let plain = printed(whole.clone(), RetainedQuickViewport::default());
    let at = peak_stands(&plain);
    assert!((at - 1.0 / 11.0).abs() < 1.0e-4, "{at}");
    let zoomed = printed(
        whole,
        RetainedQuickViewport {
            x: Some((10_000.0, 20_000.0)),
            y: Some((-60.0, 0.0)),
        },
    );
    let at = peak_stands(&zoomed);
    assert!((at - 0.6384).abs() < 1.0e-4, "{at}");
    assert!(!states(&zoomed, "\u{2212}80"));
}

const BLUE: [u8; 3] = [0x1f, 0x5f, 0xbf];
const RED: [u8; 3] = [0xb0, 0x30, 0x20];

fn curve(label: &str, ink: [u8; 3], x: &[f64], y: &[f64]) -> DrawnCurve {
    DrawnCurve {
        identity: label.to_owned(),
        label: label.to_owned(),
        family: None,
        ink,
        dash: None,
        join: DrawnJoin::Line,
        x: x.to_vec().into(),
        y: y.to_vec().into(),
        sum_of: Vec::new(),
    }
}

fn axis(unit: &str, curves: Vec<DrawnCurve>) -> DrawnAxis {
    DrawnAxis {
        key: unit.to_owned(),
        unit: unit.to_owned(),
        logarithmic: false,
        range: None,
        curves,
    }
}

/// A strip over 0 to 2 ms of one pane for each of `axes`.
fn strip_of(axes: Vec<DrawnAxis>) -> DrawnStrip {
    DrawnStrip {
        analysis_id: 1,
        title: "Transient".to_owned(),
        abscissa: DrawnAbscissa {
            quantity: "time".to_owned(),
            unit: "s".to_owned(),
            logarithmic: false,
            window: (0.0, 2.0e-3),
        },
        lanes: Vec::new(),
        panes: axes
            .into_iter()
            .map(|axis| DrawnPane { axes: vec![axis] })
            .collect(),
        interpolation: Default::default(),
        cursors: [None; 2],
        markers: Vec::new(),
        notes: Vec::new(),
    }
}

fn on_paper(strip: &DrawnStrip) -> SemanticPlot {
    on_paper_in(strip, ReaderUnits::default())
}

fn on_paper_in(strip: &DrawnStrip, units: ReaderUnits) -> SemanticPlot {
    let overlay = RetainedQuickViewOverlay::of_strip(strip).unwrap();
    let mut pages = strip_plots(ResultViewer::Waves, strip, &overlay, units).unwrap();
    assert_eq!(pages.len(), 1);
    pages.remove(0)
}

fn heights(trace: &SemanticPlotTrace) -> Vec<i64> {
    let points = trace.paths.iter().flatten();
    points.map(|point| point.y_um).collect()
}

const MS: [f64; 3] = [0.0, 1.0e-3, 2.0e-3];

/// A strip prints as its sheet draws it: a pane for each unit under one ruler, its unit on its
/// top value; every curve in the ink the sheet gives it and named as its legend names it, a
/// calculated one with the others; and the note pinned to a pane in that pane.
#[test]
fn a_strip_prints_each_pane_with_its_curves_in_their_inks_and_its_note() {
    let mut strip = strip_of(vec![
        axis(
            "V",
            vec![
                curve("V(out)", BLUE, &MS, &[0.0, 1.0, 2.0]),
                curve("V(in)-V(out)", RED, &MS, &[2.0, 1.0, 0.0]),
            ],
        ),
        axis("A", vec![curve("I(R1)", BLUE, &MS, &[0.0, 1.0e-3, 2.0e-3])]),
    ]);
    strip.notes = vec![DrawnNote {
        id: 9,
        text: "ripple".to_owned(),
        anchor: DrawnNoteAnchor::Place {
            axis: "A".to_owned(),
            x_fraction: 0.5,
            y_fraction: 0.5,
        },
    }];
    let plot = on_paper(&strip);
    let (captions, tops) = stated_axes(&plot);
    assert!(
        captions.iter().any(|caption| caption == "TIME \u{b7} s"),
        "{captions:?}"
    );
    assert_eq!(plot.frames.len(), 2);
    assert!(tops[0].ends_with('V'), "{tops:?}");
    assert!(tops[1].ends_with("mA"), "{tops:?}");
    let keys: Vec<_> = plot.traces.iter().map(|trace| trace.key_label()).collect();
    assert_eq!(keys, ["V(out)", "V(in)-V(out)", "I(R1)"]);
    let inks: Vec<_> = plot
        .traces
        .iter()
        .map(|trace| trace.look.as_ref().map(|look| look.ink))
        .collect();
    assert_eq!(inks, [Some(BLUE), Some(RED), Some(BLUE)]);
    for (trace, frame) in plot.traces.iter().zip([0, 0, 1]) {
        let frame = plot.frames[frame];
        assert!(
            heights(trace)
                .iter()
                .all(|y| (frame.minimum.y_um..=frame.maximum.y_um).contains(y))
        );
    }
    let [note] = plot.annotations.as_slice() else {
        panic!("one note: {:?}", plot.annotations)
    };
    assert_eq!(note.lines, ["ripple"]);
    let at = note.words.y_um;
    assert!((plot.frames[1].minimum.y_um..plot.frames[1].maximum.y_um).contains(&at));
}

/// Any note and any name a saved document keeps prints: a note as long as
/// one may be stands whole inside its plot on as many lines as it takes,
/// whether it is pinned to a place at the edge or led off a point there.
#[test]
fn a_note_as_long_as_a_document_keeps_prints_whole_inside_its_plot() {
    use rspice_results::visualization_document::{
        MAX_ANNOTATION_TEXT_BYTES, MAX_VISUALIZATION_LABEL_BYTES,
    };
    let name = "n".repeat(MAX_VISUALIZATION_LABEL_BYTES);
    let mut strip = strip_of(vec![axis(
        "V",
        vec![curve(&name, BLUE, &MS, &[0.0, 1.0, 2.0])],
    )]);
    let sentence = "The output settles late because of the load. ";
    let anchors = [
        DrawnNoteAnchor::Place {
            axis: "V".to_owned(),
            x_fraction: 0.98,
            y_fraction: 0.98,
        },
        DrawnNoteAnchor::Point {
            axis: "V".to_owned(),
            x: MS[2],
            y: 2.0,
        },
    ];
    for repeats in [1, 5, MAX_ANNOTATION_TEXT_BYTES / sentence.len()] {
        let text = sentence.repeat(repeats);
        strip.notes = anchors
            .iter()
            .enumerate()
            .map(|(id, anchor)| DrawnNote {
                id: id as u64,
                text: text.clone(),
                anchor: anchor.clone(),
            })
            .collect();
        let plot = on_paper(&strip);
        let frame = plot.frames[0];
        assert_eq!(plot.annotations.len(), 2);
        for note in &plot.annotations {
            assert_eq!(note.lines.join(" "), text.trim());
            let below = note.leading_um * (note.lines.len() as u64 - 1);
            let last = note.words.y_um + below as i64;
            assert!(note.words.y_um - note.size_um as i64 >= frame.minimum.y_um);
            assert!(last < frame.maximum.y_um, "{repeats}: {last}");
            assert!(note.words.x_um > frame.minimum.x_um);
            for line in &note.lines {
                let width = set_width(rspice_fonts::Role::Sans, line, note.size_um);
                assert!(note.words.x_um + (width as i64) < frame.maximum.x_um);
            }
        }
        assert!(plot.annotations[0].led_from.is_none());
        let leader = plot.annotations[1].led_from.expect("a point's note is led");
        assert!(leader.point.x_um > plot.annotations[1].words.x_um);
    }
}

/// A pane the reader set to decades from 1 mV to 1 kV keeps them: 1 V, three decades up of six,
/// stands halfway. A frequency the reader set to a linear axis is ruled on one.
#[test]
fn a_strip_keeps_the_scales_and_the_range_its_reader_set() {
    let mut strip = strip_of(vec![DrawnAxis {
        logarithmic: true,
        range: Some((1.0e-3, 1.0e3)),
        ..axis("V", vec![curve("V(out)", BLUE, &MS, &[1.0; 3])])
    }]);
    let plot = on_paper(&strip);
    let frame = plot.frames[0];
    let middle = i64::midpoint(frame.minimum.y_um, frame.maximum.y_um);
    for y in heights(&plot.traces[0]) {
        assert!((y - middle).abs() <= 1, "{y} against {middle}");
    }
    assert_eq!(plot.x_scale, AxisScale::Linear);
    strip.abscissa.logarithmic = true;
    strip.abscissa.window = (1.0e-3, 2.0e-3);
    assert_eq!(on_paper(&strip).x_scale, AxisScale::Logarithmic);
}

/// Two axes on one pane: 2 V and 2 mA each reach the top of the frame, and the second axis is
/// valued at its right.
#[test]
fn a_pane_of_two_axes_reads_each_curve_on_its_own() {
    let rise = |top: f64| [0.0, top / 2.0, top];
    let mut strip = strip_of(vec![axis(
        "V",
        vec![curve("V(out)", BLUE, &MS, &rise(2.0))],
    )]);
    strip.panes[0].axes.push(DrawnAxis {
        key: "V \u{b7} A".to_owned(),
        ..axis("A", vec![curve("I(R1)", RED, &MS, &rise(2.0e-3))])
    });
    let plot = on_paper(&strip);
    let first = heights(&plot.traces[0]);
    assert_eq!(first, heights(&plot.traces[1]));
    let right: Vec<_> = plot
        .axis_ticks
        .iter()
        .filter(|tick| tick.axis == SemanticAxisKind::Secondary && !tick.label.is_empty())
        .collect();
    assert!(!right.is_empty());
    assert!(right.iter().all(|tick| tick.ink == Some(RED)));
    let keys: Vec<_> = plot.traces.iter().map(|trace| trace.key_label()).collect();
    assert_eq!(keys, ["V(out) (V)", "I(R1) (A)"]);
}

/// A hundred trials the sheet draws in one ink are one entry of the key and a hundred lines.
#[test]
fn a_family_of_one_ink_is_one_entry_of_the_key() {
    let trials = (0..100)
        .map(|trial| DrawnCurve {
            identity: format!("trial {trial}"),
            family: Some("V(out) \u{b7} 100 trials".to_owned()),
            ..curve(
                &format!("V(out) \u{b7} trial {}", trial + 1),
                BLUE,
                &MS,
                &[0.0, f64::from(trial), 1.0],
            )
        })
        .collect();
    let plot = on_paper(&strip_of(vec![axis("V", trials)]));
    let [family] = plot.traces.as_slice() else {
        panic!("{} entries", plot.traces.len())
    };
    assert_eq!(family.key_label(), "V(out) \u{b7} 100 trials");
    assert_eq!(family.paths.len(), 100);
}

/// A clock low to 1 ms and high after it stands in a row over the pane, at the bottom of the
/// row and then at its top, and a bus shows its word.
#[test]
fn digital_lanes_stand_over_the_panes() {
    let mut strip = strip_of(vec![axis("V", vec![curve("V(out)", BLUE, &MS, &MS)])]);
    let span = |from: f64, to: f64, level: DrawnLevel| DrawnSpan { from, to, level };
    strip.lanes = vec![
        DrawnLane {
            label: "clk".to_owned(),
            ink: RED,
            spans: vec![
                span(0.0, 1.0e-3, DrawnLevel::Low),
                span(1.0e-3, 2.0e-3, DrawnLevel::High),
            ],
        },
        DrawnLane {
            label: "count[3:0]".to_owned(),
            ink: RED,
            spans: vec![span(0.0, 2.0e-3, DrawnLevel::Word("A".to_owned()))],
        },
    ];
    let plot = on_paper(&strip);
    assert_eq!(plot.frames.len(), 2);
    let (lanes, pane) = (plot.frames[0], plot.frames[1]);
    assert!(lanes.maximum.y_um < pane.minimum.y_um);
    let middle = i64::midpoint(lanes.minimum.y_um, lanes.maximum.y_um);
    let clock = heights(&plot.traces[0]);
    assert!(
        clock.iter().all(|y| *y < middle),
        "the first row: {clock:?}"
    );
    assert!(clock.first() > clock.last(), "it rises: {clock:?}");
    let words: Vec<_> = plot
        .captions
        .iter()
        .filter(|caption| caption.anchor == SemanticCaptionAnchor::Row)
        .map(|caption| caption.text.as_str())
        .collect();
    // The key names a lane in full where its row has no room to.
    assert_eq!(words, ["clk", "\u{2026}nt[3:0]", "A"]);
    assert_eq!(plot.traces[1].key_label(), "count[3:0]");
    let beside: Vec<_> = plot
        .traces
        .iter()
        .filter_map(|trace| trace.look)
        .map(|look| look.named_beside)
        .collect();
    assert_eq!(beside[..2], [true, false]);
    assert!(beside[2..].iter().all(|named| !named), "{beside:?}");
}

/// One strip is a page; a hundred strips are a hundred, in the sheet's order.
#[test]
fn each_strip_is_a_page() {
    let run = completed(AnalysisResult::new(
        1,
        AnalysisType::Transient,
        "Transient",
        0.0,
    ));
    let presentation: ResultsQuickViewPresentation = serde_json::from_str(
        r#"{
        "viewer": "Waves",
        "histogram_selected": 0, "histogram_bin_count": 20,
        "histogram_custom_range": false, "histogram_custom_min": 0.0,
        "histogram_custom_max": 1.0, "histogram_mode": "count"
    }"#,
    )
    .unwrap();
    let strips: Vec<_> = (1..=100)
        .map(|id| DrawnStrip {
            analysis_id: id,
            title: format!("Transient {id}"),
            ..strip_of(vec![axis("V", vec![curve("V(out)", BLUE, &MS, &MS)])])
        })
        .collect();
    let resolve = |strips: &[DrawnStrip]| {
        resolve_results_strips(
            "strips".to_owned(),
            ProjectId::new(),
            HardcopyScope::ActivePlotDocument,
            &run,
            &presentation,
            strips,
        )
        .unwrap()
    };
    let one = resolve(&strips[..1]);
    assert!(matches!(
        one.semantic_document(),
        HardcopySemanticDocument::Plot(_)
    ));
    assert_eq!(
        one.authority().display_name(),
        "Waves \u{b7} Run 1 \u{b7} Transient 1"
    );
    let all = resolve(&strips);
    let HardcopySemanticDocument::Aggregate(pages) = all.semantic_document() else {
        panic!("a page for each strip")
    };
    assert_eq!(pages.children.len(), 100);
}

/// A level in decibels prints as a dot on a stem from the foot of its axis, one under the foot as
/// neither, and a phase on a stem from zero over the quarters of a turn.
#[test]
fn a_printed_spectrum_stands_its_lines_on_the_foot_of_their_axis() {
    let lines = |join: DrawnJoin, y: &[f64]| {
        let dots = DrawnCurve {
            join: DrawnJoin::Points,
            family: Some("V(out)".to_owned()),
            ..curve("V(out)", BLUE, &MS, y)
        };
        let stems = DrawnCurve {
            identity: "stems".to_owned(),
            join,
            ..dots.clone()
        };
        vec![stems, dots]
    };
    let mut levels = axis(
        "dBm",
        lines(DrawnJoin::StemsFromFoot, &[-200.0, 10.0, -20.0]),
    );
    levels.range = Some((-50.0, 20.0));
    let mut phase = axis("\u{b0}", lines(DrawnJoin::Stems, &[0.0, 90.0, -90.0]));
    phase.range = Some((-180.0, 180.0));
    let plot = on_paper(&strip_of(vec![levels, phase]));

    assert_eq!(plot.traces.len(), 2, "each signal is named once");
    let frame = |at: usize| {
        let frame = &plot.frames[at];
        (frame.minimum.y_um as f64, frame.maximum.y_um as f64)
    };
    let height = |at: usize, share: f64| {
        let (top, bottom) = frame(at);
        (bottom - share * (bottom - top)).round() as i64
    };
    let spans = |at: usize| -> Vec<(i64, i64)> {
        let stems = plot.traces[at].paths.iter().filter(|path| path.len() == 2);
        stems.map(|path| (path[0].y_um, path[1].y_um)).collect()
    };
    let near = |found: Vec<(i64, i64)>, wanted: &[(i64, i64)]| {
        assert_eq!(found.len(), wanted.len(), "{found:?}");
        for (found, wanted) in found.iter().zip(wanted) {
            let off = (found.0 - wanted.0).abs().max((found.1 - wanted.1).abs());
            assert!(off <= 2, "{found:?} against {wanted:?}");
        }
    };
    let foot = height(0, 0.0);
    near(
        spans(0),
        &[
            (foot, height(0, 60.0 / 70.0)),
            (foot, height(0, 30.0 / 70.0)),
        ],
    );
    let dots = |at: usize| {
        let paths = plot.traces[at].paths.iter();
        paths.filter(|path| path.len() == 1).count()
    };
    assert_eq!(dots(0), 2, "the line under the foot is not drawn");
    let zero = height(1, 0.5);
    near(
        spans(1),
        &[(zero, height(1, 0.75)), (zero, height(1, 0.25))],
    );
    let (_, tops) = stated_axes(&plot);
    assert!(tops.iter().any(|top| top.contains("180")), "{tops:?}");
}

/// A waveform handed over as its lines is their sum over the two periods the sheet draws of it.
#[test]
fn a_waveform_handed_over_as_its_lines_prints_as_their_sum() {
    let line = |frequency: f64, re: f64| CoefficientLine {
        frequency,
        re,
        im: 0.0,
    };
    let sum = DrawnCurve {
        sum_of: vec![line(0.0, 1.0), line(1.0e3, 1.0)],
        ..curve("V(out)", BLUE, &[], &[])
    };
    let plot = on_paper(&strip_of(vec![axis("V", vec![sum])]));
    let samples: Vec<(f64, f64)> = plot.traces[0]
        .source_samples
        .iter()
        .map(|&(x, y)| (f64::from_bits(x), f64::from_bits(y)))
        .collect();
    assert_eq!(samples.first().map(|sample| sample.0), Some(0.0));
    assert!((samples.last().unwrap().0 - 2.0e-3).abs() < 1.0e-12);
    for (time, value) in samples {
        let expected = 1.0 + (std::f64::consts::TAU * 1.0e3 * time).cos();
        assert!((value - expected).abs() < 1.0e-9, "{time}: {value}");
    }
}

/// A page letters a frequency and a phase in the units the reader has them in, as the sheet's
/// own axes do: every value stands where it stood and is named in the other unit.
#[test]
fn a_page_letters_frequency_and_phase_in_the_readers_units() {
    use rspice_results::number_format::tick_label;
    use rspice_vocabulary::quantity::{AngleDisplay, FrequencyDisplay};
    use std::f64::consts::{PI, TAU};
    let radians = ReaderUnits {
        frequency: FrequencyDisplay::RadiansPerSecond,
        angle: AngleDisplay::Radians,
    };
    let labels = |plot: &SemanticPlot, kind: SemanticAxisKind| -> Vec<String> {
        let ticks = plot.axis_ticks.iter();
        ticks
            .filter(|tick| tick.axis == kind && !tick.label.is_empty())
            .map(|tick| tick.label.clone())
            .collect()
    };
    let places = |plot: &SemanticPlot| -> Vec<(SemanticPoint, SemanticPoint)> {
        let ticks = plot.axis_ticks.iter();
        ticks.map(|tick| (tick.start, tick.end)).collect()
    };
    let decades = [1.0e3, 1.0e4, 1.0e5];
    let mut strip = strip_of(vec![axis(
        "\u{b0}",
        vec![curve("ph(V(out))", BLUE, &decades, &[0.0, -90.0, -180.0])],
    )]);
    strip.abscissa = DrawnAbscissa {
        quantity: "frequency".to_owned(),
        unit: "Hz".to_owned(),
        logarithmic: true,
        window: (decades[0], decades[2]),
    };
    let (stored, read) = (on_paper(&strip), on_paper_in(&strip, radians));
    assert_eq!(places(&stored), places(&read));
    let named = |per_stored: f64| decades.map(|hertz| tick_label(hertz * per_stored));
    assert_eq!(labels(&stored, SemanticAxisKind::Horizontal), named(1.0));
    assert_eq!(labels(&read, SemanticAxisKind::Horizontal), named(TAU));
    // An ordinate's unit stands on its top value, or alone over the values.
    let states = |plot: &SemanticPlot, unit: &str| {
        let (captions, tops) = stated_axes(plot);
        captions.iter().any(|text| text == unit) || tops[0].ends_with(unit)
    };
    let (captions, _) = stated_axes(&read);
    assert!(
        captions.iter().any(|text| text == "FREQ \u{b7} rad/s"),
        "{captions:?}"
    );
    assert!(states(&stored, "\u{b0}") && states(&read, "rad"));
    // The longer caption has no room beside the values: it stands under them, whole on the
    // page, and the line of the sheet's figures under it.
    let row = |plot: &SemanticPlot| {
        let captions = plot.captions.iter();
        let abscissa = captions
            .filter(|caption| caption.anchor == SemanticCaptionAnchor::Abscissa)
            .map(|caption| caption.position);
        abscissa.max_by_key(|at| at.y_um).unwrap()
    };
    assert!(row(&stored).x_um < PLOT_INSET_UM && row(&read).x_um > PLOT_INSET_UM);
    assert!(row(&read).y_um > row(&stored).y_um);
    let figures = [("A_dc".to_owned(), "0.00 dB".to_owned())];
    let under = with_fact_row(read.clone(), &figures);
    assert!(under.captions.last().unwrap().position.y_um > row(&read).y_um + 3_000);
    let half_turn = tick_label(-PI);
    assert!(
        labels(&read, SemanticAxisKind::Vertical).contains(&half_turn),
        "{half_turn}"
    );

    // On a linear axis too narrow for its values the anchor is in the unit as well.
    strip.abscissa.logarithmic = false;
    strip.abscissa.window = (1.0e6, 1.0e6 + 2.0);
    strip.panes[0].axes[0].curves[0].x = vec![1.0e6, 1.0e6 + 1.0, 1.0e6 + 2.0].into();
    let anchor = |plot: &SemanticPlot| -> String {
        let captions = plot.captions.iter().map(|caption| caption.text.clone());
        captions
            .clone()
            .find(|text| text.starts_with("x: "))
            .unwrap()
    };
    assert!(anchor(&on_paper(&strip)).ends_with("MHz"));
    let read = anchor(&on_paper_in(&strip, radians));
    assert!(read.contains("6.28") && read.ends_with("Mrad/s"), "{read}");

    // A phase stored in radians reads in degrees where the reader has degrees.
    let radians_stored = strip_of(vec![axis(
        "rad",
        vec![curve("arg", BLUE, &MS, &[0.0, 1.0, 2.0])],
    )]);
    assert!(states(&on_paper(&radians_stored), "\u{b0}"));
}
