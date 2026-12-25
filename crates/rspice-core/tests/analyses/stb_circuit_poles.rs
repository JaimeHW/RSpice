//! Circuit stability is evidence about every natural mode, including hidden modes.
use rspice_core::analysis::pole_zero::StabilityVerdict;
use rspice_core::analysis::stb::{
    CircuitPoleEvidence, CircuitPoleFailure, StbConfig, StbSweepType,
};
use rspice_core::{Engine, Netlist, NoAbort, ResourceLimits};

const LOOP: &str = "E1 eo 0 ctrl 0 -10\nVPROBE eo x 0\nR1 x ctrl 1k\nC1 ctrl 0 1u\n";

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stable_loop_margins_do_not_hide_a_lossless_natural_mode() {
    let extra = "Lhidden1 a 0 1\nLhidden2 b 0 3\nChidden1 a 0 3\nChidden2 b 0 5\nCcouple a b 4\n";
    let result = Engine::default()
        .run_stb(&netlist(extra), config())
        .unwrap();
    assert_eq!(
        result.result.circuit_poles.spectrum().unwrap().poles.len(),
        5
    );
    assert_eq!(
        result.result.stability_verdict(),
        StabilityVerdict::Unstable
    );
}
fn config() -> StbConfig {
    StbConfig::new()
        .with_sweep(10.0, 10000.0, 3)
        .with_sweep_type(StbSweepType::Linear)
        .with_probe("VPROBE")
        .with_nyquist(true)
}
fn netlist(extra: &str) -> Netlist {
    Netlist::parse(&format!("Loop\n{LOOP}{extra}\n.end\n")).unwrap()
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_reports_closed_loop_modes_and_detects_a_hidden_unstable_state() {
    let stable = Engine::default().run_stb(&netlist(""), config()).unwrap();
    let spectrum = stable.result.circuit_poles.spectrum().unwrap();
    assert_eq!(spectrum.poles.len(), 1);
    assert!((spectrum.poles[0].re + 11000.0).abs() < 1e-7);
    assert_eq!(stable.result.stability_verdict(), StabilityVerdict::Stable);
    let hidden = Engine::default()
        .run_stb(
            &netlist("Ghidden hidden 0 hidden 0 -1\nChidden hidden 0 1"),
            config(),
        )
        .unwrap();
    assert_eq!(hidden.loop_gains, stable.loop_gains);
    assert_eq!(hidden.result.margins, stable.result.margins);
    assert_eq!(
        hidden.result.stability_verdict(),
        StabilityVerdict::Unstable
    );
    assert_eq!(
        hidden.result.circuit_poles.spectrum().unwrap().poles.len(),
        2
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_retains_unsupported_and_resource_limited_pole_evidence() {
    let unsupported = Engine::default()
        .run_stb(&netlist("B1 ctrl 0 I={FREQ*1p*V(ctrl)}"), config())
        .unwrap();
    assert!(matches!(
        unsupported.result.circuit_poles,
        CircuitPoleEvidence::Unavailable {
            cause: CircuitPoleFailure::Unsupported { .. }
        }
    ));
    assert_eq!(
        unsupported.result.stability_verdict(),
        StabilityVerdict::Indeterminate
    );
    assert_eq!(unsupported.loop_gains.len(), 3);
    // Each extra sample retains its frequency and both components of T.
    // Reserve only retained samples and the fixed slots for unavailable
    // pole evidence, excluding the optional spectrum and its scratch space.
    let reference = Engine::default().run_stb(&netlist(""), config()).unwrap();
    assert!(!reference.result.margin_refinement.is_empty());
    let minimum = 3 * 12 + 10 + 3 * reference.result.margin_refinement.len();
    let mut engine_config = rspice_core::engine::SimulationConfig::default();
    engine_config.resource_limits.max_result_values = minimum - 1;
    let error = Engine::new(engine_config.clone())
        .run_stb(&netlist(""), config())
        .unwrap_err();
    assert!(matches!(
        error,
        rspice_core::SimulationError::ResourceLimit(error)
            if error.resource == rspice_core::ResourceKind::ResultValues
                && error.requested == minimum && error.limit == minimum - 1
    ));

    engine_config.resource_limits.max_result_values = minimum;
    let limited = Engine::new(engine_config)
        .run_stb(&netlist(""), config())
        .unwrap();
    let CircuitPoleEvidence::Unavailable {
        cause:
            CircuitPoleFailure::ResourceLimit {
                resource,
                requested,
                limit,
            },
    } = &limited.result.circuit_poles
    else {
        panic!("{:?}", limited.result.circuit_poles)
    };
    assert_eq!(resource, "result_values");
    assert_eq!(
        limited.result.margin_refinement,
        reference.result.margin_refinement
    );
    assert_eq!(limited.retained_value_count(), minimum);
    assert_eq!(*limit, minimum);
    assert!(*requested > *limit);
    assert_eq!(
        limited.result.stability_verdict(),
        StabilityVerdict::Indeterminate
    );
    limited
        .result
        .validate_with_abort(&ResourceLimits::default(), &NoAbort)
        .unwrap();
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_diagnostic_byte_limit_keeps_its_typed_resource_error() {
    let mut engine_config = rspice_core::engine::SimulationConfig::default();
    engine_config.resource_limits.max_external_data_bytes = 0;
    let error = Engine::new(engine_config)
        .run_stb(&netlist("B1 ctrl 0 I={FREQ*1p*V(ctrl)}"), config())
        .unwrap_err();
    assert!(
        matches!(error, rspice_core::SimulationError::ResourceLimit(limit)
        if limit.resource == rspice_core::ResourceKind::ExternalDataBytes
            && limit.limit == 0 && limit.requested > 0)
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_uses_the_accepted_nonlinear_capacitance_bias() {
    use rspice_core::config::ExpressionDialect;
    use rspice_core::engine::{SimulationConfig, SpiceDialect};
    use rspice_core::netlist::NetlistParseOptions;
    let source = format!(
        "Biased loop\n{}I1 0 ctrl 11m\n.end\n",
        LOOP.replace("C1 ctrl 0 1u", "C1 ctrl 0 C={1u*(1+V(ctrl))}")
    );
    let netlist = Netlist::parse_with_options(
        &source,
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..Default::default()
        },
    )
    .unwrap();
    let result = Engine::new_with_resolved_config(
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce),
    )
    .run_stb(&netlist, config())
    .unwrap();
    let poles = &result.result.circuit_poles.spectrum().unwrap().poles;
    assert_eq!(poles.len(), 1);
    assert!((poles[0].re + 5500.0).abs() < 1e-6, "{poles:?}");
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn retained_stb_spectra_validate_and_legacy_results_stay_indeterminate() {
    let result = Engine::default()
        .run_stb(&netlist(""), config())
        .unwrap()
        .result;
    let mut json = serde_json::to_value(&result).unwrap();
    let roundtrip: rspice_core::analysis::stb::StbResult =
        serde_json::from_value(json.clone()).unwrap();
    assert_eq!(roundtrip, result);
    roundtrip
        .validate_with_abort(&ResourceLimits::default(), &NoAbort)
        .unwrap();
    use rspice_core::execution::{
        AnalysisInstanceId, AnalysisKind, AnalysisResultDocument, ResultPayload,
    };
    let document = AnalysisResultDocument::from_stability(
        AnalysisInstanceId::new(AnalysisKind::Stb, 0),
        &result,
    )
    .unwrap()
    .build()
    .unwrap();
    let decoded = AnalysisResultDocument::from_json(&document.to_json().unwrap()).unwrap();
    let ResultPayload::Stb(payload) = decoded.payload() else {
        panic!()
    };
    assert_eq!(payload.circuit_poles, result.circuit_poles);
    json.as_object_mut().unwrap().remove("circuit_poles");
    let legacy: rspice_core::analysis::stb::StbResult = serde_json::from_value(json).unwrap();
    assert_eq!(legacy.stability_verdict(), StabilityVerdict::Indeterminate);
    let mut corrupted = result;
    let CircuitPoleEvidence::Available { spectrum } = &mut corrupted.circuit_poles else {
        panic!()
    };
    spectrum.poles.clear();
    assert!(
        corrupted
            .validate_with_abort(&ResourceLimits::default(), &NoAbort)
            .is_err()
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn nested_pole_workspace_limits_preserve_a_valid_stb_sweep_and_total_budget() {
    // A five-unknown descriptor reaches multiple nested exact reducers. Its
    // optional spectrum must not turn a valid loop sweep into a circuit error.
    let netlist = Netlist::parse("Budgeted loop\nE1 out 0 sense 0 -100\nVprobe out drive 0\nR1 drive sense 1k\nC1 sense 0 159.154943091895n\n.stb lin 3 10 1meg probe=Vprobe\n.end\n").unwrap();
    let config = StbConfig::try_from(&netlist.analyses[0]).unwrap();
    let reference = Engine::default().run_stb(&netlist, config.clone()).unwrap();
    let mut missing = 0;
    let mut available = 0;
    // The wider bracket here needs a different number of measurements.
    assert!(!reference.result.margin_refinement.is_empty());
    let minimum = 3 * 12 + 10 + 3 * reference.result.margin_refinement.len();
    for budget in [
        minimum, 250, 600, 900, 1200, 1404, 1450, 1499, 1600, 2048, 4096,
    ] {
        let mut policy = rspice_core::SimulationConfig::default();
        policy.resource_limits.max_result_values = budget;
        let engine = Engine::try_new(policy).unwrap();
        let result = engine
            .run_stb(&netlist, config.clone())
            .unwrap_or_else(|error| panic!("budget {budget}: {error}"));
        assert!(result.retained_value_count() <= budget);
        assert_eq!(result.loop_gains, reference.loop_gains);
        assert_eq!(
            result.result.margin_refinement,
            reference.result.margin_refinement
        );
        assert_eq!(result.result.margins, reference.result.margins);
        result
            .result
            .validate_with_abort(&ResourceLimits::default(), &NoAbort)
            .unwrap();
        match &result.result.circuit_poles {
            CircuitPoleEvidence::Unavailable {
                cause:
                    CircuitPoleFailure::ResourceLimit {
                        requested,
                        limit,
                        resource,
                    },
            } => {
                missing += 1;
                assert_eq!(resource, "result_values");
                assert_eq!(*limit, budget);
                assert!(
                    *requested > *limit,
                    "budget {budget}: {requested} <= {limit}"
                );
                assert_eq!(
                    result.result.stability_verdict(),
                    StabilityVerdict::Indeterminate
                );
            }
            CircuitPoleEvidence::Available { .. } => {
                available += 1;
                assert_eq!(result.result.circuit_poles, reference.result.circuit_poles);
            }
            other => panic!("budget {budget}: {other:?}"),
        }
        match engine.run_pole_spectrum(&netlist) {
            Ok(spectrum) => assert_eq!(
                &spectrum,
                reference.result.circuit_poles.spectrum().unwrap()
            ),
            Err(rspice_core::SimulationError::ResourceLimit(error)) => {
                assert_eq!(error.resource, rspice_core::ResourceKind::ResultValues);
                assert_eq!(error.limit, budget);
                assert!(error.requested > error.limit);
            }
            other => panic!("budget {budget}: {other:?}"),
        }
    }
    assert!(missing > 0 && available > 0);
}
