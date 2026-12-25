//! Complete DC sweep coordinates shared by direct and control execution.

use super::{
    DcRetention, DcSweepLinearization, DcSweepPointResult, Engine, SimulationError,
    bounded_dc_sweep_points,
};
use crate::netlist::{DcSecondSweep, DcSweepSpec};
use crate::{AbortSignal, Netlist, Value};

/// Compact authored coordinates, ordered outermost to innermost.
#[derive(Debug, Clone, PartialEq)]
pub struct DcSweepAxis {
    pub name: String,
    pub unit: crate::signal_unit::SignalUnit,
    pub values: Vec<Value>,
}

/// A DC sweep with its physical coordinates and per-point operating reports.
#[derive(Debug, Clone)]
pub struct DcSweepResult {
    pub axes: Vec<DcSweepAxis>,
    pub points: Vec<DcSweepPointResult>,
    /// Numeric parameters read by DC verification, in accepted row order.
    /// Each row comes from the solved deck, including all nested overrides.
    pub(crate) bindings: Vec<(String, Vec<Value>)>,
}

impl DcSweepResult {
    /// Coordinate for a flattened point; the innermost axis varies fastest.
    pub fn axis_value(&self, axis: usize, row: usize) -> Option<Value> {
        if row >= self.points.len() {
            return None;
        }
        let selected = self.axes.get(axis)?;
        let stride = self
            .axes
            .get(axis + 1..)?
            .iter()
            .try_fold(1usize, |n, a| n.checked_mul(a.values.len()))?;
        let coordinate = row
            .checked_div(stride)?
            .checked_rem(selected.values.len())?;
        selected.values.get(coordinate).copied()
    }

    pub(in crate::engine) fn value_count(&self) -> usize {
        let points = self.points.iter().fold(
            self.axes
                .iter()
                .fold(0usize, |n, a| n.saturating_add(a.values.len())),
            |n, p| n.saturating_add(super::dc_sweep_point_value_count(p)),
        );
        points.saturating_add(self.bindings.len().saturating_mul(self.points.len()))
    }
}

impl Engine {
    /// Execute the full DC specification and retain both nested coordinates.
    /// Uses the ordinary DC solver, lifecycle, options and cancellation policy.
    pub fn run_dc_analysis_with_abort(
        &self,
        netlist: &Netlist,
        source: &str,
        primary: &DcSweepSpec,
        outer: Option<&DcSecondSweep>,
        abort: &dyn AbortSignal,
    ) -> Result<DcSweepResult, SimulationError> {
        self.run_dc_analysis_with_linearization_and_abort(
            netlist,
            source,
            primary,
            outer.map_or(&[][..], std::slice::from_ref),
            None,
            DcRetention::Full,
            abort,
        )
    }

    /// Execute a DC specification over any number of sources and retain
    /// every coordinate. `outer` lists the sources after the first, nearest
    /// it first; the result's axes run outermost to innermost.
    pub fn run_nested_dc_analysis_with_abort(
        &self,
        netlist: &Netlist,
        source: &str,
        primary: &DcSweepSpec,
        outer: &[DcSecondSweep],
        abort: &dyn AbortSignal,
    ) -> Result<DcSweepResult, SimulationError> {
        self.run_dc_analysis_with_linearization_and_abort(
            netlist,
            source,
            primary,
            outer,
            None,
            DcRetention::Full,
            abort,
        )
    }

    /// A nested sweep for flat exports. Retain only the requested operating
    /// quantities for direct voltage and current saves. An accessor such as
    /// `@D1[id]` or a raw expression can depend on a different internal name,
    /// so those require the complete report. Measurements, assertions, print
    /// operands and control scripts are checked by `DcSweepKept` as usual.
    pub fn run_nested_dc_analysis_keeping_saves_with_abort(
        &self,
        netlist: &Netlist,
        source: &str,
        primary: &DcSweepSpec,
        outer: &[DcSecondSweep],
        abort: &dyn AbortSignal,
    ) -> Result<DcSweepResult, SimulationError> {
        use crate::netlist::SaveSignal;
        let direct = netlist.saves.signals.iter().all(|signal| {
            matches!(
                signal,
                SaveSignal::Voltage(_) | SaveSignal::VoltageDiff(..) | SaveSignal::Current(_)
            )
        });
        self.run_dc_analysis_with_linearization_and_abort(
            netlist,
            source,
            primary,
            outer,
            None,
            if direct {
                DcRetention::IndexedSaves
            } else {
                DcRetention::Full
            },
            abort,
        )
    }

    /// Flat export only. Point indices are local to their result, so exporters
    /// must use the returned names. The indexed analysis methods above retain
    /// their original layout. Complex saves and whole-deck readers fall back
    /// to that layout automatically.
    pub fn run_nested_dc_export_with_abort(
        &self,
        netlist: &Netlist,
        source: &str,
        primary: &DcSweepSpec,
        outer: &[DcSecondSweep],
        abort: &dyn AbortSignal,
    ) -> Result<DcSweepResult, SimulationError> {
        use crate::netlist::SaveSignal;
        if !netlist
            .saves
            .signals
            .iter()
            .all(|signal| matches!(signal, SaveSignal::Voltage(_) | SaveSignal::VoltageDiff(..)))
        {
            return self.run_nested_dc_analysis_keeping_saves_with_abort(
                netlist, source, primary, outer, abort,
            );
        }
        self.run_dc_analysis_with_linearization_and_abort(
            netlist,
            source,
            primary,
            outer,
            None,
            DcRetention::Export,
            abort,
        )
    }

    /// [`Self::run_nested_dc_analysis_with_abort`], with `linearize` run
    /// against every converged point before it is accepted.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::engine) fn run_dc_analysis_with_linearization_and_abort(
        &self,
        netlist: &Netlist,
        source: &str,
        primary: &DcSweepSpec,
        outer: &[DcSecondSweep],
        linearize: Option<DcSweepLinearization<'_, '_>>,
        retention: DcRetention,
        abort: &dyn AbortSignal,
    ) -> Result<DcSweepResult, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        let mut axes = Vec::with_capacity(outer.len() + 1);
        for outer in outer.iter().rev() {
            axes.push(DcSweepAxis {
                name: outer.source.trim().to_ascii_lowercase(),
                unit: crate::signal_unit::sweep_axis_unit(&outer.source),
                values: bounded_dc_sweep_points(&engine, &outer.spec(), abort)?,
            });
        }
        axes.push(DcSweepAxis {
            name: source.trim().to_ascii_lowercase(),
            unit: crate::signal_unit::sweep_axis_unit(source),
            values: bounded_dc_sweep_points(&engine, primary, abort)?,
        });
        let axis_values = axes
            .iter()
            .fold(0usize, |n, a| n.saturating_add(a.values.len()));
        let mut bindings = crate::analysis::measure_signals::dc_check_bindings(netlist, abort)?;
        // Independent sources on their own never change .PARAM bindings.
        if !bindings.is_empty() {
            let mut changes_parameters = false;
            for axis in &axes {
                if !matches!(
                    self.dc_sweep_variable(netlist, &axis.name)?,
                    super::DcSweepVariable::Source(_)
                ) {
                    changes_parameters = true;
                    break;
                }
            }
            if !changes_parameters {
                bindings.clear();
            }
        }
        let binding_values = axes.iter().fold(bindings.len(), |count, axis| {
            count.saturating_mul(axis.values.len())
        });
        let retained = axis_values.saturating_add(binding_values);
        engine.ensure_result_values(retained)?;
        let mut config = engine.config().clone();
        config.resource_limits.max_result_values -= retained;
        let bounded = engine.try_resolved_with_config(config)?;
        let points = bounded.run_dc_sweep2_spec_with_linearization_and_abort(
            netlist,
            source,
            primary,
            outer,
            linearize,
            retention,
            &mut bindings,
            abort,
        )?;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let result = DcSweepResult {
            axes,
            points,
            bindings,
        };
        engine.ensure_result_values(result.value_count())?;
        Ok(result)
    }
}
