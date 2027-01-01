//! Projects in the cloud, apart from the windows about them: what this
//! computer knows of its own, and the way of their files there and back.

pub(crate) mod fetching;
mod projects;
pub(crate) mod record;
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
pub mod test_cloud;

pub use record::EachSave;
