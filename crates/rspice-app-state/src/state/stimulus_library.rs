//! Application clock and project integration for portable stimulus definitions.

pub use rspice_design::stimulus_library::{definition, follow, ownership};
pub(crate) mod library;

/// The authored library the stimulus surfaces are gated and rendered against.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
