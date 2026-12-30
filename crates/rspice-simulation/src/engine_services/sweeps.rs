//! Parametric sweep runner.

#![allow(clippy::needless_range_loop, clippy::type_complexity)]

mod parametric;
mod types;

pub(crate) use parametric::run_parametric_analysis;
