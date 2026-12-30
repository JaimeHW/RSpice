//! A run whose samples stay in a results store draws as any other: its strips are built, fitted
//! and drawn frame after frame, and each stored column is read once, on the first frame that
//! needs its values, and kept by every model and frame after it.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::pane::{PanePlot, pane_auto_y, show_plot};
use super::stack::pane_y_range;
use super::*;
use crate::derived::{DerivedSeries, FRAME_EXTENTS};
use crate::session::ResultViewerState;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::sampling::SweepClass;
use rspice_results::waveform::{
    ColumnSource, ColumnTile, Read, ReadService, ReadValue, RetainedTrace, RowsAround,
    StoredWindow, WaveformValues, WindowLead, perform,
};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::{plot, raster};

/// A stored column in memory that counts how often it is read whole, and the rows it is read
/// otherwise.
struct Counted {
    name: &'static str,
    values: Vec<f64>,
    reads: AtomicUsize,
    rows_read: AtomicUsize,
}

impl ColumnSource for Counted {
    fn name(&self) -> &str {
        self.name
    }

    fn store(&self) -> String {
        "run.rsr".to_owned()
    }

    fn rows(&self) -> u64 {
        self.values.len() as u64
    }

    fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
        if out.len() == self.values.len() {
            self.reads.fetch_add(1, Ordering::SeqCst);
        } else {
            self.rows_read.fetch_add(out.len(), Ordering::SeqCst);
        }
        let first = first as usize;
        out.copy_from_slice(&self.values[first..first + out.len()]);
        Ok(())
    }

    /// The run's time axis ascends, as its run checked when it ended.
    fn ascending(&self) -> bool {
        self.name == "time"
    }
}

/// A reader service that makes each read as it is asked and keeps it, as the app's keeps a read
/// once it has arrived.
#[derive(Default)]
struct Keeping {
    held: std::sync::Mutex<Vec<(WaveformValues, Read, ReadValue)>>,
}

impl ReadService for Keeping {
    fn request(
        &self,
        run: u64,
        values: &WaveformValues,
        x: &WaveformValues,
        read: Read,
    ) -> Option<ReadValue> {
        if let Some(value) = self.held(run, values, read) {
            return Some(value);
        }
        let value = perform(values, x, read);
        self.held
            .lock()
            .unwrap()
            .push((values.clone(), read, value.clone()));
        Some(value)
    }

    fn held(&self, _run: u64, values: &WaveformValues, read: Read) -> Option<ReadValue> {
        let held = self.held.lock().unwrap();
        held.iter()
            .find(|(kept, kept_read, _)| WaveformValues::ptr_eq(kept, values) && *kept_read == read)
            .map(|(_, _, value)| value.clone())
    }
}

fn counted(name: &'static str, values: Vec<f64>) -> Arc<Counted> {
    Arc::new(Counted {
        name,
        values,
        reads: AtomicUsize::new(0),
        rows_read: AtomicUsize::new(0),
    })
}

fn stored(column: &Arc<Counted>) -> WaveformValues {
    let window = StoredWindow {
        first: 0,
        rows: column.values.len() as u64,
        lead: WindowLead::None,
    };
    WaveformValues::stored(column.clone(), window).expect("the window fits the column")
}

fn models(
    run: &rspice_results::run::SimulationRun<AnalysisResult<RetainedTrace>>,
) -> Vec<StripModel> {
    let mut models = build_models(
        &[run],
        &mut DerivedSeries::default(),
        &Tokens::default(),
        ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &HashSet::new(),
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    );
    extent::resolve_x_ranges(&mut models, &mut DerivedSeries::default());
    models
}

/// A stored column that cannot tile or find the rows around a cursor is read whole, once, by the
/// reader service, which keeps it for every model and frame after; beyond that only the rows at
/// its ends are read, once.
#[test]
fn a_stored_trace_is_read_once_and_kept_however_many_frames_draw_it() {
    const ROWS: usize = 20_000;
    let time = counted("time", (0..ROWS).map(|row| row as f64 * 1.0e-9).collect());
    let out = counted(
        "V(out)",
        (0..ROWS).map(|row| (row as f64 * 1.0e-3).sin()).collect(),
    );
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(vec![
            RetainedTrace::new("V(out)", stored(&time), stored(&out), "#fff"),
        ]),
    );
    let reads = || {
        (
            time.reads.load(Ordering::SeqCst),
            out.reads.load(Ordering::SeqCst),
        )
    };
    assert_eq!(reads(), (0, 0), "building the run reads nothing");

    let mut cache = plot::DecimationCache::default();
    let mut derived = DerivedSeries::default();
    let reader: &'static Keeping = Box::leak(Box::default());
    // Two generations of models, as a visibility toggle or a new overlay rebuilds them, each
    // drawn for several frames with a cursor whose readout reads the trace.
    rspice_results::waveform::read_through(reader, || {
        for generation in 0..2 {
            let models = models(&run);
            let model = &models[0];
            assert!(
                model.traces[0].y.is_stored(),
                "the model shares the stored values"
            );
            let (x0, x1) = model.x_range.expect("the strip has an X range");
            for frame in 0..4 {
                raster::render(egui::vec2(640.0, 320.0), |ui, _| {
                    cache.ensure_version(generation);
                    for pane in model.unit_panes() {
                        let range = pane_y_range(&mut derived, model, &pane.traces, |_| {});
                        let auto_y = pane_auto_y(range, None, &[]).expect("the pane has a range");
                        show_plot(
                            ui,
                            &mut cache,
                            model,
                            &pane,
                            PanePlot {
                                x_range: (x0, x1),
                                x_bounds: None,
                                auto_y,
                                expression_rows: &[],
                                y_view: None,
                                log_y: false,
                                left_margin: 64.0,
                                readout: ReadoutPolicy::default(),
                                quantity: Default::default(),
                                minor_grid: false,
                                trace_width: 1.8,
                                horizontal_cursors: [None, None],
                                horizontal_cursor_interactive: false,
                                cursor_tabs: rspice_ui_kit::plot::CursorTabs::OutOfView,
                                cursors: Some(plot::CursorPair {
                                    a: Some(x0 + (x1 - x0) * 0.25),
                                    b: Some(x0 + (x1 - x0) * (0.5 + 0.1 * f64::from(frame))),
                                }),
                                specification_limits: Vec::new(),
                                markers: Vec::new(),
                                references: Vec::new(),
                                comparison: Default::default(),
                                expressions: &[],
                                family_envelopes: &[],
                                find_nearest: true,
                                secondary: &[],
                                right_margin: 14.0,
                                y_ink: None,
                                strips: None,
                                standing: Default::default(),
                            },
                        );
                    }
                });
                assert_eq!(
                    reads(),
                    (1, 1),
                    "generation {generation}, frame {frame}: each stored column is read once and kept"
                );
                let rows_read = (
                    time.rows_read.load(Ordering::SeqCst),
                    out.rows_read.load(Ordering::SeqCst),
                );
                assert!(
                    rows_read.0 <= 2 && rows_read.1 <= 2,
                    "generation {generation}, frame {frame}: other rows read {rows_read:?}"
                );
            }
        }
    });
}

/// A stored column that tiles and finds the rows around a cursor itself, as a results store
/// does, and counts the rows it is asked to read.
struct Tiled {
    name: &'static str,
    x: Arc<Vec<f64>>,
    values: Vec<f64>,
    axis: bool,
    rows_read: AtomicUsize,
}

impl ColumnSource for Tiled {
    fn name(&self) -> &str {
        self.name
    }

    fn store(&self) -> String {
        "run.rsr".to_owned()
    }

    fn rows(&self) -> u64 {
        self.values.len() as u64
    }

    fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
        self.rows_read.fetch_add(out.len(), Ordering::SeqCst);
        let first = first as usize;
        out.copy_from_slice(&self.values[first..first + out.len()]);
        Ok(())
    }

    fn ascending(&self) -> bool {
        self.axis
    }

    fn tile(
        &self,
        rows: std::ops::Range<u64>,
        x0: f64,
        x1: f64,
        pixels: usize,
    ) -> Option<Result<ColumnTile, String>> {
        let (mut min, mut max) = (vec![f64::NAN; pixels], vec![f64::NAN; pixels]);
        let mut touched = vec![false; pixels];
        for row in rows.start as usize..rows.end as usize {
            let x = self.x[row];
            if x < x0 || x > x1 {
                continue;
            }
            let pixel = (((x - x0) / (x1 - x0) * pixels as f64) as usize).min(pixels - 1);
            let value = self.values[row];
            min[pixel] = if min[pixel] <= value {
                min[pixel]
            } else {
                value
            };
            max[pixel] = if max[pixel] >= value {
                max[pixel]
            } else {
                value
            };
            touched[pixel] = true;
        }
        Some(Ok(ColumnTile::Envelope { min, max, touched }))
    }

    fn rows_around(
        &self,
        rows: std::ops::Range<u64>,
        x: f64,
    ) -> Option<Result<RowsAround, String>> {
        let (r0, r1) = (rows.start as usize, rows.end as usize);
        let below = (r0..r1).rev().find(|&row| self.x[row] <= x);
        let (start, end) = match below {
            Some(row) => (row.saturating_sub(1).max(r0), (row + 3).min(r1)),
            None => (r0, (r0 + 2).min(r1)),
        };
        let around = (start..end)
            .map(|row| (self.x[row], self.values[row]))
            .collect();
        Some(Ok((start as u64, around)))
    }
}

#[test]
fn a_stored_run_builds_fits_draws_and_reads_its_cursors_without_reading_a_column_whole() {
    const ROWS: usize = 200_000;
    let x: Arc<Vec<f64>> = Arc::new((0..ROWS).map(|row| row as f64 * 1.0e-9).collect());
    let column = |name: &'static str, values: Vec<f64>, axis: bool| {
        Arc::new(Tiled {
            name,
            x: Arc::clone(&x),
            values,
            axis,
            rows_read: AtomicUsize::new(0),
        })
    };
    let time = column("time", x.to_vec(), true);
    let out = column(
        "V(out)",
        (0..ROWS)
            .map(|row| (row as f64 * 1.0e-4).sin() + 0.5)
            .collect(),
        false,
    );
    let window = StoredWindow {
        first: 0,
        rows: ROWS as u64,
        lead: WindowLead::None,
    };
    let stored = |column: &Arc<Tiled>| {
        WaveformValues::stored(column.clone(), window).expect("the window fits the column")
    };
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(vec![
            RetainedTrace::new("V(out)", stored(&time), stored(&out), "#fff"),
        ]),
    );
    let rows_read = || time.rows_read.load(Ordering::SeqCst) + out.rows_read.load(Ordering::SeqCst);

    let mut cache = plot::DecimationCache::default();
    let mut derived = DerivedSeries::default();
    let models = models(&run);
    let model = &models[0];
    assert_eq!(model.x_range, Some((0.0, x[ROWS - 1])), "the axis's ends");
    assert!(model.traces[0].shape.is_single_ascending());
    for frame in 0..3 {
        raster::render(egui::vec2(640.0, 320.0), |ui, _| {
            cache.ensure_version(0);
            for pane in model.unit_panes() {
                let range = pane_y_range(&mut derived, model, &pane.traces, |_| {});
                let (lo, hi) = range.expect("the pane has a range");
                assert!(
                    lo <= -0.49 && hi >= 1.49,
                    "the fit holds the trace: {lo} .. {hi}"
                );
                let auto_y = pane_auto_y(range, None, &[]).expect("the pane has a range");
                show_plot(
                    ui,
                    &mut cache,
                    model,
                    &pane,
                    PanePlot {
                        x_range: (0.0, x[ROWS - 1]),
                        x_bounds: None,
                        auto_y,
                        expression_rows: &[],
                        y_view: None,
                        log_y: false,
                        left_margin: 64.0,
                        readout: ReadoutPolicy::default(),
                        quantity: Default::default(),
                        minor_grid: false,
                        trace_width: 1.8,
                        horizontal_cursors: [None, None],
                        horizontal_cursor_interactive: false,
                        cursor_tabs: rspice_ui_kit::plot::CursorTabs::OutOfView,
                        cursors: Some(plot::CursorPair {
                            a: Some(x[ROWS / 4] + 0.3e-9),
                            b: Some(x[ROWS / 2] * (1.0 + 0.1 * f64::from(frame))),
                        }),
                        specification_limits: Vec::new(),
                        markers: Vec::new(),
                        references: Vec::new(),
                        comparison: Default::default(),
                        expressions: &[],
                        family_envelopes: &[],
                        find_nearest: true,
                        secondary: &[],
                        right_margin: 14.0,
                        y_ink: None,
                        strips: None,
                        standing: Default::default(),
                    },
                );
            }
        });
        assert!(
            rows_read() <= 2,
            "frame {frame}: {} rows read, where only the axis's ends may be",
            rows_read()
        );
    }
    assert_eq!(
        cache.work().rebuilds,
        1,
        "one envelope, drawn from the tile and kept"
    );

    // A cursor reads what the whole series would give it.
    let trace = &model.traces[0];
    let at = x[ROWS / 4] + 0.3e-9;
    let linear = rspice_ui_kit::plot::SampleInterpolation::Linear;
    let whole = rspice_results::sampling::sample_at_with(&x, &out.values, at, linear);
    assert_eq!(
        super::trace_value_at(trace, at, linear).to_bits(),
        whole.to_bits()
    );
    assert!(rows_read() <= 2);
}

/// A stored run with its time axis and one signal, both counting the rows read.
fn tiled_run(
    rows: usize,
) -> (
    rspice_results::run::SimulationRun<AnalysisResult<RetainedTrace>>,
    impl Fn() -> usize,
) {
    let x: Arc<Vec<f64>> = Arc::new((0..rows).map(|row| row as f64 * 1.0e-9).collect());
    let column = |name: &'static str, values: Vec<f64>, axis: bool| {
        Arc::new(Tiled {
            name,
            x: Arc::clone(&x),
            values,
            axis,
            rows_read: AtomicUsize::new(0),
        })
    };
    let time = column("time", x.to_vec(), true);
    let out = column(
        "V(out)",
        (0..rows).map(|row| (row as f64 * 1.0e-4).sin()).collect(),
        false,
    );
    let window = StoredWindow {
        first: 0,
        rows: rows as u64,
        lead: WindowLead::None,
    };
    let stored = |column: &Arc<Tiled>| {
        WaveformValues::stored(column.clone(), window).expect("the window fits the column")
    };
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(vec![
            RetainedTrace::new("V(out)", stored(&time), stored(&out), "#fff"),
        ]),
    );
    let rows_read =
        move || time.rows_read.load(Ordering::SeqCst) + out.rows_read.load(Ordering::SeqCst);
    (run, rows_read)
}

/// The strip header asks on every frame whether its X axis can be
/// logarithmic. On a stored run the answer reads no rows: the strip is
/// bounded by its time axis's ends, read as it is built, and a time axis from
/// zero is offered the decade scale.
#[test]
fn the_x_scale_chip_reads_no_rows_of_a_stored_axis_on_any_frame() {
    const ROWS: usize = 100_000;
    let (run, rows_read) = tiled_run(ROWS);
    let models = models(&run);
    let built = rows_read();
    assert!(
        built <= 2,
        "building the strip reads the axis's ends, not {built} rows"
    );
    for _ in 0..10 {
        assert_eq!(super::stack::log_x_refusal(&models[0]), None);
    }
    assert_eq!(
        rows_read(),
        built,
        "the chip decided from the strip model, reading no rows"
    );
}

/// Statistics over a cursor window on a stored trace read the window's rows
/// and the axis rows a bisection probes, not the column, and agree with the
/// same statistics taken over the whole trace in memory.
#[test]
fn window_statistics_over_a_stored_trace_read_only_the_window() {
    const ROWS: usize = 100_000;
    let (run, rows_read) = tiled_run(ROWS);
    let models = models(&run);
    let model = &models[0];
    let before = rows_read();
    let window = (10_000.5e-9, 10_100.5e-9);
    let mut derived = DerivedSeries::default();
    let stored = super::readout::trace_interval_statistics(
        &mut derived,
        model,
        &model.traces[0],
        Some(window),
        None,
    )
    .expect("the window lies within the trace");
    let read = rows_read() - before;
    assert!(
        read < 1_000,
        "the window's statistics read {read} rows of a {ROWS}-row trace"
    );

    let x: Vec<f64> = (0..ROWS).map(|row| row as f64 * 1.0e-9).collect();
    let y: Vec<f64> = (0..ROWS).map(|row| (row as f64 * 1.0e-4).sin()).collect();
    let whole = rspice_results::measurements::measure_interval(&x, &y, Some(window))
        .expect("the window lies within the trace");
    for (stored, whole) in [
        (stored.min, whole.min),
        (stored.max, whole.max),
        (stored.mean, whole.mean),
        (stored.rms, whole.rms),
    ] {
        assert!(
            (stored - whole).abs() <= 1.0e-12 * whole.abs().max(1.0),
            "{stored} where the whole trace gives {whole}"
        );
    }
}

/// Choosing Crossing in the marker dialog sets the level the curve has where
/// the marker is. On a stored trace that reads the rows around the marker, as
/// the cursor readout does, not the column.
#[test]
fn the_marker_dialog_reads_a_stored_trace_s_level_from_the_rows_around_the_marker() {
    const ROWS: usize = 100_000;
    let (run, rows_read) = tiled_run(ROWS);
    let models = models(&run);
    let model = &models[0];
    let anchor = anchor_key(model, &model.traces[0]);
    let before = rows_read();
    let row = 40_000;
    let level = super::marker_dialog::level_at(
        Some(model),
        &anchor,
        row as f64 * 1.0e-9,
        ReadoutPolicy::default(),
    )
    .expect("the marker sits on the trace");
    let read = rows_read() - before;
    assert!(
        read <= 4,
        "the level read {read} rows of a {ROWS}-row trace"
    );
    assert!(
        (level - (row as f64 * 1.0e-4).sin()).abs() < 1.0e-9,
        "{level}"
    );
}

/// The Add list puts a marker in the middle of what the strip shows of a
/// stored run, and a cursor pair a third and two thirds across it.
#[test]
fn the_add_list_places_on_a_stored_run() {
    let time = counted("time", vec![0.0, 1.0e-3, 2.0e-3, 3.0e-3]);
    let out = counted("V(out)", vec![0.0, 1.0, 2.0, 3.0]);
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(vec![
            RetainedTrace::new("V(out)", stored(&time), stored(&out), "#fff"),
        ]),
    );
    let models = Arc::new(models(&run));
    let source = dock::ReadoutInput {
        models: &models,
        models_generation: 1,
        on_screen_strips: &[models[0].analysis_key],
        presentation: Default::default(),
        quantity_policy: Default::default(),
        display_name: &|name| name.into(),
        unkept_strips: &[],
    };
    let mut state = ResultViewerState::default();
    let spot = cursor_table::marker_spot(&state, source).expect("the strip shows a range");
    assert_eq!(spot.x, 1.5e-3);
    cursor_table::add_delta_pair(&mut state, source);
    assert_eq!(state.cursors.a, Some(1.0e-3));
    assert_eq!(state.cursors.b, Some(2.0e-3));
}

/// A peak marker is found once where it was put, not on every frame the
/// canvas and the readout ask where it stands: a stored trace searched for it
/// is read once.
#[test]
fn a_peak_marker_on_a_stored_trace_is_searched_for_once() {
    use rspice_results::result_presentation::MarkerKind;
    use rspice_results::waveform::column_work::ColumnWork;

    const ROWS: usize = 100_000;
    let (run, rows_read) = tiled_run(ROWS);
    let models = models(&run);
    let model = &models[0];
    let anchor = anchor_key(model, &model.traces[0]);
    let put = 10_000.0e-9;
    let (before, work) = (rows_read(), ColumnWork::read());
    let found = super::cursor_values::marker_position(
        model,
        &anchor,
        put,
        MarkerKind::Peak(Default::default()),
    )
    .expect("the trace climbs to a peak");
    // sin(row / 10^4) peaks at row 10^4 * pi / 2.
    let peak = (1.0e4 * std::f64::consts::FRAC_PI_2).round() * 1.0e-9;
    assert!(
        (found - peak).abs() <= 1.0e-9,
        "{found} where the peak is {peak}"
    );
    let searched = rows_read() - before;
    assert!(searched <= 2 * ROWS, "the search read {searched} rows");
    assert_eq!(
        work.since().stored_reads,
        0,
        "the search reads the blocks it walks, never a whole column"
    );

    let (before, work) = (rows_read(), ColumnWork::read());
    for _ in 0..10 {
        assert_eq!(
            super::cursor_values::marker_position(
                model,
                &anchor,
                put,
                MarkerKind::Peak(Default::default())
            ),
            Ok(found)
        );
    }
    assert_eq!(
        rows_read(),
        before,
        "a placed marker is not searched for again"
    );
    assert_eq!(work.since(), ColumnWork::default());
}

/// The Digital submenu starts its threshold at the middle of the trace's
/// range. On a stored trace that comes from the store's summaries: no row of
/// the column is read.
#[test]
fn the_digital_submenu_starts_its_threshold_without_reading_a_stored_column() {
    const ROWS: usize = 100_000;
    let (run, rows_read) = tiled_run(ROWS);
    let models = models(&run);
    let before = rows_read();
    let middle = super::header::trace_middle(&models[0].traces[0]).expect("the trace has a range");
    assert_eq!(rows_read(), before, "the threshold read the stored column");
    assert!(middle.abs() < 1.0e-6, "sin swings about zero: {middle}");
}

/// A pane of more stored curves than a frame measures itself fits those it measured at once and
/// the rest once they have been measured away from the frame, reading no column for them.
#[test]
fn a_pane_of_more_stored_curves_than_a_frame_measures_fits_the_rest_once_they_arrive() {
    const ROWS: usize = 2_000;
    let x: Arc<Vec<f64>> = Arc::new((0..ROWS).map(|row| row as f64 * 1.0e-9).collect());
    let column = |values: Vec<f64>, axis: bool| {
        Arc::new(Tiled {
            name: "V(n)",
            x: Arc::clone(&x),
            values,
            axis,
            rows_read: AtomicUsize::new(0),
        })
    };
    let time = column(x.to_vec(), true);
    // Every curve the frame measures stays within a volt; the one after them reaches ten.
    let curves: Vec<_> = (0..=FRAME_EXTENTS)
        .map(|curve| {
            let peak = if curve == FRAME_EXTENTS { 10.0 } else { 1.0 };
            column(
                (0..ROWS)
                    .map(|row| peak * row as f64 / ROWS as f64)
                    .collect(),
                false,
            )
        })
        .collect();
    let window = StoredWindow {
        first: 0,
        rows: ROWS as u64,
        lead: WindowLead::None,
    };
    let stored = |column: &Arc<Tiled>| {
        WaveformValues::stored(column.clone(), window).expect("the window fits the column")
    };
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(
            curves
                .iter()
                .enumerate()
                .map(|(index, curve)| {
                    RetainedTrace::new(
                        format!("V(n{index:04})"),
                        stored(&time),
                        stored(curve),
                        "#fff",
                    )
                })
                .collect(),
        ),
    );
    let models = models(&run);
    let model = &models[0];
    let pane = model
        .unit_panes()
        .into_iter()
        .next()
        .expect("the strip has a pane");
    assert_eq!(pane.traces.len(), FRAME_EXTENTS + 1);

    let mut derived = DerivedSeries::default();
    let (_, high) =
        pane_y_range(&mut derived, model, &pane.traces, |_| {}).expect("the measured curves fit");
    assert!(
        high < 2.0,
        "the frame fits only the curves it measured: {high}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let (_, high) =
            pane_y_range(&mut derived, model, &pane.traces, |_| {}).expect("the curves fit");
        if high >= 10.0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the last curve's extent never arrived"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let read: usize = curves
        .iter()
        .map(|curve| curve.rows_read.load(Ordering::SeqCst))
        .sum();
    assert_eq!(read, 0, "a curve's column was read rather than tiled");
}

/// A run of many traces, each holding a handle of its own on one stored axis.
fn run_on_one_axis(
    time: &Arc<Counted>,
    traces: usize,
) -> rspice_results::run::SimulationRun<AnalysisResult<RetainedTrace>> {
    run_of(AnalysisType::Transient, time, traces)
}

/// A run of one `analysis_type` analysis of many traces, each holding a handle of its own on one
/// stored axis.
fn run_of(
    analysis_type: AnalysisType,
    time: &Arc<Counted>,
    traces: usize,
) -> rspice_results::run::SimulationRun<AnalysisResult<RetainedTrace>> {
    let out = counted("V(out)", vec![0.5; time.values.len()]);
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, analysis_type, "Sweep", 0.0).with_waveforms(
            (0..traces)
                .map(|trace| {
                    RetainedTrace::new(format!("V(n{trace})"), stored(time), stored(&out), "#fff")
                })
                .collect(),
        ),
    );
    run
}

/// The traces of a run share its axis however many handles they hold of it: the strip's X
/// bounds and extent read the axis's ends once, and never the axis, at 100,000 traces as at one.
#[test]
fn the_bounds_of_many_traces_on_one_axis_read_the_axis_once() {
    const TRACES: usize = 100_000;
    let time = counted("time", (0..64).map(|row| f64::from(row) * 1.0e-9).collect());
    let run = run_on_one_axis(&time, TRACES);
    let models = models(&run);
    let ends = Some((time.values[0], time.values[63]));
    assert_eq!(models[0].traces.len(), TRACES);
    assert_eq!(models[0].x_bounds, ends);
    assert_eq!(models[0].x_range, ends);
    assert_eq!(
        time.reads.load(Ordering::SeqCst),
        0,
        "the axis is never read whole"
    );
    assert_eq!(
        time.rows_read.load(Ordering::SeqCst),
        2,
        "the axis's first and last rows are read, once"
    );
}

/// A reader service whose reads never arrive: what the frame has of a read on its way.
#[derive(Default)]
struct Waiting {
    asked: AtomicUsize,
}

impl ReadService for Waiting {
    fn request(
        &self,
        _run: u64,
        _values: &WaveformValues,
        _x: &WaveformValues,
        _read: Read,
    ) -> Option<ReadValue> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        None
    }
}

/// An axis that does not ascend is asked of the reader service, which reads it off the frame,
/// as the build classifies each curve's axis: the strip's X bounds read none of it themselves,
/// and take it once it has arrived.
#[test]
fn the_bounds_never_read_a_stored_axis_whole_themselves() {
    let sweep = counted("sweep", vec![3.0, 1.0, 2.0]);
    let run = run_on_one_axis(&sweep, 2);
    let waiting: &'static Waiting = Box::leak(Box::default());
    // On the thread that draws the window, which never waits for a read.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            rspice_results::waveform::never_wait_for_reads_here();
            rspice_results::waveform::read_through(waiting, || {
                let mut models = models(&run);
                assert!(
                    waiting.asked.load(Ordering::SeqCst) > 0,
                    "the build asked the service for the axis"
                );
                // The bounds are counted alone.
                sweep.reads.store(0, Ordering::SeqCst);
                models[0].x_bounds =
                    super::stack::visible_x_bounds(&models[0], &mut DerivedSeries::default());
                extent::resolve_x_ranges(&mut models, &mut DerivedSeries::default());
                assert_eq!(models[0].x_bounds, None, "the axis is still on its way");
                assert_eq!(models[0].x_range, None, "the axis is still on its way");
                assert_eq!(
                    sweep.reads.load(Ordering::SeqCst),
                    0,
                    "the bounds read none of it"
                );
            });
        });
    });

    let reader: &'static Keeping = Box::leak(Box::default());
    rspice_results::waveform::read_through(reader, || {
        let models = models(&run);
        assert_eq!(models[0].x_bounds, Some((1.0, 3.0)), "the axis has arrived");
    });
}

/// A stored sweep that does not ascend, as a DC sweep stepped down holds, is classified once for
/// every curve on it, and read off the frame: building the strips of 100,000 curves on it reads
/// none of it on the thread that draws the window, and once the reader service holds it, each
/// curve has its shape from the one whole read.
#[test]
fn curves_on_a_descending_stored_sweep_classify_it_once_off_the_frame() {
    const TRACES: usize = 100_000;
    let sweep = counted("sweep", (0..64).rev().map(f64::from).collect());
    let run = run_of(AnalysisType::DcSweep, &sweep, TRACES);
    let waiting: &'static Waiting = Box::leak(Box::default());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            rspice_results::waveform::never_wait_for_reads_here();
            rspice_results::waveform::read_through(waiting, || {
                let models = models(&run);
                assert_eq!(models[0].traces.len(), TRACES);
                assert!(
                    models[0]
                        .traces
                        .iter()
                        .all(|trace| trace.shape.class() == SweepClass::Empty),
                    "no curve has a shape before its axis arrives"
                );
            });
        });
    });
    assert_eq!(
        sweep.reads.load(Ordering::SeqCst),
        0,
        "nothing on the frame read the sweep whole"
    );
    // The run's markers stand at its first and last X, read once.
    assert!(sweep.rows_read.load(Ordering::SeqCst) <= 2);

    let reader: &'static Keeping = Box::leak(Box::default());
    rspice_results::waveform::read_through(reader, || {
        let models = models(&run);
        assert!(
            models[0]
                .traces
                .iter()
                .all(|trace| trace.shape.class() == SweepClass::Descending),
            "every curve has the sweep's shape"
        );
        assert_eq!(models[0].x_bounds, Some((0.0, 63.0)));
    });
    assert_eq!(
        sweep.reads.load(Ordering::SeqCst),
        1,
        "the sweep is read whole once, by the service"
    );
}
