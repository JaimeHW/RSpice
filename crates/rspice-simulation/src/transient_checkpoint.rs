//! Authenticated transient continuation and bounded snapshot publication.
use crate::error::SimulationError;
use rspice_core::engine::TransientCheckpoint;
use rspice_core::{AbortSignal, NoAbort, ResourceLimits};
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

pub use rspice_results::transient_checkpoint::checkpoint_digest;
pub(crate) mod preparation;
pub use preparation::selected_images;

fn translate_checkpoint_error(
    error: rspice_results::transient_checkpoint::TransientCheckpointError,
) -> SimulationError {
    match error {
        rspice_results::transient_checkpoint::TransientCheckpointError::Invalid(message) => {
            SimulationError::InvalidConfig(message)
        }
        rspice_results::transient_checkpoint::TransientCheckpointError::Engine(error) => {
            SimulationError::from(error)
        }
    }
}

pub fn validate_bytes_size(length: usize, limits: ResourceLimits) -> Result<(), SimulationError> {
    rspice_results::transient_checkpoint::validate_bytes_size(length, limits)
        .map_err(translate_checkpoint_error)
}

pub fn decode_bytes(
    bytes: &[u8],
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<TransientCheckpoint, SimulationError> {
    rspice_results::transient_checkpoint::decode_bytes(bytes, limits, abort)
        .map_err(translate_checkpoint_error)
}

/// Bytes are detached from worker JSON and authenticated again after transfer.
/// Deserializing the metadata alone does not create a usable resume input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientCheckpointInput {
    digest: ContentDigest,
    #[serde(skip)]
    bytes: Vec<u8>,
}

impl TransientCheckpointInput {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, SimulationError> {
        Self::from_bytes_with_limits(bytes, ResourceLimits::default(), &NoAbort)
    }
    pub fn from_bytes_with_limits(
        bytes: Vec<u8>,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        Self::from_bytes_with_time(bytes, limits, abort).map(|(input, _)| input)
    }
    /// [`Self::from_bytes_with_limits`], with the time of the state the
    /// checkpoint holds, from the one decode that validates it.
    pub(crate) fn from_bytes_with_time(
        bytes: Vec<u8>,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Self, f64), SimulationError> {
        let time = decode_bytes(&bytes, limits, abort)?.time;
        Ok((
            Self {
                digest: checkpoint_digest(&bytes),
                bytes,
            },
            time,
        ))
    }
    pub fn digest(&self) -> ContentDigest {
        self.digest
    }
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }
    pub fn decode(
        &self,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<TransientCheckpoint, SimulationError> {
        crate::error::ensure_not_aborted(abort)?;
        validate_bytes_size(self.bytes.len(), limits)?;
        if checkpoint_digest(&self.bytes) != self.digest {
            return Err(SimulationError::InvalidConfig(
                "Transient checkpoint content identity differs".into(),
            ));
        }
        decode_bytes(&self.bytes, limits, abort)
    }
    #[cfg(any(target_arch = "wasm32", feature = "test-support", test))]
    pub(crate) fn take_bytes(
        &mut self,
        limits: ResourceLimits,
    ) -> Result<Vec<u8>, SimulationError> {
        self.decode(limits, &NoAbort)?;
        Ok(std::mem::take(&mut self.bytes))
    }
    #[cfg(any(test, all(target_arch = "wasm32", feature = "browser-worker")))]
    pub(crate) fn restore_bytes(
        &mut self,
        bytes: Vec<u8>,
        limits: ResourceLimits,
    ) -> Result<(), SimulationError> {
        if !self.bytes.is_empty() {
            return Err(SimulationError::InvalidConfig(
                "Duplicate inline transient checkpoint".into(),
            ));
        }
        let candidate = Self {
            digest: self.digest,
            bytes,
        };
        candidate.decode(limits, &NoAbort)?;
        *self = candidate;
        Ok(())
    }
}

/// Nominal absolute times, with the engine's accepted-point coalescing rules.
/// Resume uses the authored-restart identity contract: the stop horizon and
/// restart/output controls may change; circuit and source timing stay bound.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientCheckpointRequest {
    pub times: Vec<f64>,
    pub resume: Option<TransientCheckpointInput>,
}
impl TransientCheckpointRequest {
    pub fn validate_schedule(&self, stop: f64) -> Result<(), SimulationError> {
        self.validate_times(stop)?;
        if self.times.is_empty() && self.resume.is_none() {
            return Err(SimulationError::InvalidConfig(
                "Transient checkpoint request has no schedule or resume input".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_times(&self, stop: f64) -> Result<(), SimulationError> {
        let mut previous = None;
        for &time in &self.times {
            if !time.is_finite() || time < 0.0 || time > stop || previous.is_some_and(|p| time <= p)
            {
                return Err(SimulationError::InvalidConfig(
                    "Transient checkpoint times must increase strictly within the run interval"
                        .into(),
                ));
            }
            previous = Some(time);
        }
        Ok(())
    }
}

pub type CheckpointQueue = Arc<Mutex<Option<Arc<[u8]>>>>;
/// The images one task published that its run asked to keep.
pub type CheckpointLog = Arc<Mutex<PublishedCheckpoints>>;

/// Which of the states a transient saves another analysis of its run resumes
/// from, and those states once it has published them.
///
/// A transient may save its state thousands of times, and a state is the
/// whole circuit's. The latest one is kept for a run that is stopped; past
/// that, only what a later analysis reads is worth its memory.
#[derive(Debug, Default)]
pub struct PublishedCheckpoints {
    /// Places in the task's schedule, as the images are published in it.
    wanted: std::collections::BTreeSet<usize>,
    published: usize,
    kept: std::collections::BTreeMap<usize, Arc<[u8]>>,
}

impl PublishedCheckpoints {
    /// Keep the images at the places `wanted` of the task's schedule.
    #[must_use]
    pub fn keeping(wanted: impl IntoIterator<Item = usize>) -> Self {
        Self {
            wanted: wanted.into_iter().collect(),
            ..Self::default()
        }
    }

    /// The task published its next image.
    pub fn publish(&mut self, bytes: Arc<[u8]>) {
        if self.wanted.contains(&self.published) {
            self.kept.insert(self.published, bytes);
        }
        self.published += 1;
    }

    /// The image at `place` of the schedule: `None` where the task ended
    /// before it, or was not asked to keep it.
    #[must_use]
    pub fn at(&self, place: usize) -> Option<&Arc<[u8]>> {
        self.kept.get(&place)
    }
}
pub type CheckpointObserver = Arc<dyn Fn(&[u8]) -> Result<(), SimulationError> + Send + Sync>;
pub(crate) type BorrowedObserver<'a> = dyn Fn(&[u8]) -> Result<(), SimulationError> + Sync + 'a;
pub(crate) struct CheckpointExecution<'a> {
    pub spec: &'a rspice_simulation_contract::analysis_spec::AnalysisSpec,
    pub request: &'a TransientCheckpointRequest,
    pub observer: &'a BorrowedObserver<'a>,
}

/// Keep `bytes` as the latest image, and in the task's log where that wants it.
pub(crate) fn publish_checkpoint(queue: &CheckpointQueue, log: &CheckpointLog, bytes: Arc<[u8]>) {
    log.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .publish(Arc::clone(&bytes));
    replace_checkpoint(queue, bytes);
}

pub fn replace_checkpoint(queue: &CheckpointQueue, bytes: Arc<[u8]>) {
    *queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(bytes);
}

/// A checkpoint image a worker hands across is never empty and never larger
/// than the external data a request may carry.
pub fn validate_checkpoint_bytes_size(length: usize) -> Result<(), String> {
    let limit = ResourceLimits::default().max_external_data_bytes;
    if length == 0 || length > limit {
        Err(format!(
            "Checkpoint has {length} bytes; expected 1..={limit}"
        ))
    } else {
        Ok(())
    }
}

/// Bound the combined numerical and checkpoint payload before copying from JS.
pub fn validate_worker_request_checkpoint_lengths(
    numeric_values: usize,
    lengths: &[usize],
) -> Result<(), String> {
    if lengths.len() > 1 {
        return Err("Worker request carries more than one checkpoint".into());
    }
    let mut bytes = numeric_values.saturating_mul(8);
    for length in lengths {
        validate_checkpoint_bytes_size(*length)?;
        bytes = bytes.saturating_add(*length);
    }
    let limit = ResourceLimits::default().max_external_data_bytes;
    if bytes > limit {
        return Err(format!(
            "Worker request numerical/checkpoint payload has {bytes} bytes, exceeding {limit}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten thousand saved states leave the latest and the two that later
    /// analyses resume from; a task asked for none keeps none.
    #[test]
    fn a_task_keeps_the_states_something_resumes_from_and_the_latest() {
        let queue = CheckpointQueue::default();
        let log: CheckpointLog = Arc::new(Mutex::new(PublishedCheckpoints::keeping([2, 9_000])));
        let image = |place: u32| -> Arc<[u8]> { Arc::from(place.to_le_bytes().as_slice()) };
        let held = (0..10_000).map(image).collect::<Vec<_>>();
        for bytes in &held {
            publish_checkpoint(&queue, &log, Arc::clone(bytes));
        }
        let kept = held
            .iter()
            .filter(|bytes| Arc::strong_count(bytes) > 1)
            .count();
        assert_eq!(kept, 3);
        let log = std::mem::take(&mut *log.lock().unwrap());
        assert_eq!(log.at(2), Some(&held[2]));
        assert_eq!(log.at(9_000), Some(&held[9_000]));
        assert_eq!(log.at(3), None);
        assert_eq!(queue.lock().unwrap().as_ref(), held.last());
    }
}
