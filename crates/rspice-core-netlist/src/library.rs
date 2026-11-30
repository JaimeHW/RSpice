//! Component Library Management
//!
//! Provides embedded SPICE component libraries with model and subcircuit definitions.
//! Libraries are compiled into the executable for seamless distribution.
//!
//! Also supports loading external .lib files from foundry PDKs with corner selection.

mod encrypted;
mod foundation_defaults;
mod importable;
pub mod lib_parser;
mod manager;
mod model_defaults;
mod parser;
mod spice_packs;

pub use encrypted::{EncryptedDefinition, EncryptionScheme};
pub use foundation_defaults::{
    FoundationDeviceFamily, foundation_card_source, foundation_library_source,
};
pub use importable::importable_source_text;
pub use lib_parser::{
    LibParseResult, LibParser, LibSection, LibSectionSummary, ParseError, ParsedModel,
    ParsedSubcircuit, ResolvedLibDependency, ResolvedLibSource, enumerate_lib_sections,
};
pub use manager::ModelType;
pub use model_defaults::{
    DEVICE_MODEL_DEFAULTS, DeviceModelDefaults, ModelParameterDefault, card_defaults,
    device_model_defaults,
};
// The Spectre model-library adapter is source text in, canonical SPICE source
// text out — a dialect front-end, so it lives in the parsing layer beside the
// include expander that also runs it. It keeps its published path here because
// this is where a library consumer looks for it.
pub use crate::netlist::spectre_adapter::{SpectreModelAdapterError, adapt_spectre_model_library};
pub use spice_packs::{CatalogEntry, LicenseTier, MODELS_DIR_ENV, SpiceLibraryIndex, SpicePack};
