//! Model library search paths: host discovery and persistence.

mod discovery;
mod errors;
mod paths;
mod persistence;

pub use discovery::discover_model_files;
#[cfg(test)]
pub(crate) use discovery::discovered_file;
pub use errors::ConfigError;
pub use paths::expand_path;
#[cfg(target_arch = "wasm32")]
pub use persistence::default_config_path;
#[cfg(all(not(test), not(target_arch = "wasm32")))]
pub use persistence::load;
pub use persistence::save;
#[cfg(target_arch = "wasm32")]
pub use persistence::{
    BrowserPdkConfigReceipt, BrowserPdkConfigRestore, BrowserPdkStorageDurability,
    BrowserPdkStorageStatus, start_browser_pdk_config_load, start_browser_pdk_config_save,
};
pub use rspice_model_library::pdk::{DiscoveredFile, LibraryPathEntry};
pub use rspice_simulation::pdk::PdkConfig;

/// The extensions a model source is written under: the import picker offers
/// these and a library folder scan reads these.
pub const MODEL_FILE_EXTENSIONS: &[&str] = rspice_core::netlist::MODEL_SOURCE_EXTENSIONS;
/// Default configuration file name.
pub const CONFIG_FILE_NAME: &str = "pdk_config.json";
/// Maximum directory recursion depth for scanning.
pub const MAX_SCAN_DEPTH: usize = 10;
