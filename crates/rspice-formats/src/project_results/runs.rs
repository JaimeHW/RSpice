//! The runs of a project file, and the records in it that are not one.
//!
//! A project file is read run by run. A record that does not read, or reads as a run that does
//! not pass its check, is left out of the history with the reason and kept as the file wrote it:
//! every later file takes it along, so nothing but the reader deletes a run.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use serde_json::value::RawValue;

use super::*;

/// The runs a file holds, newest first, and the records it holds that could not be read as one.
/// Both are one list in the file, in the order the runs were made.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectRuns {
    runs: Vec<ProjectSimulationRun>,
    pub left_out: Vec<LeftOutRun>,
}

/// A run of a project file that could not be read, or did not pass its check.
#[derive(Debug, Clone)]
pub struct LeftOutRun {
    /// Its number, when the record says it.
    pub id: Option<u64>,
    /// Its identity, when the record says it.
    pub run_id: Option<RunId>,
    /// Its name, as the history showed it.
    pub label: String,
    /// Why it was left out.
    pub reason: String,
    /// The record as the file wrote it.
    record: Arc<RawValue>,
}

impl PartialEq for LeftOutRun {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.record, &other.record) || self.record.get() == other.record.get()
    }
}

impl LeftOutRun {
    fn unread(record: Box<RawValue>, error: &serde_json::Error) -> Self {
        /// What names a run whose record does not read as one, each only when it reads.
        #[derive(Deserialize)]
        struct Name {
            #[serde(default, deserialize_with = "when_it_reads")]
            id: Option<u64>,
            #[serde(default, deserialize_with = "when_it_reads")]
            run_id: Option<RunId>,
            #[serde(default, deserialize_with = "when_it_reads")]
            label: Option<String>,
        }
        fn when_it_reads<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
        where
            D: Deserializer<'de>,
            T: serde::de::DeserializeOwned,
        {
            let value = Box::<RawValue>::deserialize(deserializer)?;
            Ok(serde_json::from_str(value.get()).ok())
        }
        let name = serde_json::from_str::<Name>(record.get()).ok();
        let (id, run_id, label) = name.map_or((None, None, None), |name| {
            (name.id, name.run_id, name.label)
        });
        Self {
            id,
            run_id,
            label: label
                .unwrap_or_else(|| id.map_or_else(|| "A run".to_owned(), |id| format!("Run {id}"))),
            reason: format!("its record is damaged ({error})"),
            record: record.into(),
        }
    }

    /// Whether this and `other` are records of one run.
    #[must_use]
    pub fn is_of_the_same_run_as(&self, other: &Self) -> bool {
        self == other || (self.run_id.is_some() && self.run_id == other.run_id)
    }

    /// `run`, left out for `reason`. `None` for a run that still holds samples in memory, which
    /// no file can take.
    #[must_use]
    pub fn refused(run: &ProjectSimulationRun, reason: String) -> Option<Self> {
        let record = saving_file(|| serde_json::value::to_raw_value(run)).ok()?;
        Some(Self {
            id: Some(run.id),
            run_id: run.run_id,
            label: run.label.clone(),
            reason,
            record: record.into(),
        })
    }

    /// The results store segments the record may read: every digest it names.
    pub fn segments(&self) -> impl Iterator<Item = StoredSegment> + '_ {
        use rspice_results::store_reader::{kept_segment_name, parse_digest};
        self.record
            .get()
            .split(|letter: char| !letter.is_ascii_hexdigit())
            .filter_map(|text| parse_digest(text).ok())
            .filter_map(|digest| {
                let source = super::unread_segments::kept_file(&kept_segment_name(&digest))?;
                Some(StoredSegment {
                    digest,
                    source: Some(source),
                })
            })
    }
}

/// A run a file cannot hold as one that opens again, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedRun {
    pub run_id: Option<RunId>,
    pub label: String,
    pub reason: String,
    /// Whether the file holds its record all the same.
    pub kept: bool,
}

/// The identities the runs of one history must not share.
#[derive(Debug, Default)]
pub(super) struct RunIdentities {
    pub(super) sequences: HashSet<u64>,
    jobs: HashSet<JobId>,
    pub(super) runs: HashSet<RunId>,
    pub(super) datasets: HashSet<DatasetId>,
}

impl RunIdentities {
    /// Take in the identities of `run`, unless one is missing or another run has it.
    pub(super) fn admit(
        &mut self,
        run_idx: usize,
        run: &ProjectSimulationRun,
    ) -> Result<(), String> {
        if run.id == 0 {
            return Err(format!("runs[{run_idx}].id must be greater than zero"));
        }
        if self.sequences.contains(&run.id) {
            return Err(format!("duplicate simulation run id {}", run.id));
        }
        if let Some(job_id) = run.job_id
            && self.jobs.contains(&job_id)
        {
            return Err(format!("duplicate stable simulation job id {job_id}"));
        }
        let run_id = run.run_id.ok_or_else(|| {
            format!("runs[{run_idx}].run_id is required by simulation results schema v2")
        })?;
        if self.runs.contains(&run_id) {
            return Err(format!("duplicate stable simulation run id {run_id}"));
        }
        let dataset_id = run.dataset_id.ok_or_else(|| {
            format!("runs[{run_idx}].dataset_id is required by simulation results schema v2")
        })?;
        if !self.datasets.insert(dataset_id) {
            return Err(format!("duplicate immutable dataset id {dataset_id}"));
        }
        self.sequences.insert(run.id);
        self.jobs.extend(run.job_id);
        self.runs.insert(run_id);
        Ok(())
    }
}

impl ProjectRuns {
    pub fn new(runs: Vec<ProjectSimulationRun>, left_out: Vec<LeftOutRun>) -> Self {
        Self { runs, left_out }
    }

    /// Leave out each run that `check` refuses, or that shares an identity with one before it:
    /// its record goes to [`Self::left_out`]. What was refused, in order.
    pub(super) fn leave_out(
        &mut self,
        mut check: impl FnMut(usize, &ProjectSimulationRun) -> Result<(), String>,
    ) -> Vec<RefusedRun> {
        let mut identities = RunIdentities::default();
        let mut refused = Vec::new();
        for (run_idx, run) in std::mem::take(&mut self.runs).into_iter().enumerate() {
            let Err(reason) = check(run_idx, &run).and_then(|()| identities.admit(run_idx, &run))
            else {
                self.runs.push(run);
                continue;
            };
            // The run is named beside the reason, so its place in the list is left unsaid.
            let reason = reason
                .strip_prefix(&format!("runs[{run_idx}]"))
                .map_or(reason.as_str(), |rest| rest.trim_start_matches(['.', ' ']))
                .to_owned();
            let left_out = LeftOutRun::refused(&run, reason.clone());
            refused.push(RefusedRun {
                run_id: run.run_id,
                label: run.label,
                reason,
                kept: left_out.is_some(),
            });
            self.left_out.extend(left_out);
        }
        refused
    }

    /// The segments the records left out may read.
    pub(super) fn left_out_segments(&self) -> impl Iterator<Item = StoredSegment> + '_ {
        self.left_out.iter().flat_map(LeftOutRun::segments)
    }
}

impl From<Vec<ProjectSimulationRun>> for ProjectRuns {
    fn from(runs: Vec<ProjectSimulationRun>) -> Self {
        Self::new(runs, Vec::new())
    }
}

impl FromIterator<ProjectSimulationRun> for ProjectRuns {
    fn from_iter<I: IntoIterator<Item = ProjectSimulationRun>>(runs: I) -> Self {
        Self::new(runs.into_iter().collect(), Vec::new())
    }
}

impl Deref for ProjectRuns {
    type Target = Vec<ProjectSimulationRun>;

    fn deref(&self) -> &Self::Target {
        &self.runs
    }
}

impl DerefMut for ProjectRuns {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.runs
    }
}

impl IntoIterator for ProjectRuns {
    type Item = ProjectSimulationRun;
    type IntoIter = std::vec::IntoIter<ProjectSimulationRun>;

    fn into_iter(self) -> Self::IntoIter {
        self.runs.into_iter()
    }
}

impl<'a> IntoIterator for &'a ProjectRuns {
    type Item = &'a ProjectSimulationRun;
    type IntoIter = std::slice::Iter<'a, ProjectSimulationRun>;

    fn into_iter(self) -> Self::IntoIter {
        self.runs.iter()
    }
}

impl<'a> IntoIterator for &'a mut ProjectRuns {
    type Item = &'a mut ProjectSimulationRun;
    type IntoIter = std::slice::IterMut<'a, ProjectSimulationRun>;

    fn into_iter(self) -> Self::IntoIter {
        self.runs.iter_mut()
    }
}

impl Serialize for ProjectRuns {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Record<'a> {
            Run(&'a ProjectSimulationRun),
            LeftOut(&'a RawValue),
        }
        // Each record left out goes before the first run made before it.
        let mut left_out = self.left_out.iter().collect::<Vec<_>>();
        left_out.sort_by_key(|record| std::cmp::Reverse(record.id));
        let mut left_out = left_out.into_iter().peekable();
        let mut records = Vec::with_capacity(self.runs.len() + self.left_out.len());
        for run in &self.runs {
            while let Some(record) = left_out.next_if(|record| record.id > Some(run.id)) {
                records.push(Record::LeftOut(&record.record));
            }
            records.push(Record::Run(run));
        }
        records.extend(left_out.map(|record| Record::LeftOut(&record.record)));
        serializer.collect_seq(records)
    }
}

impl<'de> Deserialize<'de> for ProjectRuns {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut read = Self::default();
        for record in Vec::<Box<RawValue>>::deserialize(deserializer)? {
            match serde_json::from_str(record.get()) {
                Ok(run) => read.runs.push(run),
                Err(error) => read.left_out.push(LeftOutRun::unread(record, &error)),
            }
        }
        Ok(read)
    }
}
