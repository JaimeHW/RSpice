//! Dispatch for frequency-domain analyses.

use std::collections::HashMap;

use rspice_core::abort_signal::AbortSignal;

use super::insert_scalar_waveform;
use crate::engine_services as svc_runner;
use crate::error::SimulationError;
use crate::execution_artifact::ResolvedExecutionDependencies;
use crate::execution_artifact::materialize_periodic_consumer;
use crate::execution_options::SpecExecutionOptions;
use crate::results::{PstbFloquetMode, SampledWaveform, SimulationResult};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::analysis_spec::SpPort;
use rspice_simulation_contract::config::FrequencySweep;

pub(super) fn run_frequency_spec(
    spec: AnalysisSpec,
    options: SpecExecutionOptions,
    netlist: &str,
    dependencies: &ResolvedExecutionDependencies,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    super::ensure_not_aborted(abort)?;
    match spec {
        AnalysisSpec::Pac | AnalysisSpec::Hbac => run_pac(netlist, options, dependencies, context),
        AnalysisSpec::Pxf => run_pxf(netlist, options, dependencies, context),
        AnalysisSpec::Pnoise => run_pnoise(netlist, options, dependencies, context),
        AnalysisSpec::Pstb => run_pstb(netlist, options, dependencies, context),
        AnalysisSpec::Hbstb {
            probe_node,
            start_freq,
            stop_freq,
            sweep,
            points_per_decade,
            compute_nyquist,
            probe_pair,
        } => run_hbstb(
            netlist,
            core_stb_config(StbRequest {
                probe_node,
                start_freq,
                stop_freq,
                sweep,
                points_per_decade,
                compute_nyquist,
                probe_pair,
            }),
            dependencies,
            context,
        ),
        spec @ (AnalysisSpec::SParameter { .. }
        | AnalysisSpec::Tf { .. }
        | AnalysisSpec::Stb { .. }) => {
            run_small_signal_spec(spec, netlist, svc_runner::Bias::OperatingPoint, context)
                .map(|(result, _)| result)
        }
        other => Err(super::misrouted_spec_error("frequency", &other)),
    }
}

/// Run a `.SP`, `.TF` or `.STB` request around `bias`, returning the time of
/// the transient state it linearized at, if any. Both biases project the
/// result through the same code.
pub(super) fn run_small_signal_spec(
    spec: AnalysisSpec,
    netlist: &str,
    bias: svc_runner::Bias<'_>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<(SimulationResult, Option<f64>), SimulationError> {
    match spec {
        AnalysisSpec::SParameter {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            z0,
            ports,
            do_noise,
        } => run_sparameter(
            netlist,
            SParameterRequest {
                start_freq,
                stop_freq,
                points_per_unit,
                sweep,
                z0,
                ports,
                do_noise,
            },
            bias,
            context,
        ),
        AnalysisSpec::Tf {
            output_expression,
            accuracy,
            sweep: Some(sweep),
            ..
        } => run_swept_tf(&output_expression, &sweep, accuracy, netlist, bias, context)
            .map(|result| (result, None)),
        AnalysisSpec::Tf {
            input_source,
            output_expression,
            transfer_gain,
            input_resistance,
            output_resistance,
            normalization,
            accuracy,
            sweep: None,
        } => run_tf(
            netlist,
            svc_runner::TfRunConfig {
                input_source,
                output_expression,
                transfer_gain,
                input_resistance,
                output_resistance,
                normalization,
                accuracy: match accuracy {
                    rspice_simulation_contract::analysis_spec::TfAccuracy::Fast => {
                        svc_runner::TfAccuracy::Fast
                    }
                    rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced => {
                        svc_runner::TfAccuracy::Balanced
                    }
                    rspice_simulation_contract::analysis_spec::TfAccuracy::Accurate => {
                        svc_runner::TfAccuracy::Accurate
                    }
                    rspice_simulation_contract::analysis_spec::TfAccuracy::Robust => {
                        svc_runner::TfAccuracy::Robust
                    }
                },
            },
            normalization,
            accuracy,
            bias,
            context,
        ),
        AnalysisSpec::Stb {
            probe_node,
            start_freq,
            stop_freq,
            sweep,
            points_per_decade,
            compute_nyquist,
            probe_pair,
        } => run_stb(
            netlist,
            core_stb_config(StbRequest {
                probe_node,
                start_freq,
                stop_freq,
                sweep,
                points_per_decade,
                compute_nyquist,
                probe_pair,
            }),
            bias,
            context,
        ),
        other => Err(super::misrouted_spec_error("frequency", &other)),
    }
}

/// A loop-stability request's settings, wherever its loop is measured.
struct StbRequest {
    probe_node: String,
    start_freq: f64,
    stop_freq: f64,
    sweep: FrequencySweep,
    points_per_decade: usize,
    compute_nyquist: bool,
    probe_pair: Option<rspice_simulation_contract::stb_draft::StbProbePair>,
}

/// The engine's configuration for `request`.
fn core_stb_config(request: StbRequest) -> rspice_core::analysis::stb::StbConfig {
    let mut config = rspice_core::analysis::stb::StbConfig::new()
        .with_sweep(
            request.start_freq,
            request.stop_freq,
            request.points_per_decade,
        )
        .with_sweep_type(stb_sweep_type(request.sweep))
        .with_probe(&request.probe_node)
        .with_nyquist(request.compute_nyquist);
    if let Some(pair) = request.probe_pair {
        config = config.with_probe_pair(
            &pair.second,
            match pair.loop_mode {
                rspice_simulation_contract::stb_draft::StbLoop::Differential => {
                    rspice_core::netlist::StbLoopMode::Differential
                }
                rspice_simulation_contract::stb_draft::StbLoop::CommonMode => {
                    rspice_core::netlist::StbLoopMode::CommonMode
                }
            },
        );
    }
    config
}

struct SParameterRequest {
    start_freq: f64,
    stop_freq: f64,
    points_per_unit: usize,
    sweep: FrequencySweep,
    z0: f64,
    ports: Vec<SpPort>,
    do_noise: bool,
}

fn run_sparameter(
    netlist: &str,
    request: SParameterRequest,
    bias: svc_runner::Bias<'_>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<(SimulationResult, Option<f64>), SimulationError> {
    let abort = context.abort;
    let sweep = request.sweep;
    let mut configured_ports = Vec::with_capacity(request.ports.len());
    for port in request.ports {
        super::ensure_not_aborted(abort)?;
        configured_ports.push(svc_runner::SParameterPort {
            node_pos: port.node_pos,
            node_neg: port.node_neg,
            z0: port.z0,
        });
    }
    let cfg = svc_runner::SParameterRunConfig {
        start_freq: request.start_freq,
        stop_freq: request.stop_freq,
        points_per_unit: request.points_per_unit,
        sweep,
        z0: request.z0,
        ports: configured_ports,
        do_noise: request.do_noise,
    };
    let (run, state_time) = super::run_abort_aware_service(abort, || {
        svc_runner::run_sparameter_analysis_with_bias(netlist, &cfg, bias, context)
    })?;
    let data = run.scattering;
    let mut frequencies = Vec::with_capacity(data.data.len());
    for point in &data.data {
        super::ensure_not_aborted(abort)?;
        frequencies.push(point.frequency);
    }
    let reference_impedances_ohm = data.ports.iter().map(|port| port.z0).collect();
    let mut waveforms = HashMap::new();
    for row in 0..data.num_ports {
        super::ensure_not_aborted(abort)?;
        for col in 0..data.num_ports {
            super::ensure_not_aborted(abort)?;
            let name = if data.num_ports <= 9 {
                format!("S{}{}", row + 1, col + 1)
            } else {
                format!("S{}_{}", row + 1, col + 1)
            };
            let trace = data.data.iter().map(|point| point.get(row + 1, col + 1));
            let mut waveform = complex_waveform(name.clone(), &frequencies, trace, abort)?;
            waveform.y_unit = "1".to_owned();
            waveforms.insert(name, waveform);
        }
    }

    let noise_reference_temperature_kelvin = run
        .port_noise
        .as_ref()
        .map(|noise| noise.reference_temperature_kelvin);
    if let Some(noise) = run.port_noise {
        for row in 0..data.num_ports {
            for column in 0..data.num_ports {
                let name = format!("CY({},{})", row + 1, column + 1);
                let values = noise
                    .points
                    .iter()
                    .map(|point| point.current_correlation[row][column]);
                let mut waveform = complex_waveform(name.clone(), &frequencies, values, abort)?;
                waveform.y_unit = "A²/Hz".to_owned();
                waveforms.insert(name, waveform);
            }
        }
        if let Some(parameters) = noise.two_port {
            let mut resistance = Vec::with_capacity(parameters.len());
            let mut factor = Vec::with_capacity(parameters.len());
            let mut minimum = Vec::with_capacity(parameters.len());
            for parameter in &parameters {
                super::ensure_not_aborted(abort)?;
                resistance.push(parameter.noise_resistance);
                factor.push(parameter.noise_factor);
                minimum.push(parameter.minimum_noise_factor);
            }
            for (name, unit, values) in [
                ("Rn", "Ω", resistance),
                ("F", "1", factor),
                ("Fmin", "1", minimum),
            ] {
                insert_scalar_waveform(
                    &mut waveforms,
                    name.to_owned(),
                    frequencies.clone(),
                    values,
                    unit,
                );
            }
            let mut optimum = complex_waveform(
                "Sopt".to_owned(),
                &frequencies,
                parameters
                    .iter()
                    .map(|parameter| parameter.optimum_source_reflection),
                abort,
            )?;
            optimum.y_unit = "1".to_owned();
            waveforms.insert("Sopt".to_owned(), optimum);
        }
    }
    let result = SimulationResult::Ac {
        convergence: None,
        frequencies,
        waveforms,
        measurements: Vec::new(),
        reference_impedances_ohm: Some(reference_impedances_ohm),
        noise_reference_temperature_kelvin,
    };
    Ok((result, state_time))
}

fn run_tf(
    netlist: &str,
    config: svc_runner::TfRunConfig,
    normalization: rspice_simulation_contract::analysis_spec::TfNormalization,
    accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy,
    bias: svc_runner::Bias<'_>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<(SimulationResult, Option<f64>), SimulationError> {
    let abort = context.abort;
    let (data, state_time) = super::run_abort_aware_service(abort, || {
        svc_runner::run_tf_analysis_with_bias(netlist, &config, bias, context)
    })?;
    super::ensure_not_aborted(abort)?;

    let input_quantity = transfer_quantity(data.gain_metadata.input_quantity);
    let output_quantity = transfer_quantity(data.gain_metadata.output_quantity);
    let result = SimulationResult::TransferFunction {
        input_source: data.input_source,
        output_expression: data.output_label,
        input_quantity,
        output_quantity,
        input_unit: quantity_unit(input_quantity).to_owned(),
        output_unit: quantity_unit(output_quantity).to_owned(),
        normalization,
        accuracy,
        gain: data
            .gain
            .map(|value| transfer_scalar(value, "transfer gain"))
            .transpose()?,
        input_resistance: data
            .input_resistance
            .map(|value| transfer_scalar(value, "input resistance"))
            .transpose()?,
        output_resistance: data
            .output_resistance
            .map(|value| transfer_scalar(value, "output resistance"))
            .transpose()?,
        nominal_input: finite_optional(data.nominal_input, "nominal input")?,
        nominal_output: finite_optional(data.nominal_output, "nominal output")?,
    };
    Ok((result, state_time))
}

/// A swept transfer function, as an AC-shaped result: one complex curve per
/// independent source, named as the ratio it is, the output as the form
/// writes it over the source (`V(out)/VIN`), in the output's unit per the
/// source's (`V/V`, `V/A`, `A/V`, `A/A`), drawn on the Bode sheet as an AC
/// response is.
///
/// A source named alone would read as a signal of its own: its magnitude
/// `|VIN|` as the source's, and its phase `phase(VDD)` respelled as the net
/// a drawing names `vdd`, which is how a result names a bare node.
fn run_swept_tf(
    output_expression: &str,
    sweep: &rspice_simulation_contract::config::TfSweepSpec,
    accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy,
    netlist: &str,
    bias: svc_runner::Bias<'_>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    let data = super::run_abort_aware_service(abort, || {
        svc_runner::run_swept_tf_analysis(
            netlist,
            output_expression,
            sweep,
            accuracy,
            bias,
            context,
        )
    })?;
    let output_unit = quantity_unit(transfer_quantity(data.output_quantity));
    let output = output_expression.trim();
    let mut waveforms = HashMap::new();
    for source in data.sources {
        let name = format!("{output}/{}", source.source);
        let unit = format!(
            "{output_unit}/{}",
            quantity_unit(transfer_quantity(source.quantity))
        );
        let mut curve = complex_waveform(
            name.clone(),
            &data.frequencies,
            source.transfer.into_iter(),
            abort,
        )?;
        curve.y_unit = unit;
        waveforms.insert(name, curve);
    }
    Ok(SimulationResult::Ac {
        convergence: None,
        noise_reference_temperature_kelvin: None,
        reference_impedances_ohm: None,
        frequencies: data.frequencies,
        waveforms,
        measurements: Vec::new(),
    })
}

fn transfer_quantity(quantity: svc_runner::TfQuantity) -> crate::results::TransferFunctionQuantity {
    match quantity {
        svc_runner::TfQuantity::Voltage => crate::results::TransferFunctionQuantity::Voltage,
        svc_runner::TfQuantity::Current => crate::results::TransferFunctionQuantity::Current,
    }
}

fn quantity_unit(quantity: crate::results::TransferFunctionQuantity) -> &'static str {
    match quantity {
        crate::results::TransferFunctionQuantity::Voltage => "V",
        crate::results::TransferFunctionQuantity::Current => "A",
    }
}

fn transfer_scalar(
    value: f64,
    label: &str,
) -> Result<crate::results::TransferFunctionScalar, SimulationError> {
    if value.is_nan() {
        return Err(SimulationError::InvalidConfig(format!(
            "TF {label} is not a number"
        )));
    }
    Ok(crate::results::TransferFunctionScalar::from_f64(value))
}

fn finite_optional(value: Option<f64>, label: &str) -> Result<Option<f64>, SimulationError> {
    value
        .map(|value| {
            if value.is_finite() {
                Ok(value)
            } else {
                Err(SimulationError::InvalidConfig(format!(
                    "TF {label} is non-finite"
                )))
            }
        })
        .transpose()
}

/// Which family froze the periodic state this task was resolved against.
///
/// Read off the artifact rather than off the request: the artifact is what was
/// actually produced, and the plan already proved it is the instance this task
/// binds. The request's own `FROM=` is checked against it inside the service,
/// where a mismatch is answered in one sentence naming both.
fn carrier_is_harmonic_balance(dependencies: &ResolvedExecutionDependencies) -> bool {
    dependencies.artifact_kind() == Some(crate::prepared_dependency::ExecutionArtifactKind::HbState)
}

fn run_pac(
    netlist: &str,
    options: SpecExecutionOptions,
    dependencies: &ResolvedExecutionDependencies,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let source_path = context.source_path;
    let abort = context.abort;
    let pac_cfg = required_execution_option(
        options.pac,
        "PAC analysis requires explicit PAC execution options",
        abort,
    )?;
    let data = if carrier_is_harmonic_balance(dependencies) {
        let hb_state = dependencies.hb_state().map_err(|error| {
            SimulationError::InvalidConfig(format!(
                "PAC harmonic-balance dependency is unavailable: {error}"
            ))
        })?;
        super::run_abort_aware_service(abort, || {
            let circuit = materialize_periodic_consumer(
                hb_state.environment(),
                netlist,
                source_path,
                dependencies,
                context.limits,
                abort,
            )?;
            svc_runner::run_pac_analysis_on_materialized_with_context(
                &circuit,
                &pac_cfg,
                Some(svc_runner::PeriodicCarrierState::HarmonicBalance(
                    hb_state.operating_point(),
                )),
                context,
            )
        })?
    } else {
        let periodic_state = dependencies.periodic_state().map_err(|error| {
            SimulationError::InvalidConfig(format!(
                "PAC periodic dependency is unavailable: {error}"
            ))
        })?;
        periodic_state
            .validate_consumer_basis(
                "PAC",
                pac_cfg.pss_fundamental_freq,
                pac_cfg.pss_num_harmonics,
                pac_cfg.pss_tolerance,
                false,
            )
            .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
        super::run_abort_aware_service(abort, || {
            let circuit = materialize_periodic_consumer(
                periodic_state.environment(),
                netlist,
                source_path,
                dependencies,
                context.limits,
                abort,
            )?;
            svc_runner::run_pac_analysis_on_materialized_with_context(
                &circuit,
                &pac_cfg,
                Some(svc_runner::PeriodicCarrierState::Shooting(
                    periodic_state.operating_point(),
                )),
                context,
            )
        })?
    };

    project_pac(data, abort)
}

fn project_pac(
    data: svc_runner::PacData,
    abort: &dyn AbortSignal,
) -> Result<SimulationResult, SimulationError> {
    let traces = data
        .traces
        .into_iter()
        .map(|trace| (trace.name, trace.unit, trace.values));
    Ok(SimulationResult::Ac {
        convergence: None,
        noise_reference_temperature_kelvin: None,
        reference_impedances_ohm: None,
        waveforms: pac_traces_to_complex_waveforms(&data.frequencies, traces, abort)?,
        frequencies: data.frequencies,
        measurements: Vec::new(),
    })
}

fn run_pxf(
    netlist: &str,
    options: SpecExecutionOptions,
    dependencies: &ResolvedExecutionDependencies,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let source_path = context.source_path;
    let abort = context.abort;
    let pxf_cfg = required_execution_option(
        options.pxf,
        "PXF analysis requires explicit PXF execution options",
        abort,
    )?;
    let data = if carrier_is_harmonic_balance(dependencies) {
        let hb_state = dependencies.hb_state().map_err(|error| {
            SimulationError::InvalidConfig(format!(
                "PXF harmonic-balance dependency is unavailable: {error}"
            ))
        })?;
        super::run_abort_aware_service(abort, || {
            let circuit = materialize_periodic_consumer(
                hb_state.environment(),
                netlist,
                source_path,
                dependencies,
                context.limits,
                abort,
            )?;
            svc_runner::run_pxf_analysis_on_materialized_with_context(
                &circuit,
                &pxf_cfg,
                Some(svc_runner::PeriodicCarrierState::HarmonicBalance(
                    hb_state.operating_point(),
                )),
                context,
            )
        })?
    } else {
        let periodic_state = dependencies.periodic_state().map_err(|error| {
            SimulationError::InvalidConfig(format!(
                "PXF periodic dependency is unavailable: {error}"
            ))
        })?;
        periodic_state
            .validate_consumer_basis(
                "PXF",
                pxf_cfg.pss_fundamental_freq,
                pxf_cfg.pss_num_harmonics,
                pxf_cfg.pss_tolerance,
                false,
            )
            .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
        super::run_abort_aware_service(abort, || {
            let circuit = materialize_periodic_consumer(
                periodic_state.environment(),
                netlist,
                source_path,
                dependencies,
                context.limits,
                abort,
            )?;
            svc_runner::run_pxf_analysis_on_materialized_with_context(
                &circuit,
                &pxf_cfg,
                Some(svc_runner::PeriodicCarrierState::Shooting(
                    periodic_state.operating_point(),
                )),
                context,
            )
        })?
    };

    project_pxf(data, abort)
}

fn project_pxf(
    data: svc_runner::PxfData,
    abort: &dyn AbortSignal,
) -> Result<SimulationResult, SimulationError> {
    let mut waveforms = HashMap::new();
    let transfer_name = format!(
        "H(sb{}->sb{}, {})",
        data.input_sideband, data.output_sideband, data.output_label
    );
    let transfer = complex_waveform(
        transfer_name.clone(),
        &data.offset_frequencies,
        data.transfer.iter().copied(),
        abort,
    )?;
    waveforms.insert(transfer_name, transfer);
    insert_scalar_waveform(
        &mut waveforms,
        "Converted Output Frequency".to_owned(),
        data.offset_frequencies.clone(),
        data.output_frequencies,
        "Hz",
    );
    insert_group_delay(&mut waveforms, data.group_delay, abort)?;

    // The document's own abscissa is the swept baseband offset, which is what
    // every curve above is stated against and what `AnalysisType::Pxf` names.
    Ok(SimulationResult::Ac {
        convergence: None,
        noise_reference_temperature_kelvin: None,
        reference_impedances_ohm: None,
        frequencies: data.offset_frequencies,
        waveforms,
        measurements: Vec::new(),
    })
}

fn run_pnoise(
    netlist: &str,
    options: SpecExecutionOptions,
    dependencies: &ResolvedExecutionDependencies,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let source_path = context.source_path;
    let abort = context.abort;
    let pnoise_cfg = required_execution_option(
        options.pnoise,
        "PNOISE analysis requires explicit PNOISE execution options",
        abort,
    )?;
    let data = if carrier_is_harmonic_balance(dependencies) {
        let hb_state = dependencies.hb_state().map_err(|error| {
            SimulationError::InvalidConfig(format!(
                "PNOISE harmonic-balance dependency is unavailable: {error}"
            ))
        })?;
        super::run_abort_aware_service(abort, || {
            let circuit = materialize_periodic_consumer(
                hb_state.environment(),
                netlist,
                source_path,
                dependencies,
                context.limits,
                abort,
            )?;
            svc_runner::run_pnoise_analysis_on_materialized_with_context(
                &circuit,
                &pnoise_cfg,
                svc_runner::PeriodicCarrierState::HarmonicBalance(hb_state.operating_point()),
                context,
            )
        })?
    } else {
        let periodic_state = dependencies.periodic_state().map_err(|error| {
            SimulationError::InvalidConfig(format!(
                "PNOISE periodic dependency is unavailable: {error}"
            ))
        })?;
        periodic_state
            .validate_consumer_basis(
                "PNOISE",
                pnoise_cfg.pss_fundamental_freq,
                pnoise_cfg.pss_num_harmonics,
                pnoise_cfg.pss_tolerance,
                pnoise_cfg.noise_ref == crate::periodic::PnoiseReference::Phase,
            )
            .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
        super::run_abort_aware_service(abort, || {
            let circuit = materialize_periodic_consumer(
                periodic_state.environment(),
                netlist,
                source_path,
                dependencies,
                context.limits,
                abort,
            )?;
            svc_runner::run_pnoise_analysis_on_materialized_with_context(
                &circuit,
                &pnoise_cfg,
                svc_runner::PeriodicCarrierState::Shooting(periodic_state.operating_point()),
                context,
            )
        })?
    };

    pnoise_result(data, abort)
}

fn frequency_measurement_units(symbol: &str) -> rspice_core::analysis::MeasurementUnits {
    use rspice_core::analysis::{MeasurementUnit, MeasurementUnits};
    MeasurementUnits {
        value: MeasurementUnit::Known(symbol.into()),
        raw_value: MeasurementUnit::Known(symbol.into()),
        axis: MeasurementUnit::Known("Hz".into()),
    }
}

pub(super) fn frequency_measurement(
    name: &str,
    value: f64,
    symbol: &str,
) -> rspice_core::MeasureResult {
    let mut result = rspice_core::MeasureResult::success(name, value);
    result.units = Some(frequency_measurement_units(symbol));
    result
}

fn pnoise_result(
    data: svc_runner::PnoiseData,
    abort: &dyn AbortSignal,
) -> Result<SimulationResult, SimulationError> {
    let timing = data
        .conversion
        .as_ref()
        .and_then(|conversion| conversion.sampling.as_ref())
        .is_some_and(|sampling| sampling.request.is_timing());
    let mut measurements = Vec::with_capacity(data.contributors.len() + 2);
    let mut shares = HashMap::with_capacity(data.contributors.len());
    for (name, percentage) in data.contributors {
        super::ensure_not_aborted(abort)?;
        measurements.push(frequency_measurement(
            &format!("noise_share_percent({name})"),
            percentage,
            "%",
        ));
        shares.insert(name, percentage);
    }
    let mut contributors = HashMap::with_capacity(data.contributor_spectra.len());
    let mut rows = Vec::new();
    for (name, values) in data.contributor_spectra {
        super::ensure_not_aborted(abort)?;
        if data.frequencies.len() >= 2 {
            let power = svc_runner::integrate_psd(&data.frequencies, &values, abort)
                .map_err(|error| SimulationError::SolverError(error.to_string()))?;
            let (device, mechanism) = super::periodic::split_noise_contributor_name(&name);
            rows.push(rspice_results::noise::NoiseContributorRow {
                device,
                mechanism,
                power,
                share_pct: shares.get(&name).copied().unwrap_or_default(),
            });
        }
        contributors.insert(name, values);
    }
    rows.sort_by(|left, right| {
        right
            .power
            .total_cmp(&left.power)
            .then_with(|| left.device.cmp(&right.device))
            .then_with(|| left.mechanism.cmp(&right.mechanism))
    });
    let summary = (data.output_rms.is_some() || data.conversion.is_some()).then(|| {
        let band = (
            data.frequencies.first().copied().unwrap_or_default(),
            data.frequencies.last().copied().unwrap_or_default(),
        );
        rspice_results::noise::NoiseSummary {
            input_quantity: data.input_quantity,
            conversion: data.conversion,
            noise_figure: None,
            rows,
            total_rms: data.output_rms,
            input_rms: data.input_rms,
            band,
        }
    });

    if let Some(value) = data.phase_rms_rad {
        measurements.push(frequency_measurement("phase_error_rms_rad", value, "rad"));
    }
    if let Some(value) = data.timing_jitter_rms_s {
        measurements.push(frequency_measurement("timing_jitter_rms_s", value, "s"));
    }
    // An oscillator's phase noise travels beside its output noise, which is
    // in V²/Hz like a driven run's.
    Ok(SimulationResult::Noise {
        output_unit: Some(rspice_core::analysis::MeasurementUnit::Known(
            if timing { "s²/Hz" } else { "V²/Hz" }.into(),
        )),
        frequencies: data.frequencies,
        output_noise: data.output_noise,
        phase_noise: data.phase_noise,
        input_noise: data.input_noise,
        contributors,
        summary,
        measurements,
    })
}

#[cfg(test)]
#[test]
fn sampled_pnoise_studio_runs_retained_hb_and_reports_timing_and_input_units() {
    use crate::periodic::{PnoiseReference, PnoiseRunConfig};
    use rspice_core::analysis::pnoise::{PeriodicNoiseEdge, PeriodicNoiseSampling};
    use rspice_simulation_contract::config::FrequencySweep;
    use svc_runner::test_entry::{ctx, parse};
    use svc_runner::{HbRunConfig, HbToneRunConfig};
    let netlist = parse("sampled studio\nI1 0 out SIN(0 1m 1k) AC 1\nR1 out 0 1k\n.end\n");
    let hb = svc_runner::run_hb_analysis_with_dc_seed_on_materialized_with_context(
        &netlist,
        &HbRunConfig {
            tones: vec![HbToneRunConfig::new(1000.0, 4)],
            ..Default::default()
        },
        None,
        ctx(&rspice_core::NoAbort),
    )
    .unwrap();
    for sampling in [
        PeriodicNoiseSampling::Phase {
            phase_degrees: 37.0,
        },
        PeriodicNoiseSampling::Edge {
            edge: PeriodicNoiseEdge::default(),
        },
        PeriodicNoiseSampling::Delay {
            edge: PeriodicNoiseEdge::default(),
            reference_node: "out".into(),
            reference_ref: None,
            reference_edge: PeriodicNoiseEdge::default(),
            periods: 0,
        },
    ] {
        let timing = sampling.is_timing();
        let input = !matches!(sampling, PeriodicNoiseSampling::Delay { .. });
        let config = PnoiseRunConfig {
            sampling: Some(sampling.clone()),
            pss_fundamental_freq: 1000.0,
            pss_num_harmonics: 4,
            start_freq: 100.0,
            stop_freq: 250.0,
            points_per_unit: 3,
            sweep: FrequencySweep::Linear,
            max_sideband: 1,
            output_node: "out".into(),
            input_source: "I1".into(),
            noise_ref: if input {
                PnoiseReference::Input
            } else {
                PnoiseReference::Output
            },
            integrated_noise: true,
            ..Default::default()
        };
        let data = svc_runner::run_pnoise_analysis_on_materialized_with_context(
            &netlist,
            &config,
            svc_runner::PeriodicCarrierState::HarmonicBalance(hb.operating_point.as_ref()),
            ctx(&rspice_core::NoAbort),
        )
        .unwrap();
        let result = pnoise_result(data, &rspice_core::NoAbort).unwrap();
        let SimulationResult::Noise {
            output_unit,
            output_noise,
            summary,
            measurements,
            ..
        } = result
        else {
            panic!()
        };
        assert_eq!(
            output_unit,
            Some(rspice_core::analysis::MeasurementUnit::Known(
                if timing { "s²/Hz" } else { "V²/Hz" }.into()
            ))
        );
        let summary = summary.unwrap();
        assert_eq!(summary.total_rms.is_none(), timing);
        assert_eq!(
            measurements.iter().any(|m| m.name == "timing_jitter_rms_s"),
            timing
        );
        assert_eq!(summary.input_quantity.is_some(), input);
        let conversion = summary.conversion.unwrap();
        conversion.validate(summary.band).unwrap();
        assert_eq!(conversion.sampling.as_ref().unwrap().request, sampling);
        if !input {
            assert!(output_noise.iter().all(|value| *value == 0.0));
        }
    }
}

/// An oscillator's studio run publishes its output noise under the name and
/// unit a driven run gives it, beside its phase noise, and at every offset the
/// two differ by the output's carrier power `A^2 / 2`.
#[cfg(test)]
#[test]
fn an_oscillator_pnoise_publishes_its_output_noise_beside_its_phase_noise() {
    use crate::periodic::{PnoiseReference, PnoiseRunConfig};
    use rspice_core::NoAbort;
    use svc_runner::test_entry::{ctx, parse};
    let netlist = parse(
        "LC output noise\nl1 osc 0 1u\nc1 osc 0 1u\n\
         b1 osc 0 i=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)\n\
         i1 0 osc pulse(0 1 10u 10n 10n 1u 1)\n.options rshunt=1k temp=127\n.end\n",
    );
    let config = PnoiseRunConfig {
        noise_ref: PnoiseReference::Phase,
        output_node: "osc".into(),
        start_freq: 1e3,
        stop_freq: 1e5,
        points_per_unit: 1,
        noise_summary: false,
        ..Default::default()
    };
    let pss = ctx(&NoAbort)
        .periodic_engine(&netlist, config.pss_tolerance, "fixture")
        .unwrap()
        .run_pss_operating_point_with_abort(
            &netlist,
            rspice_core::analysis::PssConfig::autonomous()
                .with_period_guess(6.3e-6)
                .with_tstab_periods(30)
                .with_tolerance(1e-6)
                .with_max_iterations(60),
            &NoAbort,
        )
        .unwrap();
    let data = svc_runner::run_pnoise_analysis_on_materialized_with_context(
        &netlist,
        &config,
        svc_runner::PeriodicCarrierState::Shooting(&pss),
        ctx(&NoAbort),
    )
    .unwrap();
    let mut retained = crate::result_conversion::convert(
        pnoise_result(data, &NoAbort).unwrap(),
        rspice_results::analysis_type::AnalysisType::Pnoise,
        "PNOISE",
        || 0.0,
    );
    let orbit = &pss.analysis().result;
    crate::result_conversion::retain_periodic_noise_metadata(
        &mut retained,
        Some(&config),
        Some(orbit.frequency),
    );
    let trace = |name: &str| {
        let [wave] = retained
            .waveforms
            .iter()
            .filter(|wave| wave.name == name)
            .collect::<Vec<_>>()[..]
        else {
            panic!("one {name} trace");
        };
        (wave.unit.clone(), wave.y.read_whole().unwrap().to_vec())
    };
    let (output_unit, output) = trace("onoise");
    let (phase_unit, phase) = trace("phase_noise");
    assert_eq!(output_unit.as_deref(), Some("V²/Hz"));
    assert_eq!(phase_unit.as_deref(), Some("dBc/Hz"));
    let node = orbit
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("osc"))
        .unwrap();
    let amplitude = orbit.harmonics(node + 1, 1)[1].magnitude;
    let carrier_power = 0.5 * amplitude * amplitude;
    assert_eq!(output.len(), 3);
    for (density, level) in output.iter().zip(&phase) {
        let ratio = density / 10.0_f64.powf(level / 10.0);
        assert!(
            (ratio / carrier_power - 1.0).abs() < 1e-9,
            "onoise / L is {ratio} V², the carrier power is {carrier_power} V²"
        );
    }
}

#[cfg(test)]
#[test]
fn pnoise_phase_contributor_shares_are_measurements_not_density_curves() {
    let data = svc_runner::PnoiseData {
        input_quantity: None,
        conversion: None,
        frequencies: vec![1e3, 1e4],
        output_noise: vec![1e-8, 1e-10],
        phase_noise: Some(vec![-80.0, -100.0]),
        input_noise: None,
        contributors: vec![("R1".into(), 80.0), ("M1".into(), 20.0)],
        contributor_spectra: Vec::new(),
        output_rms: None,
        input_rms: None,
        phase_rms_rad: Some(0.01),
        timing_jitter_rms_s: Some(1e-9),
    };
    let SimulationResult::Noise {
        output_unit,
        contributors,
        measurements,
        output_noise,
        phase_noise,
        summary,
        ..
    } = pnoise_result(data, &rspice_core::abort_signal::NoAbort).unwrap()
    else {
        panic!("noise");
    };
    assert!(contributors.is_empty());
    assert_eq!(
        output_unit.as_ref().and_then(|unit| unit.symbol()),
        Some("V²/Hz")
    );
    assert!(summary.is_none());
    assert_eq!(output_noise, vec![1e-8, 1e-10]);
    assert_eq!(phase_noise, Some(vec![-80.0, -100.0]));
    for (name, value) in [
        ("noise_share_percent(R1)", 80.0),
        ("noise_share_percent(M1)", 20.0),
        ("phase_error_rms_rad", 0.01),
        ("timing_jitter_rms_s", 1e-9),
    ] {
        assert_eq!(
            measurements
                .iter()
                .find(|measurement| measurement.name == name)
                .unwrap()
                .value,
            Some(value)
        );
    }
    for (name, target, expected) in [
        ("noise_share_percent(R1)", "ratio", 0.8),
        ("phase_error_rms_rad", "deg", 0.01_f64.to_degrees()),
        ("timing_jitter_rms_s", "ns", 1.0),
    ] {
        let value = measurements
            .iter()
            .find(|measurement| measurement.name == name)
            .unwrap()
            .value_in_unit(target)
            .unwrap()
            .unwrap();
        assert!((value - expected).abs() < 1e-12);
    }
}

/// The loop gain around the harmonic-balance steady state the plan bound the
/// request to, reported as every loop gain is.
fn run_hbstb(
    netlist: &str,
    mut config: rspice_core::analysis::stb::StbConfig,
    dependencies: &ResolvedExecutionDependencies,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    config.carrier = rspice_core::netlist::StbCarrier::HarmonicBalance;
    let hb_state = dependencies.hb_state().map_err(|error| {
        SimulationError::InvalidConfig(format!(
            "HBSTB harmonic-balance dependency is unavailable: {error}"
        ))
    })?;
    let data = super::run_abort_aware_service(abort, || {
        let circuit = materialize_periodic_consumer(
            hb_state.environment(),
            netlist,
            context.source_path,
            dependencies,
            context.limits,
            abort,
        )?;
        svc_runner::run_stb_analysis_from_hb_on_materialized(
            &circuit,
            config,
            hb_state.operating_point(),
            context,
        )
    })?;
    super::ensure_not_aborted(abort)?;
    Ok(SimulationResult::Stb {
        measurements: stb_margin_measurements(&data.margins),
        response: std::sync::Arc::new(data),
    })
}

fn run_stb(
    netlist: &str,
    config: rspice_core::analysis::stb::StbConfig,
    bias: svc_runner::Bias<'_>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<(SimulationResult, Option<f64>), SimulationError> {
    let abort = context.abort;
    let (data, state_time) = super::run_abort_aware_service(abort, || {
        svc_runner::run_stb_analysis_with_bias(netlist, config, bias, context)
    })?;

    super::ensure_not_aborted(abort)?;
    let result = SimulationResult::Stb {
        measurements: stb_margin_measurements(&data.margins),
        response: std::sync::Arc::new(data),
    };
    Ok((result, state_time))
}

/// The margins the loop-gain extraction produced, as measurements.
///
/// Stability analysis exists to answer "how much margin", so the margins are
/// reported as named scalars a specification can be written against — not
/// left inside a waveform for the reader to eyeball. A margin the extraction
/// could not locate is reported as a failed measurement rather than as a
/// number, because "no crossover was found" and "the margin is zero" are
/// different answers.
fn stb_margin_measurements(
    margins: &rspice_core::analysis::stb::StabilityMargins,
) -> Vec<rspice_core::MeasureResult> {
    fn scalar(name: &str, value: Option<f64>, symbol: &str) -> rspice_core::MeasureResult {
        if let Some(value) = value.filter(|value| value.is_finite()) {
            frequency_measurement(name, value, symbol)
        } else {
            let mut result = rspice_core::MeasureResult::failed(
                name,
                "the loop gain has no such point in the swept band",
            );
            result.units = Some(frequency_measurement_units(symbol));
            result
        }
    }

    vec![
        scalar(
            "stb_gain_margin_db",
            margins.gain_margin.map(|m| m.value),
            "dB",
        ),
        scalar(
            "stb_gain_margin_freq",
            margins.gain_margin.map(|m| m.frequency),
            "Hz",
        ),
        scalar(
            "stb_phase_margin_deg",
            margins.phase_margin.map(|m| m.value),
            "deg",
        ),
        scalar(
            "stb_phase_margin_freq",
            margins.phase_margin.map(|m| m.frequency),
            "Hz",
        ),
        match margins.dc_gain_db() {
            Some(value) if value.is_finite() => scalar("stb_dc_loop_gain_db", Some(value), "dB"),
            value => {
                let mut result = rspice_core::MeasureResult::failed(
                    "stb_dc_loop_gain_db",
                    if value == Some(f64::NEG_INFINITY) {
                        "DC loop gain is zero; its magnitude in dB is negative infinity"
                    } else {
                        "DC loop gain was not measured"
                    },
                );
                result.units = Some(frequency_measurement_units("dB"));
                result
            }
        },
        scalar(
            "stb_unity_gain_bandwidth",
            margins.unity_gain_bandwidth(),
            "Hz",
        ),
        frequency_measurement("stb_crossovers", margins.num_crossovers as f64, "count"),
        frequency_measurement(
            "stb_multiple_unity_gain_crossovers",
            if margins.num_crossovers > 1 { 1.0 } else { 0.0 },
            "1",
        ),
    ]
}

fn stb_sweep_type(sweep: FrequencySweep) -> rspice_core::analysis::stb::StbSweepType {
    match sweep {
        FrequencySweep::Decade => rspice_core::analysis::stb::StbSweepType::Decade,
        FrequencySweep::Octave => rspice_core::analysis::stb::StbSweepType::Octave,
        FrequencySweep::Linear => rspice_core::analysis::stb::StbSweepType::Linear,
    }
}

fn run_pstb(
    netlist: &str,
    options: SpecExecutionOptions,
    dependencies: &ResolvedExecutionDependencies,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let source_path = context.source_path;
    let abort = context.abort;
    let pstb_cfg = required_execution_option(
        options.pstb,
        "PSTB analysis requires explicit PSTB execution options",
        abort,
    )?;
    let periodic_state = dependencies.periodic_state().map_err(|error| {
        SimulationError::InvalidConfig(format!("PSTB periodic dependency is unavailable: {error}"))
    })?;
    periodic_state
        .validate_consumer_basis(
            "PSTB",
            pstb_cfg.pss_fundamental_freq,
            pstb_cfg.pss_num_harmonics,
            pstb_cfg.pss_tolerance,
            false,
        )
        .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
    let data = super::run_abort_aware_service(abort, || {
        let circuit = materialize_periodic_consumer(
            periodic_state.environment(),
            netlist,
            source_path,
            dependencies,
            context.limits,
            abort,
        )?;
        svc_runner::run_pstb_analysis_on_materialized_with_context(
            &circuit,
            &pstb_cfg,
            Some(periodic_state.operating_point()),
            context,
        )
    })?;

    project_pstb(data, abort)
}

fn project_pstb(
    data: svc_runner::PstbData,
    abort: &dyn AbortSignal,
) -> Result<SimulationResult, SimulationError> {
    let mut waveforms = HashMap::new();
    super::ensure_not_aborted(abort)?;
    insert_scalar_waveform(
        &mut waveforms,
        "Floquet |lambda|".to_string(),
        data.mode_indices.clone(),
        data.multiplier_magnitude,
        "",
    );
    insert_scalar_waveform(
        &mut waveforms,
        "Floquet Phase (deg)".to_string(),
        data.mode_indices.clone(),
        data.multiplier_phase_deg,
        "deg",
    );
    insert_scalar_waveform(
        &mut waveforms,
        "Stability Margin (dB)".to_string(),
        data.mode_indices.clone(),
        data.stability_margin_db,
        "dB",
    );
    insert_scalar_waveform(
        &mut waveforms,
        "Mode Damping (1/s)".to_string(),
        data.mode_indices.clone(),
        data.mode_damping,
        "1/s",
    );
    insert_scalar_waveform(
        &mut waveforms,
        "Mode Frequency (Hz)".to_string(),
        data.mode_indices.clone(),
        data.mode_frequency_hz,
        "Hz",
    );
    insert_scalar_waveform(
        &mut waveforms,
        "Probe Mode Participation".to_string(),
        data.mode_indices.clone(),
        data.probe_mode_participation,
        "",
    );

    let modes = data
        .modes
        .into_iter()
        .map(|mode| PstbFloquetMode {
            multiplier: mode.multiplier,
            exponent: mode.exponent,
            probe_participation: mode.probe_participation,
            is_unstable: mode.is_unstable,
            is_trivial: mode.is_trivial,
            subharmonic_order: mode.subharmonic_order,
        })
        .collect();

    Ok(SimulationResult::Pstb {
        period: data.period,
        fundamental_frequency: data.fundamental_frequency,
        modes,
        floquet_evidence: data.floquet_evidence,
        orbit_kind: data.orbit_kind,
        stability_threshold: data.stability_threshold,
        probe_instance: data.probe_instance,
        detect_subharmonics: data.detect_subharmonics,
        trivial_multiplier_index: data.trivial_multiplier_index,
        stability_verdict: data.stability_verdict,
        stability_classification: data.stability_classification,
        min_stability_margin_db: data.min_stability_margin_db,
        max_multiplier_magnitude: data.max_multiplier_magnitude,
        num_unstable: data.num_unstable,
        subharmonics: data.subharmonics,
        converged: data.converged,
        iterations: data.iterations,
        mode_indices: data.mode_indices,
        waveforms,
    })
}

fn pac_traces_to_complex_waveforms(
    expected_frequencies: &[f64],
    traces: impl IntoIterator<Item = (String, &'static str, Vec<num_complex::Complex64>)>,
    abort: &dyn AbortSignal,
) -> Result<HashMap<String, SampledWaveform>, SimulationError> {
    if expected_frequencies.is_empty()
        || expected_frequencies
            .iter()
            .any(|frequency| !frequency.is_finite() || *frequency <= 0.0)
        || expected_frequencies
            .windows(2)
            .any(|pair| pair[1] <= pair[0])
    {
        return Err(SimulationError::SolverError(
            "periodic frequency result has an invalid shared frequency grid".to_owned(),
        ));
    }
    let mut waveforms = HashMap::new();
    for (trace_index, (name, unit, values)) in traces.into_iter().enumerate() {
        super::ensure_not_aborted(abort)?;
        if name.trim().is_empty() || unit.is_empty() || values.len() != expected_frequencies.len() {
            return Err(SimulationError::SolverError(format!(
                "PAC trace {} has an invalid identity, unit, or sample count",
                trace_index + 1
            )));
        }
        let mut frequencies = Vec::new();
        let mut real = Vec::new();
        let mut imaginary = Vec::new();
        frequencies
            .try_reserve_exact(values.len())
            .map_err(|error| {
                SimulationError::SolverError(format!(
                    "PAC trace '{name}' frequency allocation failed: {error}"
                ))
            })?;
        real.try_reserve_exact(values.len()).map_err(|error| {
            SimulationError::SolverError(format!(
                "PAC trace '{name}' real-component allocation failed: {error}"
            ))
        })?;
        imaginary.try_reserve_exact(values.len()).map_err(|error| {
            SimulationError::SolverError(format!(
                "PAC trace '{name}' imaginary-component allocation failed: {error}"
            ))
        })?;
        for (point_index, value) in values.into_iter().enumerate() {
            super::ensure_not_aborted(abort)?;
            if !value.re.is_finite() || !value.im.is_finite() {
                return Err(SimulationError::SolverError(format!(
                    "PAC trace '{}' contains a non-finite complex value at point {}",
                    name,
                    point_index + 1
                )));
            }
            frequencies.push(expected_frequencies[point_index]);
            real.push(value.re);
            imaginary.push(value.im);
        }
        let waveform = SampledWaveform {
            name: name.clone(),
            x_values: frequencies.into(),
            y_values: real.into(),
            y_unit: unit.to_owned(),
            is_complex: true,
            y_imag: Some(imaginary),
        };
        if waveforms.insert(name, waveform).is_some() {
            return Err(SimulationError::SolverError(
                "PAC result contains duplicate trace names".to_owned(),
            ));
        }
    }
    if waveforms.is_empty() {
        return Err(SimulationError::SolverError(
            "PAC result contains no solved traces".to_owned(),
        ));
    }
    Ok(waveforms)
}

#[cfg(test)]
mod pac_trace_tests {
    use super::*;
    use num_complex::Complex64;
    use rspice_core::abort_signal::NoAbort;

    #[test]
    fn exact_pac_components_and_current_unit_reach_waveform_transport() {
        let real = f64::from_bits(1);
        let imag = -f64::from_bits(2);
        let waveforms = pac_traces_to_complex_waveforms(
            &[1.0e3],
            [(
                "I(V1)[sb=+0]".to_owned(),
                "A",
                vec![Complex64::new(real, imag)],
            )],
            &NoAbort,
        )
        .expect("exact current trace converts");
        let current = &waveforms["I(V1)[sb=+0]"];
        assert_eq!(current.y_unit, "A");
        assert!(current.is_complex);
        assert_eq!(
            current.y_values.in_memory().unwrap()[0].to_bits(),
            real.to_bits()
        );
        assert_eq!(
            current.y_imag.as_ref().expect("imaginary data retained")[0].to_bits(),
            imag.to_bits()
        );
    }

    #[test]
    fn malformed_pac_trace_fails_closed() {
        let nonfinite = pac_traces_to_complex_waveforms(
            &[1.0e3],
            [(
                "I(V1)[sb=+0]".to_owned(),
                "A",
                vec![Complex64::new(f64::NAN, 0.0)],
            )],
            &NoAbort,
        );
        assert!(matches!(nonfinite, Err(SimulationError::SolverError(_))));

        let duplicate = pac_traces_to_complex_waveforms(
            &[1.0e3],
            [
                (
                    "I(V1)[sb=+0]".to_owned(),
                    "A",
                    vec![Complex64::new(1.0, 0.0)],
                ),
                (
                    "I(V1)[sb=+0]".to_owned(),
                    "A",
                    vec![Complex64::new(2.0, 0.0)],
                ),
            ],
            &NoAbort,
        );
        assert!(matches!(duplicate, Err(SimulationError::SolverError(_))));
    }
}

fn insert_group_delay(
    waveforms: &mut HashMap<String, SampledWaveform>,
    group_delay: Option<Vec<(f64, f64)>>,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    if let Some(gd) = group_delay {
        let mut frequencies = Vec::with_capacity(gd.len());
        let mut delays = Vec::with_capacity(gd.len());
        for (frequency, delay) in gd {
            super::ensure_not_aborted(abort)?;
            frequencies.push(frequency);
            delays.push(delay);
        }
        insert_scalar_waveform(
            waveforms,
            "group_delay".to_string(),
            frequencies,
            delays,
            "s",
        );
    }
    Ok(())
}

#[cfg(test)]
mod pxf_group_delay_tests {
    use super::*;
    use crate::runner::worker_contract::WorkerSimulationResult;
    use num_complex::Complex64;
    use rspice_core::analysis::pxf::{PxfResult, TransferPoint};

    #[test]
    fn pxf_group_delay_reaches_the_waveform_as_gaps_between_valid_intervals() {
        let mut result = PxfResult::new(1000.0, 0, 0);
        for (index, transfer) in [
            Complex64::new(1.0, 0.0),
            Complex64::new(0.0, -1.0),
            Complex64::new(0.0, 0.0),
            Complex64::new(1.0, 0.0),
            Complex64::new(0.0, -1.0),
        ]
        .into_iter()
        .enumerate()
        {
            let offset = (index + 1) as f64;
            result.add_point(TransferPoint {
                freq_in: offset,
                freq_out: offset,
                transfer,
                sideband_in: 0,
                sideband_out: 0,
            });
        }
        let projected = project_pxf(
            svc_runner::PxfData {
                offset_frequencies: result.points.iter().map(|point| point.freq_in).collect(),
                output_frequencies: result.points.iter().map(|point| point.freq_out).collect(),
                transfer: result.points.iter().map(|point| point.transfer).collect(),
                group_delay: Some(result.group_delay_curve()),
                input_sideband: 0,
                output_sideband: 0,
                output_label: "V(out)".into(),
            },
            &rspice_core::abort_signal::NoAbort,
        )
        .unwrap();
        let worker = WorkerSimulationResult::try_from(projected).unwrap();
        let received: SimulationResult = worker.into();
        let SimulationResult::Ac { waveforms, .. } = &received else {
            panic!("expected frequency result")
        };
        let delay = &waveforms["group_delay"];
        assert_eq!(delay.x_values, vec![1.5, 2.5, 3.5, 4.5]);
        assert_eq!(delay.y_unit, "s");
        assert_eq!(delay.y_values.in_memory().unwrap()[0], 0.25);
        assert!(delay.y_values.in_memory().unwrap()[1].is_nan());
        assert!(delay.y_values.in_memory().unwrap()[2].is_nan());
        assert_eq!(delay.y_values.in_memory().unwrap()[3], 0.25);
        let retained = crate::result_conversion::convert(
            received,
            rspice_results::analysis_type::AnalysisType::Pxf,
            "PXF group-delay gaps",
            || 0.0,
        );
        assert_eq!(retained.validate_retained_evidence(), Ok(()));
        // The exception is evidence-based: neither arbitrary solver gaps nor
        // invented delay samples may become valid by using the reserved name.
        for index in [0, 1] {
            let mut altered = retained.clone();
            let delay = altered
                .waveforms
                .iter_mut()
                .find(|wave| wave.name == "group_delay")
                .unwrap();
            delay.y.make_mut()[index] = if index == 0 { f64::NAN } else { 0.0 };
            assert!(altered.validate_retained_evidence().is_err());
        }
        let mut wrong_domain = retained.clone();
        wrong_domain.analysis_type = rspice_results::analysis_type::AnalysisType::Ac;
        assert!(wrong_domain.validate_retained_evidence().is_err());
        let mut missing_source = retained;
        missing_source
            .waveforms
            .retain(|wave| wave.complex.is_none());
        assert!(missing_source.validate_retained_evidence().is_err());
    }
}

fn complex_waveform(
    name: String,
    frequencies: &[f64],
    values: impl ExactSizeIterator<Item = num_complex::Complex64>,
    abort: &dyn AbortSignal,
) -> Result<SampledWaveform, SimulationError> {
    let mut real = Vec::with_capacity(values.len());
    let mut imaginary = Vec::with_capacity(values.len());
    for value in values {
        super::ensure_not_aborted(abort)?;
        real.push(value.re);
        imaginary.push(value.im);
    }
    Ok(SampledWaveform::new_complex(
        name,
        frequencies.to_vec(),
        real,
        imaginary,
    ))
}

fn required_execution_option<T>(
    option: Option<T>,
    message: &str,
    abort: &dyn AbortSignal,
) -> Result<T, SimulationError> {
    super::ensure_not_aborted(abort)?;
    let option = option.ok_or_else(|| SimulationError::InvalidConfig(message.to_string()));
    super::ensure_not_aborted(abort)?;
    option
}

#[cfg(test)]
mod transfer_function_tests {
    use super::*;
    use crate::results::{TransferFunctionQuantity, TransferFunctionScalar};
    use rspice_core::abort_signal::{ImmediateAbort, NoAbort};
    use rspice_simulation_contract::analysis_spec::TfAccuracy;
    use rspice_simulation_contract::analysis_spec::TfNormalization;

    const DIVIDER: &str = "\
structured TF runner
VIN in 0 1
R1 in out 1k
R2 out 0 1k
.end
";

    fn tf_spec() -> AnalysisSpec {
        AnalysisSpec::Tf {
            sweep: None,
            input_source: "VIN".to_owned(),
            output_expression: "V(out)".to_owned(),
            transfer_gain: true,
            input_resistance: true,
            output_resistance: true,
            normalization: TfNormalization::None,
            accuracy: TfAccuracy::Balanced,
        }
    }

    fn assert_finite_scalar_close(
        scalar: Option<TransferFunctionScalar>,
        expected: f64,
        label: &str,
    ) {
        let Some(TransferFunctionScalar::Finite(actual)) = scalar else {
            panic!("{label} must be a retained finite scalar, got {scalar:?}")
        };
        let tolerance = 1.0e-9 * expected.abs().max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: expected {expected:.16e}, got {actual:.16e}"
        );
    }

    #[test]
    fn structured_tf_spec_returns_exact_typed_scalars() {
        let result = run_frequency_spec(
            tf_spec(),
            SpecExecutionOptions::default(),
            DIVIDER,
            &ResolvedExecutionDependencies::default(),
            svc_runner::ServiceContext::with_defaults(None, &NoAbort),
        )
        .expect("TF runner succeeds");

        let SimulationResult::TransferFunction {
            input_source,
            output_expression,
            input_quantity,
            output_quantity,
            input_unit,
            output_unit,
            normalization,
            accuracy,
            gain,
            input_resistance,
            output_resistance,
            nominal_input,
            nominal_output,
        } = result
        else {
            panic!("expected transfer-function result")
        };
        assert_eq!(input_source, "VIN");
        assert_eq!(output_expression, "V(out)");
        assert_eq!(input_quantity, TransferFunctionQuantity::Voltage);
        assert_eq!(output_quantity, TransferFunctionQuantity::Voltage);
        assert_eq!(input_unit, "V");
        assert_eq!(output_unit, "V");
        assert_eq!(normalization, TfNormalization::None);
        assert_eq!(accuracy, TfAccuracy::Balanced);
        assert_finite_scalar_close(gain, 0.5, "gain");
        assert_finite_scalar_close(input_resistance, 2_000.0, "input resistance");
        assert_finite_scalar_close(output_resistance, 500.0, "output resistance");
        assert_eq!(nominal_input, None);
        assert_eq!(nominal_output, None);
    }

    #[test]
    fn structured_tf_spec_preserves_typed_cancellation() {
        let result = run_frequency_spec(
            tf_spec(),
            SpecExecutionOptions::default(),
            "not a netlist",
            &ResolvedExecutionDependencies::default(),
            svc_runner::ServiceContext::with_defaults(None, &ImmediateAbort),
        );

        assert!(matches!(result, Err(SimulationError::Aborted)));
    }

    #[test]
    fn scalar_conversion_is_json_safe_for_infinite_resistance() {
        assert_eq!(
            transfer_scalar(f64::INFINITY, "input resistance").unwrap(),
            TransferFunctionScalar::PositiveInfinity
        );
        assert_eq!(
            transfer_scalar(f64::NEG_INFINITY, "output resistance").unwrap(),
            TransferFunctionScalar::NegativeInfinity
        );
        assert!(transfer_scalar(f64::NAN, "input resistance").is_err());
    }
}

#[test]
fn stability_margin_units_survive_execution_and_retention() {
    use crate::runner::worker_contract::WorkerSimulationResult;
    let result = run_stb(
        "Margin units\nE1 EO 0 CTRL 0 -1000\nVPROBE EO X 0\nR1 X CTRL 1k\nC1 CTRL 0 159.154943091895n\n.end\n",
        rspice_core::analysis::stb::StbConfig::new()
            .with_sweep(1e5, 1e7, 10)
            .with_sweep_type(stb_sweep_type(FrequencySweep::Decade))
            .with_probe("VPROBE")
            .with_nyquist(true),
        svc_runner::Bias::OperatingPoint,
        svc_runner::ServiceContext::with_defaults(None, &rspice_core::NoAbort),
    )
    .unwrap()
    .0;
    let SimulationResult::Stb {
        measurements,
        response,
        ..
    } = &result
    else {
        panic!("STB frequency result");
    };
    let dc_gain = measurements
        .iter()
        .find(|m| m.name == "stb_dc_loop_gain_db")
        .unwrap();
    assert!((dc_gain.value_in_unit("dB").unwrap().unwrap() - 60.0).abs() < 1e-10);
    let phase = measurements
        .iter()
        .find(|m| m.name == "stb_phase_margin_deg")
        .unwrap();
    let degrees = phase.value.unwrap();
    assert!(degrees > 90.0 && degrees < 100.0);
    assert!((phase.value_in_unit("rad").unwrap().unwrap() - degrees.to_radians()).abs() < 1e-12);
    let bandwidth = measurements
        .iter()
        .find(|m| m.name == "stb_unity_gain_bandwidth")
        .unwrap();
    assert!(
        (bandwidth.value_in_unit("kHz").unwrap().unwrap() - bandwidth.value.unwrap() / 1000.0)
            .abs()
            < 1e-9
    );
    assert!(bandwidth.value_in_unit("V").is_err());
    let gain_margin = measurements
        .iter()
        .find(|m| m.name == "stb_gain_margin_db")
        .unwrap();
    assert!(
        !gain_margin.passed,
        "a single pole never reaches -180 degrees"
    );
    assert_eq!(gain_margin.value_in_unit("dB").unwrap(), None);
    assert_eq!(
        gain_margin.units.as_ref().unwrap().value.symbol(),
        Some("dB")
    );
    assert_eq!(
        SimulationResult::stb_waveforms(response).unwrap()
            [crate::results::STB_NYQUIST_CONTOUR_WAVEFORM]
            .y_unit,
        "1"
    );
    let worker = WorkerSimulationResult::try_from(result).unwrap();
    let received: WorkerSimulationResult =
        serde_json::from_str(&serde_json::to_string(&worker).unwrap()).unwrap();
    let retained = crate::result_conversion::convert(
        received.into(),
        rspice_results::analysis_type::AnalysisType::Stb,
        "STB margins",
        || 0.0,
    );
    let phase = retained.scalar_evidence("stb_phase_margin_deg");
    assert!((phase[0].value_in_unit("rad").unwrap().unwrap() - degrees.to_radians()).abs() < 1e-12);
    assert_eq!(retained.validate_retained_evidence(), Ok(()));
}

#[test]
fn stability_dc_measurements_preserve_zero_and_absent_evidence() {
    for (dc_loop_gain, reason) in [
        (None, "not measured"),
        (
            Some(rspice_core::Complex64::new(0.0, 0.0)),
            "negative infinity",
        ),
    ] {
        let margins = rspice_core::analysis::stb::StabilityMargins {
            dc_loop_gain,
            ..Default::default()
        };
        let measurements = stb_margin_measurements(&margins);
        let gain = measurements
            .iter()
            .find(|value| value.name == "stb_dc_loop_gain_db")
            .unwrap();
        assert_eq!(gain.value, None);
        assert!(gain.error.as_ref().unwrap().contains(reason));
        assert_eq!(gain.units.as_ref().unwrap().value.symbol(), Some("dB"));
    }
}

#[test]
fn stability_missing_margins_retain_availability_and_units() {
    use crate::runner::worker_contract::WorkerSimulationResult;
    let result = run_stb(
        "Truncated loop\nE1 EO 0 CTRL 0 -1000\nVP EO X 0\nR1 X CTRL 1k\nC1 CTRL 0 159.154943091895n\n.end\n",
        rspice_core::analysis::stb::StbConfig::new()
            .with_sweep(10.0, 1000.0, 1)
            .with_sweep_type(stb_sweep_type(FrequencySweep::Linear))
            .with_probe("VP"),
        svc_runner::Bias::OperatingPoint,
        svc_runner::ServiceContext::with_defaults(None, &rspice_core::NoAbort),
    ).unwrap().0;
    let worker = WorkerSimulationResult::try_from(result).unwrap();
    let received: WorkerSimulationResult =
        serde_json::from_str(&serde_json::to_string(&worker).unwrap()).unwrap();
    let retained = crate::result_conversion::convert(
        received.into(),
        rspice_results::analysis_type::AnalysisType::Stb,
        "Truncated loop",
        || 0.0,
    );
    for (name, unit) in [
        ("stb_gain_margin_db", "dB"),
        ("stb_gain_margin_freq", "Hz"),
        ("stb_phase_margin_deg", "deg"),
        ("stb_phase_margin_freq", "Hz"),
        ("stb_unity_gain_bandwidth", "Hz"),
    ] {
        let scalars = retained.scalar_evidence(name);
        assert_eq!(scalars.len(), 1, "{name}");
        assert_eq!(scalars[0].value_in_unit(unit).unwrap(), None, "{name}");
    }
    assert_eq!(retained.validate_retained_evidence(), Ok(()));
}
