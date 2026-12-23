//! The columns of a transient's output cards that read digital nodes, `D(node)`.

use std::borrow::Cow;
use std::collections::HashSet;

use super::{OutputProjectionError, matching_print_requests, output_request_error};
use crate::ResourceLimits;
use crate::Value;
use crate::abort_signal::AbortSignal;
use crate::analysis::measure::events::digital_output_trace;
use crate::analysis::transient::TransientResult;
use crate::engine::SimulationError;
use crate::execution::sampled_digital_trace;
use crate::netlist::expr::ParamContext;
use crate::netlist::{
    DigitalOutput, Netlist, OutputAnalysisKind, OutputOperandKind, OutputRequest, canonical_symbol,
    collect_output_node_namespace_with_limits_and_abort, digital_output, digital_output_name,
};

/// Read `body`, a whole operand, as a digital output variable; `None` for any
/// other, and for a call of the deck's own function `D`.
pub(super) fn operand<'b>(body: &'b str, params: &ParamContext) -> Option<DigitalOutput<'b>> {
    digital_output(body).filter(|_| !params.has_function("D"))
}

/// `requests`, each `D(*)` and `D(alias(*))` replaced by one `D(name)` for
/// each digital node of `result` it selects, in the order of its traces.
pub(super) fn name_wildcards<'n>(
    requests: &[&'n OutputRequest],
    netlist: &Netlist,
    result: &TransientResult,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<Cow<'n, OutputRequest>>, OutputProjectionError> {
    let mut outside = None;
    let mut named = Vec::with_capacity(requests.len());
    for &request in requests {
        let aliased = request.operand_kinds().iter().position(|kind| {
            matches!(kind, OutputOperandKind::Expression { body }
                if operand(body, &netlist.params) == Some(DigitalOutput::OutsideSubcircuits))
        });
        if let Some(index) = aliased
            && outside.is_none()
        {
            let namespace =
                collect_output_node_namespace_with_limits_and_abort(netlist, limits, abort)
                    .map_err(|error| match error {
                        crate::netlist::ParseWithAbortError::Aborted => {
                            OutputProjectionError::Aborted
                        }
                        crate::netlist::ParseWithAbortError::Parse(error) => output_request_error(
                            request,
                            OutputAnalysisKind::Tran,
                            index,
                            None,
                            error.to_string(),
                        ),
                    })?;
            outside = Some(namespace);
        }
        let selected = |wildcard: DigitalOutput<'_>| {
            result
                .digital_traces
                .iter()
                .map(|trace| &trace.node_name)
                .filter(|name| match (wildcard, &outside) {
                    (DigitalOutput::OutsideSubcircuits, Some(namespace)) => namespace
                        .authored_top_level()
                        .contains(&canonical_symbol(name)),
                    _ => true,
                })
                .cloned()
                .collect()
        };
        named.push(
            request
                .with_digital_wildcards_named(&netlist.params, selected)
                .map_or(Cow::Borrowed(request), Cow::Owned),
        );
    }
    Ok(named)
}

/// The levels of each digital node `requests` read, sampled onto the rows of
/// `result` and named `D(node)` as the operand spells the node.
pub(super) fn columns(
    requests: &[&OutputRequest],
    netlist: &Netlist,
    result: &TransientResult,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, Vec<Value>)>, OutputProjectionError> {
    let mut seen = HashSet::new();
    let mut columns = Vec::new();
    for request in requests {
        for (operand, node) in request.digital_nodes(&netlist.params, abort) {
            let name = digital_output_name(&node);
            if !seen.insert(name.clone()) {
                continue;
            }
            if abort.is_aborted() {
                return Err(OutputProjectionError::Aborted);
            }
            let trace = digital_output_trace(&node, netlist, result).map_err(|detail| {
                output_request_error(request, OutputAnalysisKind::Tran, operand, None, detail)
            })?;
            columns.push((name, sampled_digital_trace(&result.time, &trace.points)));
        }
    }
    Ok(columns)
}

/// Whether a transient's `.PRINT` and `.PLOT` cards read a digital node by
/// name, so that evaluating their columns needs the run's digital traces.
pub fn tran_print_operands_read_digital_nodes(netlist: &Netlist) -> bool {
    matching_print_requests(netlist, OutputAnalysisKind::Tran)
        .iter()
        .any(|request| {
            !request
                .digital_nodes(&netlist.params, &crate::NoAbort)
                .is_empty()
        })
}

/// Refuse an output card that reads a digital node `result`, a run about to
/// take its first step, records no values of.
pub(crate) fn refuse_unrecorded(
    netlist: &Netlist,
    result: &TransientResult,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    for request in matching_print_requests(netlist, OutputAnalysisKind::Tran) {
        for (operand, node) in request.digital_nodes(&netlist.params, abort) {
            let Err(mut detail) = digital_output_trace(&node, netlist, result) else {
                continue;
            };
            if netlist.options.xspice_event_trace_save.is_some() {
                detail.push_str("; the deck's .ESAVE card chooses the digital nodes a run records");
            }
            return Err(super::frontend_output_error(output_request_error(
                request,
                OutputAnalysisKind::Tran,
                operand,
                None,
                detail,
            )));
        }
    }
    Ok(())
}
