//! Portable identities and shared value contracts for the RSpice application.
//!
//! This crate contains no GUI or simulation runtime. Domain-specific models
//! remain with their owners; only values crossing those boundaries live here.

pub mod canonical;
pub mod diagnostics;
pub mod hierarchy_path;
pub mod natural_order;
pub mod product;
pub mod property;
pub mod quantity;
pub mod raw_probe;
pub mod run_log;
pub mod signal_name;
pub mod source_revision;
pub mod stamped;
pub mod text_validation;
