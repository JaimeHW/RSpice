//! `HARMSTOL=`: the first tone's harmonic count chosen by convergence.
//!
//! A shooting simulator integrates its large tone in time, which resolves
//! every harmonic of it; QPSS keeps a finite count. With a tolerance, the
//! authored count is a starting point: the solve is repeated with `2H+1`
//! harmonics of the first tone until every coefficient at the sidebands the
//! starting count keeps moves by no more than the tolerance relative to
//! itself, plus the solve's absolute tolerance, and the finer solve is kept.
//! The analyses that follow read the sidebands they always read; only the
//! steady state under them is less truncated.

use super::*;

impl Engine {
    pub(super) fn run_qpss_refining_first_tone(
        &self,
        netlist: &Netlist,
        config: QpssConfig,
        tolerance: Value,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<QpssOperatingPoint, SimulationError> {
        let kept = config.grid.harmonics.first().copied().unwrap_or_default();
        let mut coarse = self.run_qpss_once(netlist, config, dc_seed, abort)?;
        loop {
            check_abort(abort)?;
            let mut finer = coarse.config().clone();
            let count = finer.grid.harmonics[0];
            finer.grid.harmonics[0] = count
                .checked_mul(2)
                .and_then(|count| count.checked_add(1))
                .ok_or_else(|| invalid("the first tone's harmonic count overflows"))?;
            let finer = self
                .run_qpss_once(netlist, finer, dc_seed, abort)
                .map_err(|error| match error {
                    SimulationError::Aborted => SimulationError::Aborted,
                    error => invalid(format!(
                        "the first tone's {count} harmonics did not resolve its sidebands to \
                         HARMSTOL={tolerance:e}, and the solve with {} failed: {error}",
                        2 * count + 1
                    )),
                })?;
            if agrees(
                &coarse,
                &finer,
                kept,
                tolerance,
                &self.config.resource_limits,
                abort,
            )? {
                return Ok(finer);
            }
            coarse = finer;
        }
    }
}

/// Whether every coefficient the starting count keeps agrees between the two
/// solves: within `tolerance` of itself, plus the solve's absolute
/// tolerance for a node voltage or a branch current.
fn agrees(
    coarse: &QpssOperatingPoint,
    finer: &QpssOperatingPoint,
    kept: usize,
    tolerance: Value,
    limits: &crate::ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<bool, SimulationError> {
    let grid = |point: &QpssOperatingPoint| {
        QuasiPeriodicGrid::new_with_abort(point.resolved_grid_config()?, limits, abort)
            .map_err(numerical_error)
    };
    let (coarse_grid, finer_grid) = (grid(coarse)?, grid(finer)?);
    let solver = &finer.config().solver;
    let nodes = finer.node_names().len();
    let kept = i64::try_from(kept).unwrap_or(i64::MAX);
    for (bin, tuple) in coarse_grid.indices().iter().enumerate() {
        if bin % 256 == 0 {
            check_abort(abort)?;
        }
        if tuple
            .first()
            .is_some_and(|harmonic| i64::from(*harmonic).abs() > kept)
        {
            continue;
        }
        let finer_bin = finer_grid
            .index_of(tuple)
            .ok_or_else(|| invalid("the finer solve dropped a sideband the coarser keeps"))?;
        for (row, (coarse_row, finer_row)) in
            coarse.spectra().iter().zip(finer.spectra()).enumerate()
        {
            let absolute = if row < nodes {
                solver.voltage_absolute_tolerance
            } else {
                solver.current_absolute_tolerance
            };
            let value = finer_row[finer_bin];
            if (coarse_row[bin] - value).norm() > tolerance * value.norm() + absolute {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
