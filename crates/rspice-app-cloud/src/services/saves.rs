//! Projects in the cloud, apart from the windows about them: what this
//! computer knows of its own, and the way of their files there and back.

pub(crate) mod checking;
pub(crate) mod computer;
pub(crate) mod fetching;
pub(crate) mod files;
pub(crate) mod preview;
mod projects;
pub(crate) mod record;
pub(crate) mod sending;
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
pub mod test_cloud;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

pub use record::{EachSave, OtherFiles};
