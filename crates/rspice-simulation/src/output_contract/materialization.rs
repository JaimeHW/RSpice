//! Exact saved-output calculation and retention, independent of host presentation.

use super::{PreparedSavedOutput, parse_probe, parse_rf_port, probe_identity};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::calculator;
use rspice_results::calculator::evaluator::{CalcValue, RealValue};
use rspice_results::saved_output::{
    SavedOutputKind, SavedOutputMaterializationStatus, ScalarOutputValue,
};
use rspice_results::waveform::RetainedWaveform;
use rspice_vocabulary::signal_name::find_signal;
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
        analysis.waveform_coordinate_unit(),
        |signal| calculator::retained::find_waveform(waveforms, signal),
    )
}

fn resolve_derived_with<'a, W: OutputWaveform>(
    expression: &str,
    output_name: &str,
    context: &impl calculator::evaluator::EvaluationContext,
    axis_source: Option<&W>,
    x: Option<&str>,
    source: impl Fn(&str) -> Option<&'a RetainedWaveform>,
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
    // The solved basis can be discarded immediately after adoption. State
    // the unit on the samples now, including the linear dimensionless unit
    // "1" (an empty producer label means unstated, not dimensionless).
    let unit = calculator::retained::saved_expression_unit(&parsed, x, source);
    let mut waveform = calculator::retained::evaluated_waveform(
        value,
        output_name,
        axis_source.map(|source| &source.as_ref().x),
    )?;
    waveform.unit = unit;
    Ok((W::from_retained(waveform), scalar))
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
            rspice_results::saved_output::device_trace_probe(requested)
        {
            let engine = rspice_vocabulary::hierarchy_path::ProbeTarget::engine_alias(device);
            let instance = engine.as_deref().unwrap_or(device);
            // A module's variable is kept under the name a deck reads it by,
            // `X1:vdiff`, of which `@X1[vdiff]` is another spelling.
            let variable = rspice_results::saved_output::device_current_probe(requested)
                .is_none()
                .then(|| find_literal_waveform(waveforms, &format!("{instance}:{quantity}")))
                .flatten();
            return variable.or_else(|| {
                find_literal_waveform(waveforms, &format!("@{}[{quantity}]", engine.as_deref()?))
            });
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
    find_signal(
        waveforms.iter(),
        |waveform| waveform.as_ref().name.as_str(),
        requested,
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_results::analysis_type::AnalysisType;
    use rspice_results::saved_output::ComplexExpressionPolicy;
    use rspice_simulation_contract::analysis_spec::AnalysisSpec;
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};
    use rspice_vocabulary::product::AnalysisInstanceId;

    #[test]
    fn saved_output_dimensions_follow_the_bound_operands() {
        let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "tran", 0.0);
        analysis.waveforms = vec![
            RetainedWaveform::new("V(in)", vec![0., 1.], vec![1., 2.]).with_unit("V"),
            RetainedWaveform::new("V(out)", vec![0., 1.], vec![0.5, 1.]).with_unit("V"),
            RetainedWaveform::new("I(vdd)", vec![0., 1.], vec![0.25, 0.5]).with_unit("A"),
        ];
        let read = |expression| {
            resolve_derived_expression(
                expression,
                &analysis,
                &analysis.waveforms,
                "alias",
                ComplexExpressionPolicy::Rectangular,
            )
        };
        for (text, label, first) in [
            ("V(out)/V(in)", "1", 0.5),
            ("db(V(out)/V(in))", "dB", -6.020599913279624),
            ("V(out)/I(vdd)", "Ω", 2.0),
            ("V(out)*I(vdd)", "W", 0.125),
            ("deriv(V(out))", "V/s", 0.5),
            ("max(V(out)*I(vdd))", "W", 0.5),
        ] {
            let (wave, _) = read(text).unwrap_or_else(|error| panic!("{text}: {error}"));
            assert_eq!(wave.unit.as_deref(), Some(label), "{text}");
            assert!((wave.y.sample(0).unwrap() - first).abs() < 1e-10, "{text}");
        }
        assert_eq!(read("V(out)+I(vdd)").unwrap().0.unit, None);
        assert!(read("V(out)+V(missing)").is_err());
        assert!(read("V(out)/").is_err());
    }

    /// An operating point solves a single moment, so a node's voltage there
    /// is one number a limit can be held against, saved or not. A transient's
    /// is a waveform, which has to be measured first.
    #[test]
    fn a_voltage_at_an_operating_point_is_one_number() {
        let read = |expression: &str, save: bool, spec: AnalysisSpec, solved: AnalysisResult| {
            let output = SavedOutput::new(
                "vout",
                expression,
                SavedOutputCompatibility::AllCompatibleAnalyses,
            )
            .expect("a valid output")
            .with_save(save);
            let contract = PreparedSavedOutput::prepare(&output, AnalysisInstanceId::new(), &spec)
                .expect("it prepares")
                .expect("it applies");
            let mut analysis = solved;
            materialize_saved_outputs(&mut analysis, &[contract]);
            analysis
                .validate_retained_evidence()
                .expect("the results are whole");
            let mut evidence = analysis.saved_output_evidence(output.id);
            assert_eq!(evidence.len(), 1, "{expression}");
            evidence.remove(0)
        };
        let voltage =
            |name: &str, value: f64| rspice_results::operating_point::OperatingPointValue {
                name: name.to_owned(),
                value,
                unit: "V".to_owned(),
            };
        let solved = AnalysisResult::new(1, AnalysisType::DcOp, "OP", 0.0).with_dc_op(
            rspice_results::operating_point::DcOpResult {
                node_voltages: vec![voltage("V(in)", 5.0), voltage("V(out)", 3.0)],
                ..Default::default()
            },
        );
        for (expression, save, value) in [
            ("V(out)", true, 3.0),
            ("V(out)", false, 3.0),
            ("V(in)-V(out)", true, 2.0),
        ] {
            let evidence = read(expression, save, AnalysisSpec::LegacyDcOp, solved.clone());
            assert_eq!(evidence.value, Some(value), "{expression}, save = {save}");
            assert!(evidence.passed, "{expression}");
            assert_eq!(evidence.failure, None, "{expression}");
            let unit = evidence.unit.expect("a voltage's unit");
            assert_eq!(unit.symbol(), Some("V"), "{expression}");
        }

        let mut transient = AnalysisResult::new(1, AnalysisType::Transient, "TRAN", 0.0);
        transient.waveforms =
            vec![RetainedWaveform::new("V(out)", vec![0.0, 1.0], vec![0.0, 3.0]).with_unit("V")];
        let transient_spec = AnalysisSpec::Transient {
            stop_time: 1.0,
            step_time: 0.25,
            start_time: 0.0,
            max_timestep: None,
            uic: false,
        };
        let evidence = read("V(out)", true, transient_spec, transient);
        assert_eq!(evidence.value, None);
        assert_eq!(
            evidence.failure.as_deref(),
            Some("vout is a waveform, not one number; measure it, for example max(V(out))")
        );
    }
}
