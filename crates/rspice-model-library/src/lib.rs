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
mod definition_metadata;
pub mod device_class;
mod execution;
mod facts;
mod library;
pub mod lookup;
mod model;
mod model_files;
pub mod pdk;
mod project_revision;
mod projection;
mod resolution;
pub mod source_bundle;
pub mod source_paths;
pub mod symbol;
mod technology_binding;
mod types;
mod validation;

pub use authoring::*;
pub use bin_family::{BinFamily, BindableModel, model_bin_family};
pub use binding::CornerModelBinding;
#[cfg(any(test, feature = "catalog-test-observation"))]
pub use catalog::{CATALOG_LIBRARY_SERIALIZATIONS, CATALOG_SORTS};
pub use catalog::{
    CapturedHdlSources, ModelCatalog, ModelDefinitionProvider, ProjectModelCommit,
    ProjectModelTarget, model_library_source_digest,
};
pub use corner::*;
pub use definition_metadata::*;
pub use model::*;
pub use model_files::*;
pub use technology_binding::*;
pub use types::*;

pub use corner_expansion::RetainedClosure;
pub use facts::{ClosureFacts, closure_facts, envelope_is_invalid};
pub use library::*;
pub use project_revision::*;

pub use resolution::*;
pub use validation::*;

pub use execution::{
    MaterializedPlanBinding, ModelExecutionPlan, resolve_materialized_definition_namespace,
};
