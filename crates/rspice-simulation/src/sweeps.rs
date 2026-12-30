//! Sweep configuration, bounded point preparation, and retained family assembly.

use crate::error::ServiceRunError;
use rspice_vocabulary::product::ModelSections;

mod config;
mod corner_points;
mod mapping;
mod point_results;
mod worker;

pub use config::{
    CornerBaseMode, CornerMetricLabel, CornerPoint, CornerRunConfig, TempRunConfig,
    validate_base_mode,
};
pub use mapping::{SweptSeries, series_over_points};
pub use point_results::{
    node_quantities, point_quantities, temperature_family_of_points, waveforms_over,
};

/// Expand the PVT tuples declared by a corner configuration using the default
/// batch limit. Callers validate the configuration before preparing tasks;
/// this bounded transformation neither executes nor authorizes a run.
pub fn expand_corner_pvt_points(
    config: &CornerRunConfig,
) -> Result<Vec<(ModelSections, rspice_core::Value, rspice_core::Value)>, ServiceRunError> {
    corner_points::expand_corner_points(
        config,
        rspice_core::ResourceLimits::default().max_batch_runs,
    )
    .map(|points| {
        points
            .into_iter()
            .map(|point| (point.sections, point.voltage, point.temperature_c))
            .collect()
    })
}
