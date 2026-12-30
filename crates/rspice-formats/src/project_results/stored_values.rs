//! A saved waveform's samples, or the window of a kept segment's column that holds them.
//!
//! A stored run's waveforms are written as [`ColumnReference`]s and its event histories as
//! references to signals, so a saved project, recovery or session holds no samples of a stored
//! run and writing it reads none: the segments are kept beside the file
//! ([`super::ProjectSimulationResultsData::stored_segments`]). A file is written inside
//! [`saving_file`], which refuses a waveform that holds its samples in memory instead of writing
//! them: every run is in the store before its file is written. Outside it (a hardcopy worker's
//! snapshot, a command-line artifact) samples in memory are written as they are, and a snapshot
//! for a reader in another memory writes each stored window with the rows it reads
//! ([`super::carrying_rows`]). A file for another person has no results store beside it and holds
//! the samples ([`super::TextWithSamples`]). A series kept as its changes is written as those
//! everywhere: it is in no segment, and holds as much as the event history beside it.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use rspice_results::store_reader::{ColumnReference, SegmentDigest as Digest, writing_references};
use rspice_results::waveform::{SampleChanges, SharedWaveformValues};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::carried_windows::{WindowWire, carried_values, carrying};
use super::with_samples::{self, holds_samples};
use crate::numeric::sample_serde;

thread_local! {
    static SAVING_FILE: Cell<bool> = const { Cell::new(false) };
    /// The x axes the run being read has had whole, in order.
    static READ_AXES: RefCell<Option<Vec<SharedWaveformValues>>> = const { RefCell::new(None) };
    /// The x axis windows the run being read has met, each read as one waveform: every signal of
    /// a run names the same window of its segment's x column.
    static RUN_AXES: RefCell<Option<Vec<(ColumnReference, SharedWaveformValues)>>> =
        const { RefCell::new(None) };
}

/// What a file write that met samples in memory says.
pub const SAMPLES_IN_MEMORY: &str = "a waveform holds its samples in memory, and a saved file \
     names results store segments only: keep the run in the results store first";

/// Run `write` as a project, recovery or session file is written: every waveform and event
/// history is written as the window of the results store column or signal it reads, and one that
/// holds its samples in memory fails the write. A saved file holds no samples.
pub fn saving_file<T>(write: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SAVING_FILE.with(|saving| saving.set(self.0));
        }
    }
    let _restore = Restore(SAVING_FILE.with(|saving| saving.replace(true)));
    writing_references(write)
}

fn saving() -> bool {
    SAVING_FILE.with(Cell::get)
}

/// Whether two waveforms are one x axis: the same samples in memory, or the same stored window.
pub(super) fn same_axis(a: &SharedWaveformValues, b: &SharedWaveformValues) -> bool {
    match (ColumnReference::of(a), ColumnReference::of(b)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => SharedWaveformValues::ptr_eq(a, b),
        _ => false,
    }
}

/// A run's analyses. Where samples are written, the axes shared are this run's own.
pub fn serialize_run_analyses<S: Serializer, T: Serialize>(
    analyses: &[T],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    with_samples::next_run();
    analyses.serialize(serializer)
}

/// An x axis: its stored window, or, outside [`saving_file`], its values.
pub fn serialize_axis<S: Serializer>(
    values: &SharedWaveformValues,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if holds_samples() {
        return with_samples::serialize_axis(values, serializer);
    }
    match ColumnReference::of(values) {
        Some(reference) => serialize_window(reference, values, serializer),
        None if saving() => Err(serde::ser::Error::custom(SAMPLES_IN_MEMORY)),
        None => values.serialize(serializer),
    }
}

/// Samples: their stored window, or, outside [`saving_file`], the samples with an unavailable one
/// written as null.
pub fn serialize_samples<S: Serializer>(
    values: &SharedWaveformValues,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if let Some(changes) = values.changes() {
        return ChangesWire::serialize(changes, serializer);
    }
    if holds_samples() {
        return with_samples::serialize_column(values, serializer);
    }
    match ColumnReference::of(values) {
        Some(reference) => serialize_window(reference, values, serializer),
        None if saving() => Err(serde::ser::Error::custom(SAMPLES_IN_MEMORY)),
        None => sample_serde::serialize_shared(values, serializer),
    }
}

/// A stored window: the window `reference` names, with the rows it reads when the snapshot is for
/// a reader in another memory.
fn serialize_window<S: Serializer>(
    reference: ColumnReference,
    values: &SharedWaveformValues,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if carrying() {
        WindowWire::carrying(reference, values)
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    } else {
        reference.serialize(serializer)
    }
}

/// A run's analyses, every waveform among them that names an x axis window it has met reading
/// that window's one waveform: after a reopen the signals of a run share one axis, as they do
/// on the run that wrote them, and a reader of the whole axis holds one copy of it.
pub fn deserialize_run_analyses<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    struct Restore(
        Option<Vec<(ColumnReference, SharedWaveformValues)>>,
        Option<Vec<SharedWaveformValues>>,
    );
    impl Drop for Restore {
        fn drop(&mut self) {
            let (windows, whole) = (self.0.take(), self.1.take());
            RUN_AXES.with(|axes| *axes.borrow_mut() = windows);
            READ_AXES.with(|axes| *axes.borrow_mut() = whole);
        }
    }
    let _restore = Restore(
        RUN_AXES.with(|axes| axes.borrow_mut().replace(Vec::new())),
        READ_AXES.with(|axes| axes.borrow_mut().replace(Vec::new())),
    );
    Vec::<T>::deserialize(deserializer)
}

/// The waveform of the window `reference` names, the one the run being read already has for an
/// x axis window it met before; read from `held` when the snapshot carried the window's rows.
fn referenced_values(
    reference: ColumnReference,
    held: Option<Vec<f64>>,
) -> Result<SharedWaveformValues, String> {
    let axis = reference.column == 0;
    let met = || {
        RUN_AXES.with(|axes| {
            axes.borrow().as_ref().and_then(|axes| {
                axes.iter()
                    .find(|(met, _)| *met == reference)
                    .map(|(_, values)| values.clone())
            })
        })
    };
    if axis && let Some(values) = met() {
        return Ok(values);
    }
    let values = match held {
        Some(held) => carried_values(&reference, held)?,
        None => super::unread_segments::values(&reference)?,
    };
    if axis {
        RUN_AXES.with(|axes| {
            if let Some(axes) = axes.borrow_mut().as_mut() {
                axes.push((reference, values.clone()));
            }
        });
    }
    Ok(values)
}

pub fn deserialize_axis<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<SharedWaveformValues, D::Error> {
    deserializer.deserialize_any(Values { nullable: false })
}

pub fn deserialize_samples<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<SharedWaveformValues, D::Error> {
    deserializer.deserialize_any(Values { nullable: true })
}

/// An analysis's payload, its stored event histories written as references. A snapshot for a
/// reader in another memory writes their changes instead, as it carries a stored window's rows:
/// that reader holds none of the segments a reference names.
pub fn serialize_payload<T: Serialize, S: Serializer>(
    payload: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if carrying() || holds_samples() {
        return payload.serialize(serializer);
    }
    writing_references(|| payload.serialize(serializer))
}

struct Values {
    nullable: bool,
}

/// The key that tells a series kept as its changes from a window of a stored column.
const CHANGES: &str = "changes";

/// A series kept as its changes, under [`CHANGES`]: how many rows it holds, the rows it changes
/// at and the value it takes at each, an unavailable one null.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangesWire {
    rows: usize,
    at: Vec<usize>,
    #[serde(deserialize_with = "sample_serde::deserialize")]
    values: Vec<f64>,
}

impl ChangesWire {
    fn serialize<S: Serializer>(changes: &SampleChanges, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Changes<'a> {
            rows: usize,
            at: &'a [usize],
            #[serde(serialize_with = "sample_serde::serialize")]
            values: &'a [f64],
        }
        serializer.collect_map([(
            CHANGES,
            Changes {
                rows: changes.rows(),
                at: changes.at(),
                values: changes.values(),
            },
        )])
    }
}

/// A map whose first key was read to see what the map is.
struct FirstKey<A> {
    key: Option<String>,
    rest: A,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for FirstKey<A> {
    type Error = A::Error;

    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        match self.key.take() {
            Some(key) => seed
                .deserialize(serde::de::value::StringDeserializer::new(key))
                .map(Some),
            None => self.rest.next_key_seed(seed),
        }
    }

    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, A::Error> {
        self.rest.next_value_seed(seed)
    }
}

impl<'de> Visitor<'de> for Values {
    type Value = SharedWaveformValues;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("waveform samples, or the window of a results store's column")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let seq = serde::de::value::SeqAccessDeserializer::new(seq);
        if self.nullable {
            sample_serde::deserialize(seq).map(SharedWaveformValues::from)
        } else {
            let axis = Vec::<f64>::deserialize(seq).map(SharedWaveformValues::from)?;
            READ_AXES.with(|axes| {
                if let Some(axes) = axes.borrow_mut().as_mut() {
                    axes.push(axis.clone());
                }
            });
            Ok(axis)
        }
    }

    /// The x axis at this place among those the run has had whole.
    fn visit_u64<E: serde::de::Error>(self, index: u64) -> Result<Self::Value, E> {
        READ_AXES
            .with(|axes| {
                let axes = axes.borrow();
                let index = usize::try_from(index).ok()?;
                axes.as_ref()?.get(index).cloned()
            })
            .filter(|_| !self.nullable)
            .ok_or_else(|| E::custom("a waveform names an x axis its run does not hold"))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let key = map.next_key::<String>()?;
        if self.nullable && key.as_deref() == Some(CHANGES) {
            let ChangesWire { rows, at, values } = map.next_value()?;
            if map.next_key::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom(
                    "a series kept as its changes states something else beside them",
                ));
            }
            return SampleChanges::new(rows, at, values)
                .map(SharedWaveformValues::from)
                .map_err(serde::de::Error::custom);
        }
        let map = FirstKey { key, rest: map };
        let (reference, held) =
            WindowWire::deserialize(serde::de::value::MapAccessDeserializer::new(map))?
                .into_parts();
        // Rows read in place of their segment are not checked against its digest: only a
        // snapshot read as one carrying them may hold them, never a saved file.
        if held.is_some() && !carrying() {
            return Err(serde::de::Error::custom(
                "a saved result names results store windows and carries none of their rows",
            ));
        }
        referenced_values(reference, held).map_err(serde::de::Error::custom)
    }
}

/// The folder that keeps the segments the results saved in `file` read: `results/<file stem>`
/// beside it, so two projects in one folder never share, and never delete, each other's.
pub fn segment_folder(file: &std::path::Path) -> std::path::PathBuf {
    let stem = file
        .file_stem()
        .map_or_else(|| "project".into(), |stem| stem.to_os_string());
    file.parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("results")
        .join(stem)
}

/// A segment saved results read: its logical digest, and the file it is read from now when that
/// file is still there to keep a copy of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSegment {
    pub digest: Digest,
    pub source: Option<std::path::PathBuf>,
}

/// Each segment `analyses` read, once, in the order they read them.
fn segments_of<'a>(
    analyses: impl Iterator<Item = &'a super::ProjectAnalysisResult>,
) -> Vec<StoredSegment> {
    use rspice_results::analysis_payload::AnalysisResultPayload;
    let mut segments: Vec<StoredSegment> = Vec::new();
    let mut add = |identity: Option<([u8; 32], u64)>, store: String| {
        let Some((digest, _)) = identity else {
            return;
        };
        let digest = Digest(digest);
        if segments.iter().any(|segment| segment.digest == digest) {
            return;
        }
        // A window read before its segment's first check names the segment, not a file: the
        // file is the one the folders hold under its name, which a save copies all the same.
        let source = std::path::PathBuf::from(store);
        let source = if source.is_file() {
            Some(source)
        } else {
            super::unread_segments::kept_file(&rspice_results::store_reader::kept_segment_name(
                &digest,
            ))
        };
        segments.push(StoredSegment { digest, source });
    };
    for analysis in analyses {
        for waveform in &analysis.waveforms {
            let complex = waveform.complex.iter().flat_map(|c| [&c.real, &c.imag]);
            for values in [&waveform.x, &waveform.y].into_iter().chain(complex) {
                if let Some((source, _)) = values.stored_window() {
                    add(source.identity(), source.store());
                }
            }
        }
        if let Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            ..
        }) = analysis.result_payload.as_ref()
        {
            let digital = digital_traces
                .iter()
                .map(|trace| trace.points.stored_source());
            let real = real_traces.iter().map(|trace| trace.points.stored_source());
            for source in digital.chain(real).flatten() {
                add(source.identity(), source.store());
            }
        }
    }
    segments
}

/// Why the first waveform or event history of `analyses` that cannot be read cannot be. One
/// whose own kept file is still being checked is not unreadable.
fn unread_reason(analyses: &[super::ProjectAnalysisResult]) -> Option<String> {
    use rspice_results::analysis_payload::AnalysisResultPayload;
    for analysis in analyses {
        for waveform in &analysis.waveforms {
            let complex = waveform.complex.iter().flat_map(|c| [&c.real, &c.imag]);
            for values in [&waveform.x, &waveform.y].into_iter().chain(complex) {
                if let Some((source, _)) = values.stored_window()
                    && source.awaiting_check().is_none()
                    && let Err(reason) = source.read(0, &mut [])
                {
                    return Some(reason);
                }
            }
        }
        if let Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            ..
        }) = analysis.result_payload.as_ref()
        {
            let digital = digital_traces
                .iter()
                .map(|trace| trace.points.stored_source());
            let real = real_traces.iter().map(|trace| trace.points.stored_source());
            for source in digital.chain(real).flatten() {
                if source.awaiting_check().is_none()
                    && let Err(reason) = source.before(f64::NEG_INFINITY)
                {
                    return Some(reason);
                }
            }
        }
    }
    None
}

impl super::ProjectAnalysisResult {
    /// Each segment this analysis reads, once.
    pub fn stored_segments(&self) -> Vec<StoredSegment> {
        segments_of(std::iter::once(self))
    }
}

impl super::ProjectSimulationRun {
    /// Each segment this run reads, once.
    pub fn stored_segments(&self) -> Vec<StoredSegment> {
        segments_of(self.analyses.iter())
    }
}

impl super::ProjectSimulationResultsData {
    /// Each segment these results read, once, in the order their runs read them, then those the
    /// records left out may read.
    pub fn stored_segments(&self) -> Vec<StoredSegment> {
        let mut segments = segments_of(self.runs.iter().flat_map(|run| &run.analyses));
        for left_out in self.runs.left_out_segments() {
            if segments.iter().all(|held| held.digest != left_out.digest) {
                segments.push(left_out);
            }
        }
        segments
    }

    /// The runs whose results cannot be read, each with why: a kept segment gone from every
    /// folder, or one a folder holds damaged. Every other run reads its samples. A run that
    /// misses nothing but files of `elsewhere`, which are known to be on another computer, is
    /// left out.
    pub fn runs_without_results(&self, elsewhere: &HashSet<String>) -> Vec<(String, String)> {
        let is_elsewhere = |run: &super::ProjectSimulationRun| {
            let mut missing = (run.stored_segments().into_iter())
                .filter(|segment| segment.source.is_none())
                .peekable();
            missing.peek().is_some()
                && missing.all(|segment| {
                    let name = rspice_results::store_reader::kept_segment_name(&segment.digest);
                    elsewhere.contains(&name)
                })
        };
        self.runs
            .iter()
            .filter(|run| elsewhere.is_empty() || !is_elsewhere(run))
            .filter_map(|run| {
                unread_reason(&run.analyses)
                    .filter(|reason| !rspice_results::waveform::is_pending_read(reason))
                    .map(|reason| (run.label.clone(), reason))
            })
            .collect()
    }
}

/// What the reader is told of `unread`, the runs whose results cannot be read, each with why;
/// `None` when there are none.
pub fn runs_without_results_warning(unread: &[(String, String)]) -> Option<String> {
    let (shows, theirs) = match unread {
        [] => return None,
        [_] => ("That run shows", "its"),
        _ => ("Those runs show", "their"),
    };
    let each = |said: fn(&(String, String)) -> String| {
        unread.iter().map(said).collect::<Vec<_>>().join("; ")
    };
    // A browser has no folder for Locate results to look in: a run it does not keep is not here,
    // and its reason says so.
    let until = if cfg!(target_arch = "wasm32") {
        String::new()
    } else {
        format!(" until Locate results finds {theirs} results store")
    };
    let causes = if unread.len() == 1 { "Cause" } else { "Causes" };
    Some(format!(
        "The results of {} cannot be read. {shows} no samples{until}. {causes}: {}.",
        each(|(run, _)| run.clone()),
        each(|(run, reason)| format!("{run}: {reason}"))
    ))
}
