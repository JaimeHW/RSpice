//! Exact saved-output calculation and retention, independent of host presentation.

use super::{PreparedSavedOutput, parse_probe, parse_rf_port, probe_identity};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::calculator;
use rspice_results::calculator::evaluator::{CalcValue, RealValue};
use rspice_results::saved_output::{
    SavedOutputKind, SavedOutputMaterializationStatus, ScalarOutputValue,
};
use rspice_results::waveform::RetainedWaveform;
use std::collections::HashSet;
use std::sync::Arc;

mod bindings;
mod dc_family;
mod events;
mod materialize;
mod probe;
pub use materialize::{
    apply_saved_output_policy, late_scalar_receipt, materialize_deferred_saved_output,
    materialize_live_saved_outputs, materialize_saved_outputs, retain_plan_saved_outputs,
};
pub use probe::resolve_raw_probe;
pub use rspice_results::waveform::OutputWaveform;

/// An output's samples, and the number they hold when its expression
/// evaluates to one number.
type Resolved<W> = (W, Option<ScalarOutputValue>);

fn resolve_contract_waveform<W: OutputWaveform>(
    contract: &PreparedSavedOutput,
    analysis: &AnalysisResult<W>,
    waveforms: &[W],
) -> Result<Resolved<W>, String> {
    let waveform = match contract.kind() {
        SavedOutputKind::DerivedExpression => {
            return resolve_derived_expression(
                contract.source_expression(),
                analysis,
                waveforms,
                contract.name(),
                contract.complex_policy(),
            );
        }
        SavedOutputKind::RawVoltageOrCurrent => resolve_raw_probe(
            contract.source_expression(),
            waveforms,
            contract.name(),
            analysis.analysis_type.uses_complex_bode_projection(),
        ),
        SavedOutputKind::DeviceOperatingPointQuantity => {
            resolve_device_quantity(contract.source_expression(), analysis, contract.name())
        }
        // Written as `noise(<instance>)`, which is the contributor's trace name.
        SavedOutputKind::NoiseContributor => {
            clone_named_waveform(waveforms, contract.source_expression(), contract.name())
        }
        SavedOutputKind::RfPortQuantity => {
            let (output, input) = parse_rf_port(contract.source_expression())?;
            let separated = format!("S{output}_{input}");
            clone_named_waveform(waveforms, &separated, contract.name())
                .or_else(|error| {
                    if output <= 9 && input <= 9 {
                        clone_named_waveform(
                            waveforms,
                            &format!("S{output}{input}"),
                            contract.name(),
                        )
                    } else {
                        Err(error)
                    }
                })
                .or_else(|_| {
                    clone_named_waveform(waveforms, contract.source_expression(), contract.name())
                })
        }
    };
    waveform.map(|waveform| (waveform, None))
}

/// `expression` over `waveforms`, the traces of `analysis`, with a logic net
/// or bus `D(name)` read from the analysis' event histories.
fn resolve_derived_expression<W: OutputWaveform>(
    expression: &str,
    analysis: &AnalysisResult<W>,
    waveforms: &[W],
    output_name: &str,
    complex_policy: rspice_results::saved_output::ComplexExpressionPolicy,
) -> Result<Resolved<W>, String> {
    let values = calculator::retained::WaveformsContext::with_policy(waveforms, complex_policy);
    resolve_derived_with(
        expression,
        output_name,
        &events::WithEvents::new(&values, analysis.result_payload.as_ref(), waveforms),
        waveforms.first(),
    )
}

fn resolve_derived_with<W: OutputWaveform>(
    expression: &str,
    output_name: &str,
    context: &impl calculator::evaluator::EvaluationContext,
    axis_source: Option<&W>,
) -> Result<Resolved<W>, String> {
    let parsed = calculator::spice_parser::Parser::new(expression)
        .try_parse()
        .map_err(|error| format!("expression parse failed: {error}"))?;
    // A measure that finds no value says why in its own words
    // ("phaseMargin finds no frequency …"); that sentence is the reason.
    // A name the run's data lacks reads as plainly: a bare name, a signal
    // the run did not save or a misspelt one, becomes "the run saved no
    // signal named I(rload)", and a sentence ("@baseline names another
    // run, …") already says why.
    let value = calculator::evaluator::evaluate(&parsed, context).map_err(|error| match error {
        calculator::evaluator::EvaluationError::MathError(reason) => reason,
        calculator::evaluator::EvaluationError::IdentifierNotFound(name)
            if !name.contains(char::is_whitespace) =>
        {
            format!("the run saved no signal named {name}")
        }
        calculator::evaluator::EvaluationError::IdentifierNotFound(reason) => reason,
        error => format!("expression evaluation failed: {error}"),
    })?;
    let scalar = match value {
        CalcValue::Real(RealValue::Scalar(number)) => Some(
            ScalarOutputValue::new(number)
                .ok_or_else(|| format!("the expression evaluates to {number}, not a number"))?,
        ),
        _ => None,
    };
    calculator::retained::evaluated_waveform(
        value,
        output_name,
        axis_source.map(|source| &source.as_ref().x),
    )
    .map(|waveform| (W::from_retained(waveform), scalar))
}
fn resolve_device_quantity<W: OutputWaveform>(
    expression: &str,
    analysis: &AnalysisResult<W>,
    output_name: &str,
) -> Result<W, String> {
    let body = expression
        .trim()
        .strip_prefix('@')
        .ok_or_else(|| "device quantity must begin with '@'".to_owned())?;
    let open = body
        .find('[')
        .ok_or_else(|| "device quantity is missing '['".to_owned())?;
    let device = &body[..open];
    let quantity = body[open + 1..]
        .strip_suffix(']')
        .ok_or_else(|| "device quantity is missing ']'".to_owned())?;
    let report = analysis
        .device_op
        .as_ref()
        .ok_or_else(|| "analysis retained no device operating-point report".to_owned())?;
    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(device))
        .ok_or_else(|| format!("device '{device}' is absent from the operating-point report"))?;
    let value = entry
        .params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(quantity))
        .map(|(_, value)| *value)
        .ok_or_else(|| format!("device '{device}' has no '{quantity}' quantity"))?;
    Ok(W::from_retained(RetainedWaveform::new(
        output_name,
        vec![0.0],
        vec![value],
    )))
}

fn clone_named_waveform<W: OutputWaveform>(
    waveforms: &[W],
    source: &str,
    output_name: &str,
) -> Result<W, String> {
    find_waveform(waveforms, source)
        .map(|waveform| clone_with_name(waveform, output_name))
        .ok_or_else(|| format!("source waveform '{source}' is absent"))
}

fn find_waveform<'a, W: OutputWaveform>(waveforms: &'a [W], requested: &str) -> Option<&'a W> {
    let requested = requested.trim();
    find_literal_waveform(waveforms, requested).or_else(|| {
        if let Some((device, quantity)) =
            rspice_results::saved_output::device_current_probe(requested)
        {
            let engine = rspice_vocabulary::hierarchy_path::ProbeTarget::engine_alias(device)?;
            return find_literal_waveform(waveforms, &format!("@{engine}[{quantity}]"));
        }
        let (current, node) = probe_identity(requested);
        let engine = rspice_vocabulary::hierarchy_path::ProbeTarget::engine_alias(node)?;
        find_literal_waveform(
            waveforms,
            &format!("{}({engine})", if current { "I" } else { "V" }),
        )
    })
}

fn find_literal_waveform<'a, W: OutputWaveform>(
    waveforms: &'a [W],
    requested: &str,
) -> Option<&'a W> {
    // Exact authored names win before compatibility with bare engine nodes.
    // A node named V1 and branch I(V1) are different physical quantities.
    waveforms
        .iter()
        .find(|waveform| waveform.as_ref().name.eq_ignore_ascii_case(requested))
        .or_else(|| {
            waveforms.iter().find(|waveform| {
                let source = waveform
                    .as_ref()
                    .complex
                    .as_ref()
                    .map_or(waveform.as_ref().name.as_str(), |complex| {
                        complex.source_name.as_str()
                    });
                let (current, node) = probe_identity(source);
                let (requested_current, requested_node) = probe_identity(requested);
                current == requested_current && node.eq_ignore_ascii_case(requested_node)
            })
        })
}

fn waveform_matches_requested<W: OutputWaveform>(waveform: &W, requested: &str) -> bool {
    find_waveform(std::slice::from_ref(waveform), requested).is_some()
}

fn clone_with_name<W: OutputWaveform>(source: &W, name: &str) -> W {
    let mut waveform = source.clone();
    waveform.as_mut().name = name.to_owned();
    waveform
}
