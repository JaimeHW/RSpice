//! Portable resource failures that retain allocation context.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Resource failures other than the existing context-free policy limit.
/// Neither case is a convergence failure or eligible for automatic retry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceFailure {
    /// Storage the run asked for could not be reserved. `bytes` is the size
    /// of that storage; `detail` is the allocator's own reason.
    Allocation {
        object: String,
        bytes: u64,
        detail: String,
    },
}

impl ResourceFailure {
    /// The stable core error code, retained without parsing display text.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Allocation { .. } => "allocation_failed",
        }
    }
}

impl fmt::Display for ResourceFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allocation {
                object,
                bytes,
                detail,
            } => write!(
                formatter,
                "Unable to allocate {object}: {bytes} bytes were needed: {detail}"
            ),
        }
    }
}

impl std::error::Error for ResourceFailure {}
