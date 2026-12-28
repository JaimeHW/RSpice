//! Model files: the models and subcircuits a `.lib` or Spectre file holds,
//! read section by section, and the defaults each device family's models
//! start from.

mod card_text;
mod encrypted;
mod extent;
mod importable;
pub mod lib_parser;
mod manager;
mod model_defaults;
mod parser;

pub use crate::builtin_lib::{GenericDeviceFamily, LIBRARY_VERSION};
pub use card_text::{
    DefinitionProblem, WrittenDefinition, WrittenParameter, card_value, written_definition,
};
pub use encrypted::{EncryptedDefinition, EncryptionScheme, encrypted_definitions};
pub use extent::{DefinitionLines, card_lines, definition_lines};
pub use importable::importable_source_text;
pub use lib_parser::{
    LibParseResult, LibParser, LibSection, LibSectionSummary, ParseError, ParsedModel,
    ParsedSubcircuit, ResolvedLibDependency, ResolvedLibSource, enumerate_lib_sections,
    parameter_names,
};
pub use manager::ModelType;
pub use model_defaults::{
    DEVICE_MODEL_DEFAULTS, DeviceModelDefaults, ModelParameterDefault, card_defaults,
    card_defaults_in, device_model_defaults, new_model_types,
};
// The Spectre model-library adapter is source text in, canonical SPICE source
// text out — a dialect front-end, so it lives in the parsing layer beside the
// include expander that also runs it. It keeps its published path here because
// this is where a library consumer looks for it.
pub use crate::netlist::spectre_adapter::{SpectreModelAdapterError, adapt_spectre_model_library};
