//! QPSP consumes the exact QPSS producer configuration and retained orbit.
use super::{ServiceRunError, ServiceRunResult};
use crate::error::ensure_not_aborted;
use rspice_core::engine::{QpspAnalysisResult, QpssOperatingPoint};
use rspice_core::netlist::QpspCard;

pub(crate) fn run_qpsp_analysis_from_qpss_on_materialized_with_context(
    netlist: &rspice_core::Netlist,
    card: &QpspCard,
    point: &QpssOperatingPoint,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<QpspAnalysisResult> {
    let abort = context.abort;
    ensure_not_aborted(abort)?;
    // The producer's engine settings authenticate the orbit. QPSP's authored
    // equation tolerances configure its translated solves, not a new producer.
    let engine = context.periodic_engine(
        netlist,
        point.config().solver.relative_tolerance,
        "QPSP resolved engine configuration is invalid",
    )?;
    engine
        .run_qpsp_card_from_qpss_with_abort(netlist, card, point, abort)
        .map_err(|error| ServiceRunError::from_core("QPSP", error))
}

#[cfg(test)]
mod tests;
