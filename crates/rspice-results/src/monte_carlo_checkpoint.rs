//! The engine's Monte Carlo trial journal and its content identity.

mod codec;
mod error;
pub use codec::{
    CheckpointInspection, Observations, StudyMonteCarloCheckpoint, failed_observations,
};
pub use error::CheckpointError;

use rspice_vocabulary::product::ContentDigest;

pub fn checkpoint_digest(bytes: &[u8]) -> ContentDigest {
    rspice_vocabulary::canonical::content_digest("rspice.studio-monte-carlo-checkpoint/v1", bytes)
}
