//! A rawfile written as it is read: on a Results job, from a run kept in a results store, staged
//! beside its destination and put in its place only when it ends.
//!
//! The suite exports a run of 64 MiB of samples; the run of 10 GiB, past what the computer can
//! hold, is ignored and run by hand. Each writes its segment and its export under the target
//! directory and deletes them.

use super::*;

use std::path::Path;
use std::time::{Duration, Instant};

use crate::workbench::results_job::cancel_jobs_past_for_tests;
use crate::workbench::workflows::export_workflow::{
    NativeExportWorkflowIo, ObservedExportDestination,
};
use rspice_results::store_reader::{Segment, SegmentColumn, StoreReader};
use rspice_results::waveform::column_work::ColumnWork;
use rspice_results::waveform::{StoredWindow, WaveformValues, WindowLead};
use rspice_results_store::{
    Axis, FileIo, RunMeta, RunStatus, Schema, SegmentWriter, Signal, SignalKind, available_bytes,
};

/// Index of the binary rawfile in the stored export choice.
const RAW_BINARY: usize = 10;
/// Rows pushed to the segment at a time.
const CHUNK_ROWS: u64 = 1 << 20;
/// The time between rows.
const STEP_S: f64 = 1.0e-9;

/// Sample `row`: a sine with noise drawn from the row, so no two blocks are alike.
fn sample(row: u64) -> f64 {
    let mut z = row.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let noise = (z >> 11) as f64 / (1_u64 << 53) as f64 - 0.5;
    0.1f64.mul_add(noise, (row as f64 * 1.0e-5).sin())
}

/// A folder of the target directory, deleted with what it holds when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        // The test binary runs from `<target>/debug/deps`.
        let folder = std::env::current_exe()
            .expect("the test binary has a path")
            .ancestors()
            .nth(3)
            .expect("the test binary is in the target directory")
            .join("streamed-export-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("the folder is made");
        Self(folder)
    }

    /// The names of the files the folder holds.
    fn files(&self) -> Vec<String> {
        let mut names = std::fs::read_dir(&self.0)
            .expect("the folder lists")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A transient of `rows` rows written to a segment in `folder`, read back from it.
fn stored_transient(folder: &Path, rows: u64) -> AnalysisResult {
    let path = folder.join("transient.rsr");
    let schema = Schema {
        x: Axis {
            name: "time".to_owned(),
            unit: "s".to_owned(),
        },
        signals: vec![Signal::new("V(s0)", "V", SignalKind::Real)],
    };
    let io = FileIo::create(&path).expect("the segment is created");
    let mut writer =
        SegmentWriter::create(io, &schema, &RunMeta::default()).expect("the segment starts");
    let (mut x, mut y) = (Vec::new(), Vec::new());
    for first in (0..rows).step_by(CHUNK_ROWS as usize) {
        let end = (first + CHUNK_ROWS).min(rows);
        x.clear();
        y.clear();
        x.extend((first..end).map(|row| row as f64 * STEP_S));
        y.extend((first..end).map(sample));
        writer.push_rows(&x, &y).expect("the rows are written");
    }
    let (_, io) = writer.finish(RunStatus::Completed).expect("the run ends");
    drop(io);
    let reader = StoreReader::open_file(&path).expect("the segment opens");
    let segment = Segment::temporary(reader, path).shared();
    let window = StoredWindow {
        first: 0,
        rows,
        lead: WindowLead::None,
    };
    let column = |slot: Option<usize>, name: &str| {
        let source = SegmentColumn::new(std::sync::Arc::clone(&segment), slot, name.to_owned());
        WaveformValues::stored(source, window).expect("the window fits the segment")
    };
    AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
        RetainedTrace::new(
            "V(s0)",
            column(None, "time"),
            column(Some(0), "V(s0)"),
            "#00aaff",
        )
        .with_unit("V"),
    ])
}

/// Writes where the test says, as the native backend writes, and never opens a dialog.
struct FileExportIo(PathBuf);

impl ExportWorkflowIo for FileExportIo {
    fn show_save_dialog(&self, _: SaveDialogConfig<'_>) -> Result<Option<PathBuf>, String> {
        Ok(Some(self.0.clone()))
    }

    fn write_text_file(&self, path: &Path, _: &str) -> Result<(), String> {
        Err(format!("{} is written as it is read", path.display()))
    }

    fn observe_destination(&self, path: &Path) -> Result<ObservedExportDestination, String> {
        NativeExportWorkflowIo.observe_destination(path)
    }

    fn write_waveform_csv(
        &self,
        _: &crate::io::WaveformDataset,
        path: &Path,
    ) -> Result<(), String> {
        Err(format!("{} is written as it is read", path.display()))
    }

    fn writes_as_it_reads(&self) -> bool {
        true
    }
}

/// Start the binary rawfile export of what `state` shows, written at `path`.
fn start_raw_export(state: &mut ResultsTestHost, path: &Path) -> ResultExportJob {
    state
        .model
        .preferences
        .set_choice(
            crate::workbench::ChoicePreference::EngineeringExport,
            RAW_BINARY,
        )
        .expect("a rawfile preference");
    action_export_dataset_with_io(
        &mut state.results_parts(),
        &FileExportIo(path.to_path_buf()),
        &DatasetExportChoice::default(),
    )
    .unwrap_or_else(|| panic!("the export starts: {}", last_log_message(state)))
}

/// Wait for `export` to end and say how it ended.
fn finish(state: &mut ResultsTestHost, export: ResultExportJob, patience: Duration) {
    assert!(export.wait(patience), "the export ends");
    assert!(finish_export_job(&mut state.results_parts(), export).is_none());
}

/// Where a binary rawfile's values start: after the `Binary:` line.
fn values_start(file: &mut std::fs::File) -> u64 {
    use std::io::Read as _;
    let mut head = vec![0; 4096];
    let read = file.read(&mut head).expect("the header reads");
    let marker = b"Binary:\n";
    head[..read]
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("a binary rawfile")
        .saturating_add(marker.len()) as u64
}

/// Row `row` of a binary rawfile of a time and one real signal, as written.
fn written_row(file: &mut std::fs::File, values: u64, row: u64) -> (f64, f64) {
    use std::io::{Read as _, Seek as _};
    let mut bytes = [0; 16];
    file.seek(std::io::SeekFrom::Start(values + row * 16))
        .expect("the row seeks");
    file.read_exact(&mut bytes).expect("the row reads");
    let value = |at: usize| f64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
    (value(0), value(8))
}

/// A run kept in a results store exports as a rawfile written as it is read: on a job, a block of
/// each column at a time and never a column whole, every value bit for bit, and nothing staged
/// left beside it.
#[test]
fn a_stored_run_exports_as_a_rawfile_written_as_it_is_read() {
    // 64 MiB of samples: four mebirows of a time and one signal.
    const ROWS: u64 = 4 << 20;
    let scratch = Scratch::new("twin");
    let analysis = stored_transient(&scratch.0, ROWS);

    let work = ColumnWork::read();
    let waveforms = analysis.waveforms.iter().collect::<Vec<_>>();
    let facts = rspice_formats::spice_raw::result::write_result_raw(
        &analysis,
        &waveforms,
        &|_| false,
        rspice_core::io::RawFormat::Binary,
        crate::workbench::workflows::result_import_workflow::exported_waveform_limits(),
        &mut std::io::sink(),
    )
    .expect("the rawfile writes");
    assert_eq!((facts.points, facts.variables), (ROWS as usize, 2));
    assert_eq!(
        work.since().stored_reads,
        0,
        "no stored column is read whole"
    );

    let mut state = state_with_typed_result(analysis);
    let path = scratch.0.join("waveforms.raw");
    let export = start_raw_export(&mut state, &path);
    // The window's frames poll the export while it is written, and read no column.
    let work = ColumnWork::read();
    let started = Instant::now();
    let mut running = Some(export);
    while let Some(export) = running.take() {
        running = finish_export_job(&mut state.results_parts(), export);
        if running.is_some() {
            assert!(
                started.elapsed() < Duration::from_secs(600),
                "the export ends"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(work.since(), ColumnWork::default());
    assert!(
        last_log_message(&state).starts_with("Exported SPICE raw: "),
        "{}",
        last_log_message(&state)
    );
    assert_eq!(scratch.files(), ["transient.rsr", "waveforms.raw"]);

    let mut file = std::fs::File::open(&path).expect("the export opens");
    let values = values_start(&mut file);
    assert_eq!(
        file.metadata().expect("the export's size").len(),
        values + ROWS * 16
    );
    let mut header = vec![0; values as usize];
    {
        use std::io::{Read as _, Seek as _};
        file.rewind().expect("the export rewinds");
        file.read_exact(&mut header).expect("the header reads");
    }
    let header = String::from_utf8_lossy(&header);
    assert!(header.contains(&format!("No. Points: {ROWS}")), "{header}");
    assert!(header.contains("Flags: real forward double"), "{header}");
    let bytes = std::fs::read(&path).expect("the export reads");
    for (row, chunk) in bytes[values as usize..].chunks_exact(16).enumerate() {
        let row = row as u64;
        let time = f64::from_le_bytes(chunk[..8].try_into().expect("eight bytes"));
        let value = f64::from_le_bytes(chunk[8..].try_into().expect("eight bytes"));
        assert_eq!(
            (time.to_bits(), value.to_bits()),
            ((row as f64 * STEP_S).to_bits(), sample(row).to_bits()),
            "row {row}"
        );
    }
}

/// A cancelled export leaves the file it was writing as it was, and nothing staged beside it.
#[test]
fn a_cancelled_export_leaves_the_destination_as_it_was() {
    let scratch = Scratch::new("cancel");
    let mut state = state_with_typed_result(stored_transient(&scratch.0, 1 << 20));
    let path = scratch.0.join("waveforms.raw");
    std::fs::write(&path, b"the reader's own file").expect("the destination is written");

    // A quarter of the two mebisamples the export reads: its time and one trace.
    cancel_jobs_past_for_tests(Some(1 << 19));
    let export = start_raw_export(&mut state, &path);
    cancel_jobs_past_for_tests(None);
    finish(&mut state, export, Duration::from_secs(120));

    assert_eq!(
        std::fs::read(&path).expect("the destination reads"),
        b"the reader's own file"
    );
    assert_eq!(scratch.files(), ["transient.rsr", "waveforms.raw"]);
    assert_eq!(
        refusal(&state),
        format!(
            "The SPICE raw export was cancelled; {} was left as it was.",
            path.display()
        )
    );
}

/// A waveform table is written as it is read, byte for byte the table the dataset writer makes
/// of the same traces: a small run of real and complex traces as CSV and TSV, and a run kept in a
/// results store, longer than the rows written at a time, without a column read whole and on a
/// job where the export picks a file.
#[test]
fn a_waveform_table_is_written_as_it_is_read_byte_for_byte() {
    use rspice_formats::waveform_io::result::{project_waveforms, write_delimited_waveforms};
    use rspice_formats::waveform_io::{WaveformFormat, WaveformWriter};
    let tables = |analysis: &AnalysisResult, delimiter: char| {
        let waveforms = analysis.waveforms.iter().collect::<Vec<_>>();
        let mut streamed = Vec::new();
        write_delimited_waveforms(analysis, &waveforms, delimiter, &mut streamed)
            .expect("the table is written as it is read");
        let format = if delimiter == ',' {
            WaveformFormat::Csv
        } else {
            WaveformFormat::Tsv
        };
        let dataset = project_waveforms(analysis, &waveforms, false).expect("the traces project");
        let whole = WaveformWriter::new(format)
            .write_text(&dataset)
            .expect("the dataset is written");
        (
            String::from_utf8(streamed).expect("the table is text"),
            whole,
        )
    };
    let transient = AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
        RetainedTrace::new(
            "V(a,\"b\")",
            vec![0.0, 1.0e-9, 2.5e-9],
            vec![0.1, f64::NAN, -3.0],
            "#00aaff",
        )
        .with_unit("V"),
        RetainedTrace::new(
            "I(R1)",
            vec![0.0, 1.0e-9, 2.5e-9],
            vec![1.0e-3, 2.0e-3, 0.0],
            "#ff8800",
        )
        .with_unit("A"),
    ]);
    let ac = AnalysisResult::new(2, AnalysisType::Ac, "AC").with_waveforms(vec![
        RetainedTrace::new(
            "|V(out)|",
            vec![1.0, 10.0, 100.0],
            vec![1.0, 0.5, 0.1],
            "#00aaff",
        )
        .with_complex_components("V(out)", vec![1.0, 0.3, -0.1], vec![0.0, -0.4, 0.0]),
    ]);
    for analysis in [&transient, &ac] {
        for delimiter in [',', '\t'] {
            let (streamed, whole) = tables(analysis, delimiter);
            assert_eq!(
                streamed, whole,
                "{:?} with {delimiter:?}",
                analysis.analysis_type
            );
        }
    }

    // Three chunks of rows and a few more, kept in a results store.
    const ROWS: u64 = 3 * (1 << 16) + 7;
    let scratch = Scratch::new("table");
    let stored = stored_transient(&scratch.0, ROWS);
    let work = ColumnWork::read();
    let mut streamed = Vec::new();
    let waveforms = stored.waveforms.iter().collect::<Vec<_>>();
    let table = write_delimited_waveforms(&stored, &waveforms, ',', &mut streamed)
        .expect("the stored table is written");
    assert_eq!(
        work.since().stored_reads,
        0,
        "no stored column is read whole"
    );
    assert_eq!((table.signals, table.points), (1, ROWS as usize));
    let (_, whole) = tables(&stored, ',');
    assert!(streamed == whole.as_bytes(), "the stored table differs");

    let mut state = state_with_typed_result(stored);
    state
        .model
        .preferences
        .set_choice(crate::workbench::ChoicePreference::EngineeringExport, 0)
        .expect("a CSV preference");
    let path = scratch.0.join("waveforms.csv");
    let export = action_export_dataset_with_io(
        &mut state.results_parts(),
        &FileExportIo(path.clone()),
        &DatasetExportChoice::default(),
    )
    .unwrap_or_else(|| panic!("the export starts: {}", last_log_message(&state)));
    finish(&mut state, export, Duration::from_secs(120));
    assert!(
        last_log_message(&state).starts_with("Exported CSV: "),
        "{}",
        last_log_message(&state)
    );
    assert!(
        std::fs::read(&path).expect("the export reads") == whole.as_bytes(),
        "the exported file differs"
    );
}

/// Every other format that writes a run's samples writes a run kept in a results store as it
/// reads it: its writer reads no stored column whole, the window's frames read no column while
/// the export starts and its job writes, and the file reads back as the run, every sample bit
/// for bit. NumPy (one array and an archive), MATLAB, HDF5, both bundles and a PWL source.
#[test]
fn every_sample_format_writes_a_stored_run_as_it_reads_it() {
    use crate::workbench::workflows::result_import_workflow::{
        exported_waveform_limits, parse_result_dataset,
    };
    use rspice_formats::native_bundle::NativeBundleKind;
    use rspice_formats::waveform_io::result::ExportMember;

    // Three blocks of rows and a few more.
    const ROWS: u64 = 3 * (1 << 16) + 7;
    let scratch = Scratch::new("formats");
    let analysis = stored_transient(&scratch.0, ROWS);
    let waveforms = analysis.waveforms.iter().collect::<Vec<_>>();
    let members = [ExportMember::new(&analysis, waveforms.clone())];
    let limits = exported_waveform_limits();
    let sink = &mut std::io::sink();
    let work = ColumnWork::read();
    rspice_formats::numpy::result::write_npy(&analysis, &waveforms, limits, sink)
        .expect("the array writes");
    rspice_formats::numpy::result::write_npz(&members, limits, sink).expect("the archive writes");
    rspice_formats::matlab::result::write_matlab(&members, limits, sink)
        .expect("the MAT file writes");
    rspice_formats::hdf5::result::write_hdf5(&members, limits, sink).expect("the HDF5 writes");
    for kind in [NativeBundleKind::Result, NativeBundleKind::Dataset] {
        rspice_formats::native_bundle::result::write_native_bundle(kind, &members, sink)
            .expect("the bundle writes");
    }
    super::super::pwl::write_pwl("TRAN", &analysis.waveforms[0], sink).expect("the PWL writes");
    assert_eq!(
        work.since().stored_reads,
        0,
        "no stored column is read whole"
    );

    // The same trace held in memory, which the PWL source of the stored one equals byte for byte.
    let held = RetainedTrace::new(
        "V(s0)",
        (0..ROWS).map(|row| row as f64 * STEP_S).collect::<Vec<_>>(),
        (0..ROWS).map(sample).collect::<Vec<_>>(),
        "#00aaff",
    )
    .with_unit("V");
    let mut held_pwl = Vec::new();
    super::super::pwl::write_pwl("TRAN", &held, &mut held_pwl).expect("the held PWL writes");

    let mut state = state_with_typed_result(analysis);
    for (choice, name) in [
        (6, "waveforms.npy"),
        (7, "waveforms.npz"),
        (9, "waveforms.mat"),
        (8, "waveforms.h5"),
        (3, "waveforms.rspiceresult"),
        (4, "waveforms.rspicedata"),
        (12, "waveforms.inc"),
    ] {
        state
            .model
            .preferences
            .set_choice(
                crate::workbench::ChoicePreference::EngineeringExport,
                choice,
            )
            .expect("an export preference");
        let path = scratch.0.join(name);
        let work = ColumnWork::read();
        let export = action_export_dataset_with_io(
            &mut state.results_parts(),
            &FileExportIo(path.clone()),
            &DatasetExportChoice::default(),
        )
        .unwrap_or_else(|| panic!("{name}: the export starts: {}", last_log_message(&state)));
        let started = Instant::now();
        let mut running = Some(export);
        while let Some(export) = running.take() {
            running = finish_export_job(&mut state.results_parts(), export);
            if running.is_some() {
                assert!(
                    started.elapsed() < Duration::from_secs(600),
                    "{name}: the export ends"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert_eq!(work.since(), ColumnWork::default(), "{name}");
        assert!(
            last_log_message(&state).starts_with("Exported "),
            "{name}: {}",
            last_log_message(&state)
        );
        let bytes = std::fs::read(&path).expect("the export reads");
        if choice == 12 {
            assert!(bytes == held_pwl, "{name}: the stored source differs");
            continue;
        }
        let parsed = parse_result_dataset(name, &bytes)
            .unwrap_or_else(|error| panic!("{name}: the export reads back: {error}"));
        // One array keeps no names, and MATLAB keeps the name as an identifier: the one signal
        // read back is the trace.
        let [trace] = parsed.waveforms.as_slice() else {
            panic!("{name}: one trace reads back");
        };
        let (x, y) = (
            trace.x.read_whole().expect("the time reads"),
            trace.y.read_whole().expect("the values read"),
        );
        assert_eq!((x.len(), y.len()), (ROWS as usize, ROWS as usize), "{name}");
        for row in 0..ROWS {
            let at = row as usize;
            assert_eq!(
                (x[at].to_bits(), y[at].to_bits()),
                ((row as f64 * STEP_S).to_bits(), sample(row).to_bits()),
                "{name}: row {row}"
            );
        }
    }
}

/// A run of 10 GiB of samples, past what the computer can hold, exports as a rawfile written as
/// it is read. Run by hand, alone; it needs about 16 GiB free on the target volume.
// Run by hand to read its times, so it prints them.
#[allow(clippy::print_stdout)]
#[test]
#[ignore = "writes a 10 GiB segment and an 11 GB rawfile; run by hand"]
fn a_stored_run_larger_than_memory_exports_as_a_rawfile() {
    const ROWS: u64 = 671_088_640;
    let scratch = Scratch::new("beyond");
    let free = available_bytes(&scratch.0).expect("the target volume states its free space");
    assert!(
        free > 18 << 30,
        "{free} bytes free; the run needs about 16 GiB"
    );
    let started = Instant::now();
    let analysis = stored_transient(&scratch.0, ROWS);
    let written = started.elapsed();
    let mut state = state_with_typed_result(analysis);
    let path = scratch.0.join("waveforms.raw");

    let started = Instant::now();
    let export = start_raw_export(&mut state, &path);
    finish(&mut state, export, Duration::from_secs(3600));
    let exported = started.elapsed();
    assert!(
        last_log_message(&state).starts_with("Exported SPICE raw: "),
        "{}",
        last_log_message(&state)
    );

    let mut file = std::fs::File::open(&path).expect("the export opens");
    let values = values_start(&mut file);
    let size = file.metadata().expect("the export's size").len();
    assert_eq!(size, values + ROWS * 16);
    for row in [0, ROWS / 3, ROWS / 2 + 12_345, ROWS - 1] {
        let (time, value) = written_row(&mut file, values, row);
        assert_eq!(
            (time.to_bits(), value.to_bits()),
            ((row as f64 * STEP_S).to_bits(), sample(row).to_bits()),
            "row {row}"
        );
    }
    println!(
        "{ROWS} rows: segment written in {:.1} s; exported, {size} bytes, in {:.1} s",
        written.as_secs_f64(),
        exported.as_secs_f64()
    );
}

/// The event list of a run goes to its file on a job, a row at a time, and says how much of it
/// is written: what the list holds, not what a store reads.
#[test]
fn an_event_list_is_written_on_a_job() {
    const EVENTS: usize = 40_000;
    let scratch = Scratch::new("events");
    let points = (0..EVENTS)
        .map(|index| crate::state::DigitalEventPointEvidence {
            time_s: index as f64 * 1.0e-9,
            value_code: (index % 2) as u8,
        })
        .collect::<Vec<_>>();
    let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "TRAN");
    analysis.result_payload = Some(crate::state::AnalysisResultPayload::TransientEvents {
        voltage_impulses: None,
        current_impulses: None,
        digital_traces: vec![crate::state::DigitalEventTraceEvidence {
            node_name: "clk".to_owned(),
            points: points.into(),
        }],
        real_traces: Vec::new(),
        digital_buses: Vec::new(),
        hdl_sources: Vec::new(),
    });
    assert_eq!(
        super::super::report::event_rows(&analysis),
        Some(EVENTS as u64 + 1)
    );
    let whole = super::report_file(&analysis).expect("the list is a report");
    let mut state = state_with_typed_result(analysis);
    state.results.results.session.viewer = crate::workbench::ResultViewer::Events;
    let path = scratch.0.join("events.csv");
    let export = action_export_dataset_with_io(
        &mut state.results_parts(),
        &FileExportIo(path.clone()),
        &DatasetExportChoice::default(),
    )
    .unwrap_or_else(|| panic!("the export starts: {}", last_log_message(&state)));
    finish(&mut state, export, Duration::from_secs(60));
    let written = std::fs::read_to_string(&path).expect("the list is written");
    assert_eq!(written.lines().count(), EVENTS + 1);
    assert_eq!(written, whole.contents);
}
