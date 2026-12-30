//! Resolve live application documents for hardcopy output and coordinate host printing.
//!
//! Frozen-source rendering belongs to `rspice-hardcopy`; persisted settings and
//! authenticated source contracts belong to `rspice-hardcopy-contract`.

pub mod print;
pub mod sources;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
