use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rspice_results::store_reader::{SegmentBytes, StoreReader};
use rspice_results::waveform::{ColumnSource, StoredWindow, WaveformValues, WindowLead};
use rspice_results_store::{
    RunMeta, RunStatus, RunWriter, Schema, SegmentReader, Signal, SignalKind,
};

use super::*;

/// The free space a segment's disk watch reads, given the segment.
pub(crate) type SegmentFreeSpace = Box<dyn Fn(&Path) -> rspice_results_store::FreeSpace>;

/// Free space of `quota` bytes less what the segment holds, as a volume of that size would have.
pub(crate) fn quota(quota: u64) -> SegmentFreeSpace {
    Box::new(move |segment: &Path| {
        let segment = segment.to_path_buf();
        Arc::new(move || {
            Some(quota.saturating_sub(fs::metadata(&segment).map_or(0, |meta| meta.len())))
        })
    })
}

thread_local! {
    /// The free space a run on this thread's disk watch reads instead of its volume's.
    pub(crate) static FREE_SPACE: std::cell::RefCell<Option<SegmentFreeSpace>> =
        const { std::cell::RefCell::new(None) };
}

/// An empty folder of the test's own under the temporary folder.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rspice-store-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_sweep_deletes_only_folders_no_live_process_holds() {
    let root = scratch("sweep");
    let folder = |name: &str| {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("transient-0.rsr"), b"rows").unwrap();
        dir
    };
    // A live process: its lock is held.
    let live = folder("rspice-results-1-a-0");
    let held = File::create(lock_path(&live)).unwrap();
    held.try_lock().unwrap();
    // A process that ended: its lock is free.
    let ended = folder("rspice-results-2-b-0");
    File::create(lock_path(&ended)).unwrap();
    // A sweep that died between deleting a lock and its folder.
    let orphan = folder("rspice-results-3-c-0");
    // What the person who named this folder keeps in it.
    let theirs = folder("measurements");

    let now = SystemTime::now();
    assert!(
        sweep(&root, now).is_empty(),
        "what was just made may be a process still making it"
    );
    let later = now + Duration::from_secs(120);
    let mut deleted = sweep(&root, later);
    deleted.sort();
    assert_eq!(deleted, vec![ended.clone(), orphan.clone()]);
    assert!(live.join("transient-0.rsr").exists() && lock_path(&live).exists());
    assert!(!ended.exists() && !lock_path(&ended).exists() && !orphan.exists());
    drop(held);
    assert_eq!(sweep(&root, later), vec![live.clone()]);
    assert!(!live.exists() && theirs.join("transient-0.rsr").exists());
    fs::remove_dir_all(&root).unwrap();
}

/// A run's segments go to the drive it started on, whatever folder is named meanwhile. A store
/// folder something deleted is made again, and a folder that cannot be made is refused by name
/// and tried again by the next run.
#[test]
fn a_store_folder_is_made_again_and_a_failure_is_not_remembered() {
    let root = scratch("again");
    let named = root.join("results");
    let guard = Arc::new(DiskGuard::new(Arc::new(|| None), 0));
    let _drive = install_run_drive(
        RunDrive {
            guard,
            root: named.clone(),
        },
        Arc::new(|| false),
    );
    // A file stands where the folder should be.
    fs::write(&named, b"").unwrap();
    let refusal = create_segment().err().expect("no folder can be made there");
    assert!(
        refusal.starts_with(&named.display().to_string()),
        "{refusal}"
    );
    assert!(try_results_folder(&named).is_err());
    fs::remove_file(&named).unwrap();

    try_results_folder(&named).unwrap();
    assert_eq!(
        fs::read_dir(&named).unwrap().count(),
        0,
        "the try leaves nothing"
    );
    let (first, io) = create_segment().unwrap();
    drop(io);
    assert!(first.starts_with(&named));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(first.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    fs::remove_dir_all(first.parent().unwrap()).unwrap();
    let (second, io) = create_segment().unwrap();
    drop(io);
    assert!(second.exists() && second.parent() != first.parent());
    PROCESS_STORES
        .lock()
        .unwrap()
        .retain(|stores| stores.root != named);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_process_holds_its_store_folder_and_a_sweep_keeps_it() {
    let (path, io) = create_segment().unwrap();
    drop(io);
    let dir = path.parent().unwrap().to_owned();
    let deleted = sweep(&stores_root(), SystemTime::now() + Duration::from_secs(120));
    assert!(!deleted.contains(&dir));
    assert!(path.exists());
    fs::remove_file(path).unwrap();
}

#[test]
fn a_stored_column_reads_any_window_across_chunks_and_its_segment_goes_with_the_last_reader() {
    let mut signal = Signal::new("out", "V", SignalKind::Real);
    signal.quantity = "voltage".to_owned();
    let schema = Schema {
        x: Default::default(),
        signals: vec![signal],
    };
    let (path, io) = create_segment().unwrap();
    let mut writer = RunWriter::create(io, &schema, &RunMeta::default()).unwrap();
    let rows = 10_000u64;
    for row in 0..rows {
        writer.push_row(row as f64, &[row as f64 * 0.5]).unwrap();
    }
    let (_, io) = writer.finish(RunStatus::Completed).unwrap();
    let reader = SegmentReader::open(Box::new(io.into_file()) as SegmentBytes).unwrap();
    assert!(
        reader.chunk_spans().len() > 2,
        "the rows span several chunks"
    );
    let run = Arc::new(StoredRun::temporary(StoreReader::new(reader), path.clone()));
    let time = StoredColumn::new(run.clone(), None, "time".to_owned());
    let out = StoredColumn::new(run.clone(), Some(0), "v(out)".to_owned());
    drop(run);
    let window = |first, rows| StoredWindow {
        first,
        rows,
        lead: WindowLead::None,
    };
    let axis = WaveformValues::stored(time, window(4000, 5000)).unwrap();
    let values = WaveformValues::stored(out.clone(), window(1, rows - 1)).unwrap();
    assert_eq!(axis.len(), 5000);
    assert!(
        axis.read_whole()
            .unwrap()
            .iter()
            .enumerate()
            .all(|(index, &x)| x == (4000 + index) as f64)
    );
    assert!(
        values
            .read_whole()
            .unwrap()
            .iter()
            .enumerate()
            .all(|(index, &y)| y == (1 + index) as f64 * 0.5)
    );
    let mut past = vec![0.0; 2];
    assert!(out.read(rows - 1, &mut past).is_err());
    drop((axis, values, out));
    assert!(!path.exists(), "the last column took its segment with it");
}

#[test]
fn a_stored_waveform_tiles_fits_and_reads_cursors_from_its_store_as_from_its_values() {
    let schema = Schema {
        x: Default::default(),
        signals: vec![Signal::new("out", "V", SignalKind::Real)],
    };
    let (path, io) = create_segment().unwrap();
    let mut writer = RunWriter::create(io, &schema, &RunMeta::default()).unwrap();
    let rows = 60_000u64;
    let time = |row: u64| row as f64 * 1.0e-6;
    let value = |row: u64| (row as f64 * 2.0e-4).sin() * 3.0 - 1.0;
    for row in 0..rows {
        writer.push_row(time(row), &[value(row)]).unwrap();
    }
    let (_, io) = writer.finish(RunStatus::Completed).unwrap();
    let reader = SegmentReader::open(Box::new(io.into_file()) as SegmentBytes).unwrap();
    let run = Arc::new(StoredRun::temporary(StoreReader::new(reader), path));
    // An output window from 1.5 us past row 100: a lead between rows 100 and 101, as the
    // transient's own output start makes one.
    let start = time(100) + 0.5e-6;
    let window = |lead| StoredWindow {
        first: 101,
        rows: rows - 101,
        lead,
    };
    let axis = WaveformValues::stored(
        StoredColumn::new(run.clone(), None, "time".to_owned()),
        window(WindowLead::Value(start)),
    )
    .unwrap();
    let out = WaveformValues::stored(
        StoredColumn::new(run.clone(), Some(0), "out".to_owned()),
        window(WindowLead::Interpolated(0.5)),
    )
    .unwrap();
    assert!(axis.is_ascending_axis() && !out.is_ascending_axis());
    assert_eq!(axis.ends(), Some((start, time(rows - 1))));

    // What the same samples give read whole, from copies that do not share the windows.
    let (x, y) = (
        axis.read_whole().unwrap().to_vec(),
        out.read_whole().unwrap().to_vec(),
    );
    let linear = rspice_results::sampling::SampleInterpolation::Linear;
    let cubic = rspice_results::sampling::SampleInterpolation::MonotoneCubic;
    for at in [
        0.0,
        start,
        start + 0.2e-6,
        time(4_096) + 0.3e-6,
        0.03,
        time(rows - 1),
        1.0,
    ] {
        for interpolation in [linear, cubic] {
            let whole = rspice_results::sampling::sample_at_with(&x, &y, at, interpolation);
            let read = out.value_at(&axis, at, interpolation).unwrap();
            assert_eq!(read.to_bits(), whole.to_bits(), "{at} by {interpolation:?}");
        }
    }

    let extent = out.extent_over(&axis, None).unwrap();
    let finite = |values: &[f64]| {
        values
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| {
                (lo.min(v), hi.max(v))
            })
    };
    assert_eq!((extent.min, extent.max), finite(&y));
    let (x0, x1) = (0.01, 0.02);
    let inside: Vec<f64> = x
        .iter()
        .zip(&y)
        .filter(|(t, _)| (x0..=x1).contains(*t))
        .map(|(_, v)| *v)
        .collect();
    let windowed = out.extent_over(&axis, Some((x0, x1))).unwrap();
    assert_eq!((windowed.min, windowed.max), finite(&inside));

    // A printed figure draws it from the store's tiles: two points to a pixel column at most,
    // over the whole run's span and value range, as it draws the same samples held in memory.
    use rspice_results::visualization_document::figure_points;
    let held = (
        WaveformValues::from(x.clone()),
        WaveformValues::from(y.clone()),
    );
    for (columns, range) in [(256, None), (1_000, Some((x0, x1)))] {
        let (fx, fy) = figure_points(&axis, &out, range, columns).unwrap();
        let (hx, hy) = figure_points(&held.0, &held.1, range, columns).unwrap();
        assert!(
            fx.len() <= 2 * columns + 2 && fx.len() == fy.len(),
            "{}",
            fx.len()
        );
        let span = range.unwrap_or((start, time(rows - 1)));
        let drawn = finite(&fy);
        match range {
            None => {
                assert_eq!((fx[0], fx[fx.len() - 1]), span);
                assert_eq!(drawn, finite(&y));
            }
            Some(_) => assert_eq!(drawn, finite(&inside)),
        }
        assert_eq!(drawn, finite(&hy), "{columns} columns");
        assert_eq!((fx[0], fx[fx.len() - 1]), (hx[0], hx[hx.len() - 1]));
    }

    // The lead is the first pixel's: a tile of the window's start holds it.
    let Some(rspice_results::waveform::ColumnTile::Samples { x: xs, y: ys, .. }) =
        out.tile_over(&axis, 0.0, time(103), 400)
    else {
        panic!("a few rows tile as samples");
    };
    assert_eq!(xs, &x[..4]);
    assert_eq!(ys, &y[..4]);
    assert!(out.tile_over(&axis, 0.0, 0.05, 400).is_some());
    // A window over other rows of the axis is not this waveform's axis: read the values instead.
    let other = WaveformValues::stored(
        StoredColumn::new(run, None, "time".to_owned()),
        StoredWindow {
            first: 0,
            rows: 10,
            lead: WindowLead::None,
        },
    )
    .unwrap();
    assert!(out.tile_over(&other, 0.0, 1.0, 10).is_none());
}

#[test]
fn a_segment_left_without_its_end_closes_again_on_its_rows_and_states_its_digest() {
    let schema = Schema {
        x: Default::default(),
        signals: vec![Signal::new("out", "V", SignalKind::Real)],
    };
    let (path, io) = create_segment().unwrap();
    let mut writer =
        rspice_results_store::SegmentWriter::create(io, &schema, &RunMeta::default()).unwrap();
    for row in 0..10_000u64 {
        writer
            .push_row(row as f64 * 1e-9, &[row as f64 * 0.5])
            .unwrap();
    }
    // The run stops here: the rows of its whole chunks are on disk, its `END` is not.
    drop(writer);
    let recovered = SegmentReader::open(FileIo::open(&path).unwrap()).unwrap();
    assert_eq!(
        *recovered.state(),
        rspice_results_store::SegmentState::Recovered
    );
    let kept = recovered.rows();
    assert!(kept > 0, "whole chunks were kept");
    // The digest of exactly those rows: a run that wrote them and ended there. (The summaries are
    // part of the digest, so the recovered segment, which lacks the summaries its close writes,
    // does not state it.)
    let (x, values) = (
        recovered.read_x(0, kept as usize).unwrap(),
        recovered.read_slot(0, 0, kept as usize).unwrap(),
    );
    let mut fresh = rspice_results_store::SegmentWriter::create(
        rspice_results_store::MemoryIo::new(),
        &schema,
        &RunMeta::default(),
    )
    .unwrap();
    fresh.push_rows(&x, &values).unwrap();
    let read = fresh.finish(RunStatus::Completed).unwrap().0.digest;
    drop(recovered);

    let closed = close_recovered_segment(
        &path,
        RunStatus::Stopped(rspice_results_store::StopReason::StorageBudget),
    )
    .expect("the segment closes again");
    assert_eq!(closed.rows(), kept, "closing kept every row");
    let rspice_results_store::SegmentState::Complete { digest, .. } = closed.state() else {
        panic!("the segment states its end");
    };
    assert_eq!(*digest, read, "the digest is that of the rows it kept");
    let run = StoredRun::temporary(StoreReader::new(closed), path.clone()).shared();
    assert_eq!(
        run.reader().digest(),
        Some(read),
        "its columns have an identity"
    );
    drop(run);
    assert!(!path.exists());
}
