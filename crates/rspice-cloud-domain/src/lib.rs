#![forbid(unsafe_code)]

//! Stable domain vocabulary shared by RSpice cloud modules.
//!
//! This crate intentionally has no database, HTTP, or runtime dependencies.

mod policy;

pub use policy::{CloudFeature, PublicationVisibility};
