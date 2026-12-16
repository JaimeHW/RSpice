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
/// Every image one task published, in publication order.
pub type CheckpointLog = Arc<Mutex<Vec<Arc<[u8]>>>>;
pub type CheckpointObserver = Arc<dyn Fn(&[u8]) -> Result<(), SimulationError> + Send + Sync>;
pub(crate) type BorrowedObserver<'a> = dyn Fn(&[u8]) -> Result<(), SimulationError> + Sync + 'a;
pub(crate) struct CheckpointExecution<'a> {
    pub spec: &'a rspice_simulation_contract::analysis_spec::AnalysisSpec,
    pub request: &'a TransientCheckpointRequest,
    pub observer: &'a BorrowedObserver<'a>,
}

/// Keep `bytes` as the latest image and append it to the task's log.
pub(crate) fn publish_checkpoint(queue: &CheckpointQueue, log: &CheckpointLog, bytes: Arc<[u8]>) {
    log.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(Arc::clone(&bytes));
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
