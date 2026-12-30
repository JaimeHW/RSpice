//! Portable model definitions, metadata, process corners, and model evidence.
//!
//! Retained source authority, corner resolution, and project-model revision validation
//! share the same definitions and evidence contracts.

mod authoring;
mod bin_family;
mod binding;
mod catalog;
mod corner;
mod corner_expansion;
mod datasheet;
mod definition_metadata;
pub mod device_class;
mod execution;
mod facts;
pub mod file_contents;
mod library;
pub mod lookup;
mod model;
mod model_files;
mod part_text_edit;
mod project_revision;
mod projection;
mod section_overlap;
pub mod shipped;
pub mod source_bundle;
mod source_bytes;
pub mod source_paths;
mod subcircuit_body;
pub mod symbol;
mod touchstone;
mod types;

pub use authoring::*;
pub use bin_family::{
    BinFamily, BinRow, BindableModel, bin_range_text, bin_size_text, model_bin_family,
};
pub use binding::CornerModelBinding;
pub use catalog::{model_file_name, same_file_name};
#[cfg(any(test, feature = "catalog-test-observation"))]
pub use catalog::{CATALOG_LIBRARY_SERIALIZATIONS, CATALOG_SORTS};
pub use catalog::{
    CapturedHdlSources, ModelCatalog, ProjectModelCommit, ProjectModelTarget, corners_read,
    model_library_source_digest, refuse_unimportable_parse, sections_read,
};
pub use corner::*;
pub use datasheet::{DatasheetAxis, DatasheetCondition, DatasheetCurve};
pub use definition_metadata::*;
pub use model::*;
pub use model_files::*;
pub use part_text_edit::{ModelEditSite, PartTextEdit, splice_part_text, splice_part_text_at};
pub use source_bytes::SourceBytes;
pub use subcircuit_body::SubcircuitMosfet;
pub use touchstone::{TouchstoneFile, read_touchstone};
pub use types::*;

pub use corner_expansion::RetainedClosure;
pub use facts::envelope_is_invalid;
pub use library::*;
pub use project_revision::*;

pub use execution::{
    MaterializedPlanBinding, ModelExecutionPlan, NamedModelSources,
    resolve_materialized_definition_namespace,
};
