//! Routing an analysis specification to its runner.
//!
//! Dispatches a validated [`AnalysisSpec`] to the service that executes it,
//! and wraps every call so an abort signal is observed between stages rather
//! than only at the end of a long run.

use std::path::Path;

use rspice_core::abort_signal::AbortSignal;

use crate::engine_services as svc_runner;

use super::super::engine_bridge::EngineBridge;
use super::AnalysisExecutionEnvironment;
use crate::error::SimulationError;
use crate::execution_artifact::ResolvedExecutionDependencies;
use crate::execution_options::SpecExecutionOptions;
use crate::results::{SampledWaveform, SimulationResult};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;

type CheckpointObserver<'a> = dyn Fn(&[u8]) -> Result<(), SimulationError> + Sync + 'a;

mod config;
pub(crate) use config::analysis_config_from_spec;
mod device;
mod frequency;
mod periodic;
pub(crate) use periodic::hb_run_config;
mod recorded_fft;
mod sweeps;

/// The temperature the runner writes into a task's deck before parsing it,
/// so that `TEMP`, temperature-dependent parameters and `.if` selection see
/// it, or `None` where it parses the deck as it stands.
///
/// An analysis the runner evaluates through a configuration, the one the
/// task carries or the one its specification lowers to, is written at
/// [`run_temperature`](crate::engine_bridge::run_temperature). A Monte Carlo
/// study writes the temperature its environment resolves to into every
/// trial's deck. Every other analysis reads the deck its preparation
/// composed, which states its point's temperature itself.
pub(crate) fn spliced_run_temperature(
    task: &crate::preparation::QueuedAnalysis,
    environment: Option<&AnalysisExecutionEnvironment>,
) -> Option<f64> {
    if let Some(config) = &task.config {
        return crate::engine_bridge::run_temperature(config, environment);
    }
    if let Some(config) = config::analysis_config_from_spec(&task.spec) {
        return crate::engine_bridge::run_temperature(&config, environment);
    }
    match &task.spec {
        AnalysisSpec::MonteCarlo { .. } => environment.map(|point| point.temperature_celsius),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn run_spec_request(
    bridge: &EngineBridge,
    spec: AnalysisSpec,
    options: SpecExecutionOptions,
    netlist: &str,
    source_path: Option<&Path>,
    dependencies: &ResolvedExecutionDependencies,
    abort_flag: &dyn AbortSignal,
) -> Result<SimulationResult, SimulationError> {
    run_spec_request_in_context(
        bridge,
        spec,
        options,
        SpecExecutionContext {
            netlist,
            source_path,
            dependencies,
            environment: None,
            abort_flag,
            transient_checkpoint_observer: None,
        },
    )
}

pub(super) struct SpecExecutionContext<'a> {
    pub netlist: &'a str,
    pub source_path: Option<&'a Path>,
    pub dependencies: &'a ResolvedExecutionDependencies,
    pub environment: Option<AnalysisExecutionEnvironment>,
    pub abort_flag: &'a dyn AbortSignal,
    pub transient_checkpoint_observer: Option<&'a CheckpointObserver<'a>>,
}

pub(super) fn run_spec_request_in_context(
    bridge: &EngineBridge,
    spec: AnalysisSpec,
    options: SpecExecutionOptions,
    context: SpecExecutionContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let SpecExecutionContext {
        netlist,
        source_path,
        dependencies,
        environment,
        abort_flag,
        transient_checkpoint_observer,
    } = context;
    ensure_not_aborted(abort_flag)?;
    // A small-signal card around a checkpoint's state carries the image it
    // reads, and no schedule, as its transient checkpoint request.
    let state_checkpoint = options.tran_checkpoint.as_ref().filter(|request| {
        svc_runner::StateCard::of_spec(&spec).is_some() && request.times.is_empty()
    });
    if options.tran_checkpoint.is_some()
        && state_checkpoint.is_none()
        && !matches!(
            spec,
            AnalysisSpec::Transient { .. } | AnalysisSpec::TransientNoise { .. }
        )
    {
        return Err(SimulationError::InvalidConfig(
            "Transient checkpoint requires a transient request".into(),
        ));
    }
    let validation = spec.validate();
    ensure_not_aborted(abort_flag)?;
    validation.map_err(SimulationError::InvalidConfig)?;
    dependencies
        .validate_for_spec(&spec, &options)
        .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?;
    if options.member.is_some()
        && (!matches!(
            spec,
            AnalysisSpec::Transient { .. }
                | AnalysisSpec::DcSweep { .. }
                | AnalysisSpec::Ac { .. }
                | AnalysisSpec::Noise { .. }
        ) || options.tran_checkpoint.is_some()
            || options.resume_at.is_some())
    {
        return Err(SimulationError::InvalidConfig(
            "A Monte Carlo trial or .STEP point is solved as an ordinary transient, DC sweep, AC or noise analysis, with no checkpoint request".into(),
        ));
    }
    if options.resume_at.is_some()
        && (!matches!(spec, AnalysisSpec::Transient { .. }) || options.tran_checkpoint.is_some())
    {
        return Err(SimulationError::InvalidConfig(
            "A resume from another task's checkpoint is an ordinary transient with no checkpoint request of its own".into(),
        ));
    }

    if let Some(config) = config::analysis_config_from_spec(&spec) {
        if let Some(time) = options.resume_at {
            let image = dependencies
                .transient_checkpoints()
                .map_err(|error| SimulationError::InvalidConfig(error.to_string()))?
                .image_at(time)
                .ok_or_else(|| {
                    SimulationError::InvalidConfig(format!(
                        "the transient this resume depends on captured no checkpoint at {time:e} s"
                    ))
                })?;
            let request = crate::transient_checkpoint::TransientCheckpointRequest {
                times: Vec::new(),
                resume: Some(
                    crate::transient_checkpoint::TransientCheckpointInput::from_bytes_with_limits(
                        image.to_vec(),
                        bridge.resource_limits(),
                        abort_flag,
                    )?,
                ),
            };
            let no_publication = |_bytes: &[u8]| Ok(());
            return bridge.run_with_transient_checkpoint(
                &config,
                netlist,
                source_path,
                environment,
                crate::transient_checkpoint::CheckpointExecution {
                    spec: &spec,
                    request: &request,
                    observer: &no_publication,
                },
                abort_flag,
            );
        }
        if let Some(member) = options.member {
            return bridge.run_family_member(
                &config,
                netlist,
                source_path,
                environment,
                member,
                abort_flag,
            );
        }
        if let Some(request) = state_checkpoint {
            let checkpoint = request.resume.as_ref().ok_or_else(|| {
                SimulationError::InvalidConfig(
                    "A small-signal card around a checkpoint's state carries no image".into(),
                )
            })?;
            return bridge.run_at_checkpoint_state(
                &config,
                netlist,
                source_path,
                environment,
                checkpoint,
                abort_flag,
            );
        }
        if let Some(request) = &options.tran_checkpoint {
            let no_publication = |_bytes: &[u8]| Ok(());
            let observer: &CheckpointObserver<'_> = match transient_checkpoint_observer {
                Some(observer) => observer,
                None if request.times.is_empty() => &no_publication,
                None => {
                    return Err(SimulationError::InvalidConfig(
                        "Transient checkpoint request has no snapshot destination".into(),
                    ));
                }
            };
            return bridge.run_with_transient_checkpoint(
                &config,
                netlist,
                source_path,
                environment,
                crate::transient_checkpoint::CheckpointExecution {
                    spec: &spec,
                    request,
                    observer,
                },
                abort_flag,
            );
        }
        return match environment {
            Some(environment) => bridge.run_with_abort_and_source_path_and_environment(
                &config,
                netlist,
                source_path,
                Some(environment),
                abort_flag,
            ),
            None => bridge.run_with_abort_and_source_path(
                &config,
                netlist,
                source_path,
                None,
                abort_flag,
            ),
        };
    }

    let service_context = svc_runner::ServiceContext {
        source_path,
        limits: bridge.resource_limits(),
        abort: abort_flag,
        hdl: Some(bridge.hdl_config()),
    };
    // A `.SP`, `.TF`, `.STB` or `.DISTO` card that names a transient state
    // runs around it, and its result is projected as at the operating point.
    if matches!(
        spec,
        AnalysisSpec::SParameter { .. }
            | AnalysisSpec::Tf { .. }
            | AnalysisSpec::Stb { .. }
            | AnalysisSpec::Disto { .. }
    ) && (state_checkpoint.is_some()
        || crate::execution::small_signal_state_keyword(netlist).is_some())
    {
        let checkpoint = state_checkpoint
            .map(|request| {
                request
                    .resume
                    .as_ref()
                    .ok_or_else(|| {
                        SimulationError::InvalidConfig(
                            "A small-signal card around a checkpoint's state carries no image"
                                .into(),
                        )
                    })?
                    .decode(bridge.resource_limits(), abort_flag)
            })
            .transpose()?;
        let bias = svc_runner::Bias::TransientState {
            checkpoint: checkpoint.as_ref(),
        };
        let (result, _state_time) = match spec {
            AnalysisSpec::Disto {
                start_freq,
                stop_freq,
                points_per_unit,
                sweep,
                f2_over_f1,
            } => periodic::run_disto(
                netlist,
                periodic::DistoRunRequest {
                    start_freq,
                    stop_freq,
                    points_per_unit,
                    sweep,
                    f2_over_f1,
                },
                bias,
                service_context,
            )?,
            spec => frequency::run_small_signal_spec(spec, netlist, bias, service_context)?,
        };
        return Ok(result);
    }
    match spec {
        AnalysisSpec::MonteCarlo { .. } | AnalysisSpec::Parametric => {
            sweeps::run_sweep_spec(spec, options, netlist, environment, service_context)
        }
        AnalysisSpec::Fft { request } => recorded_fft::run(&request, dependencies, service_context),
        AnalysisSpec::AcData {
            table_name,
            frequencies,
            table_options,
        } => bridge.run_ac_data_with_source_path(
            netlist,
            source_path,
            &table_name,
            frequencies,
            &table_options,
            abort_flag,
        ),
        AnalysisSpec::Optimization { .. }
        | AnalysisSpec::DcMismatch { .. }
        | AnalysisSpec::AcMismatch { .. } => {
            device::run_device_spec(spec, netlist, environment, service_context)
        }
        AnalysisSpec::Pss { .. }
        | AnalysisSpec::PssSpectrum { .. }
        | AnalysisSpec::HarmonicBalance { .. }
        | AnalysisSpec::Qpss { .. }
        | AnalysisSpec::Qpac { .. }
        | AnalysisSpec::Qpxf { .. }
        | AnalysisSpec::Qpnoise { .. }
        | AnalysisSpec::Qpsp { .. }
        | AnalysisSpec::Envelope { .. }
        | AnalysisSpec::Fourier { .. }
        | AnalysisSpec::Disto { .. }
        | AnalysisSpec::Hbsp { .. }
        | AnalysisSpec::Hbnoise { .. }
        | AnalysisSpec::Psp { .. } => {
            periodic::run_periodic_spec(spec, netlist, dependencies, service_context)
        }
        AnalysisSpec::SParameter { .. }
        | AnalysisSpec::Tf { .. }
        | AnalysisSpec::Pac
        | AnalysisSpec::Hbac
        | AnalysisSpec::Pxf
        | AnalysisSpec::Pnoise
        | AnalysisSpec::Stb { .. }
        | AnalysisSpec::Hbstb { .. }
        | AnalysisSpec::Pstb { .. } => {
            frequency::run_frequency_spec(spec, options, netlist, dependencies, service_context)
        }
        AnalysisSpec::LegacyDcOp
        | AnalysisSpec::DcOp { .. }
        | AnalysisSpec::DcSweep { .. }
        | AnalysisSpec::Transient { .. }
        | AnalysisSpec::TransientNoise { .. }
        | AnalysisSpec::Ac { .. }
        | AnalysisSpec::Noise { .. }
        | AnalysisSpec::PoleZero { .. }
        | AnalysisSpec::Sensitivity { .. } => Err(config_backed_spec_routing_error(&spec)),
    }
}

#[inline]
pub(super) fn ensure_not_aborted(abort: &dyn AbortSignal) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(())
    }
}

/// Record one real-valued trace under its own name.
fn insert_scalar_waveform(
    waveforms: &mut std::collections::HashMap<String, SampledWaveform>,
    name: String,
    x_values: Vec<f64>,
    y_values: Vec<f64>,
    y_unit: &str,
) {
    waveforms.insert(
        name.clone(),
        SampledWaveform {
            name,
            x_values: x_values.into(),
            y_values: y_values.into(),
            y_unit: y_unit.to_string(),
            is_complex: false,
            y_imag: None,
        },
    );
}

pub(super) use crate::error::run_abort_aware_service;

fn config_backed_spec_routing_error(spec: &AnalysisSpec) -> SimulationError {
    SimulationError::InvalidConfig(format!(
        "{} should have been converted to AnalysisConfig before spec dispatch",
        config_backed_spec_name(spec)
    ))
}

fn config_backed_spec_name(spec: &AnalysisSpec) -> &'static str {
    match spec {
        AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. } => "AnalysisSpec::DcOp",
        AnalysisSpec::DcSweep { .. } => "AnalysisSpec::DcSweep",
        AnalysisSpec::Transient { .. } => "AnalysisSpec::Transient",
        AnalysisSpec::Ac { .. } => "AnalysisSpec::Ac",
        AnalysisSpec::Noise { .. } => "AnalysisSpec::Noise",
        AnalysisSpec::PoleZero { .. } => "AnalysisSpec::PoleZero",
        AnalysisSpec::Sensitivity { .. } => "AnalysisSpec::Sensitivity",
        _ => "AnalysisSpec",
    }
}

pub(super) fn misrouted_spec_error(runner: &str, spec: &AnalysisSpec) -> SimulationError {
    SimulationError::InvalidConfig(format!(
        "{} runner received incompatible analysis spec {}",
        runner,
        spec_variant_name(spec)
    ))
}

fn spec_variant_name(spec: &AnalysisSpec) -> &'static str {
    match spec {
        AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. } => "AnalysisSpec::DcOp",
        AnalysisSpec::DcSweep { .. } => "AnalysisSpec::DcSweep",
        AnalysisSpec::Transient { .. } => "AnalysisSpec::Transient",
        AnalysisSpec::Ac { .. } => "AnalysisSpec::Ac",
        AnalysisSpec::AcData { .. } => "AnalysisSpec::AcData",
        AnalysisSpec::Noise { .. } => "AnalysisSpec::Noise",
        AnalysisSpec::PoleZero { .. } => "AnalysisSpec::PoleZero",
        AnalysisSpec::Sensitivity { .. } => "AnalysisSpec::Sensitivity",
        AnalysisSpec::MonteCarlo { .. } => "AnalysisSpec::MonteCarlo",
        AnalysisSpec::Parametric => "AnalysisSpec::Parametric",
        AnalysisSpec::Optimization { .. } => "AnalysisSpec::Optimization",
        AnalysisSpec::Pss { .. } => "AnalysisSpec::Pss",
        AnalysisSpec::PssSpectrum { .. } => "AnalysisSpec::PssSpectrum",
        AnalysisSpec::HarmonicBalance { .. } => "AnalysisSpec::HarmonicBalance",
        AnalysisSpec::Envelope { .. } => "AnalysisSpec::Envelope",
        AnalysisSpec::Fourier { .. } => "AnalysisSpec::Fourier",
        AnalysisSpec::Fft { .. } => "AnalysisSpec::Fft",
        AnalysisSpec::Disto { .. } => "AnalysisSpec::Disto",
        AnalysisSpec::SParameter { .. } => "AnalysisSpec::SParameter",
        AnalysisSpec::Tf { .. } => "AnalysisSpec::Tf",
        AnalysisSpec::Pac => "AnalysisSpec::Pac",
        AnalysisSpec::Hbac => "AnalysisSpec::Hbac",
        AnalysisSpec::Pxf => "AnalysisSpec::Pxf",
        AnalysisSpec::Pnoise => "AnalysisSpec::Pnoise",
        AnalysisSpec::Stb { .. } => "AnalysisSpec::Stb",
        AnalysisSpec::Hbstb { .. } => "AnalysisSpec::Hbstb",
        AnalysisSpec::Pstb { .. } => "AnalysisSpec::Pstb",
        AnalysisSpec::Qpss { .. } => "AnalysisSpec::Qpss",
        AnalysisSpec::Hbsp { .. } => "AnalysisSpec::Hbsp",
        AnalysisSpec::Hbnoise { .. } => "AnalysisSpec::Hbnoise",
        AnalysisSpec::Psp { .. } => "AnalysisSpec::Psp",
        AnalysisSpec::Qpac { .. } => "AnalysisSpec::Qpac",
        AnalysisSpec::Qpnoise { .. } => "AnalysisSpec::Qpnoise",
        AnalysisSpec::Qpxf { .. } => "AnalysisSpec::Qpxf",
        AnalysisSpec::Qpsp { .. } => "AnalysisSpec::Qpsp",
        AnalysisSpec::TransientNoise { .. } => "AnalysisSpec::TransientNoise",
        AnalysisSpec::DcMismatch { .. } => "AnalysisSpec::DcMismatch",
        AnalysisSpec::AcMismatch { .. } => "AnalysisSpec::AcMismatch",
    }
}

#[cfg(test)]
pub(in crate::runner) mod tests {
    mod hb_handoff;
    mod multirate_envelope;
    mod periodic_port_noise;
    mod periodic_resource_limits;
    mod pss_handoff;
    mod qpac;
    mod qpnoise;
    mod qpsp;
    mod qpss;
    mod qpxf;
    mod soa;
    mod spot_frequency;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::execution_artifact::ExecutionArtifactEnvelope;
    use crate::execution_artifact::PreparedDependencyBinding;
    use crate::runner::pvt_point_evidence::op_dependencies;
    use rspice_simulation_contract::analysis_spec::EnvelopeAdaptiveMode;
    use rspice_simulation_contract::analysis_spec::EnvelopeExtractionPath;
    use rspice_simulation_contract::analysis_spec::EnvelopeInitialPeriodicSolve;
    use rspice_simulation_contract::analysis_spec::HbToneSpec;
    use rspice_simulation_contract::analysis_spec::SpPort;
    use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};

    fn digest(byte: u8) -> ContentDigest {
        ContentDigest::from_bytes([byte; 32])
    }

    #[test]
    fn hierarchical_single_port_spec_retains_the_solved_reference() {
        let spec = AnalysisSpec::SParameter {
            do_noise: false,
            start_freq: 1e6,
            stop_freq: 3e6,
            points_per_unit: 3,
            sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
            z0: 50.0,
            ports: Vec::new(),
        };
        assert!(spec.validate().is_ok());
        let result = run_spec_request(
            &EngineBridge::new(), spec, SpecExecutionOptions::default(),
            "* Scoped single port\n.subckt generator a b params: reference=75\nP1 a b portnum=1 z0={reference}\n.ends generator\nX1 p 0 generator\nR1 p 0 100\n.end\n",
            None, &ResolvedExecutionDependencies::default(), &rspice_core::NoAbort,
        ).unwrap();
        let SimulationResult::Ac {
            frequencies,
            waveforms,
            reference_impedances_ohm,
            ..
        } = result
        else {
            panic!("SP must retain frequency-domain data");
        };
        assert_eq!(frequencies, [1e6, 2e6, 3e6]);
        assert_eq!(reference_impedances_ohm, Some(vec![75.0]));
        assert_eq!(waveforms.len(), 1);
        assert!(
            waveforms["S11"]
                .y_values
                .read_whole()
                .unwrap()
                .iter()
                .all(|value| (*value - 1.0 / 7.0).abs() < 1e-12)
        );
    }

    fn hb_producer_spec() -> AnalysisSpec {
        AnalysisSpec::HarmonicBalance {
            tones: vec![HbToneSpec::new(1.0e6, 8)],
            reltol: 2.5e-7,
            abstol: 1.0e-12,
            max_iterations: 100,
            damping: 1.0,
            min_damping: 0.01,
            oversample: 2,
            collocation_points: None,
            max_mixing_order: 5,
            use_krylov: false,
            gmres_restart: 30,
            source_stepping: false,
            use_exact_jacobian: true,
            verbose: false,
        }
    }

    pub(in crate::runner) fn transferred_hb_dependencies(
        netlist: &str,
    ) -> ResolvedExecutionDependencies {
        let producer_spec = hb_producer_spec();
        let temperature =
            svc_runner::parse_runner_netlist_with_abort(netlist, None, &rspice_core::NoAbort)
                .unwrap()
                .options
                .temp
                .unwrap_or(27.0);
        let op_dependencies = op_dependencies(
            netlist,
            netlist,
            netlist,
            rspice_simulation_contract::config::OpConfig {
                temperature_mode: rspice_simulation_contract::config::OpTemperatureMode::Fixed,
                temperature_celsius: temperature,
                ..Default::default()
            },
        );
        let environment = op_dependencies
            .dc_operating_point_seed()
            .unwrap()
            .environment();
        let result = run_spec_request(
            &EngineBridge::new(),
            producer_spec.clone(),
            SpecExecutionOptions::default(),
            netlist,
            None,
            &op_dependencies,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("the HB producer reaches the periodic dispatcher");
        let producer = AnalysisInstanceId::new();
        let revision = ObjectRevision::INITIAL;
        let snapshot = digest(0xb1);
        let config_digest = digest(0xb2);
        let artifact = ExecutionArtifactEnvelope::from_hb_result_with_environment(
            snapshot,
            producer,
            revision,
            config_digest,
            &producer_spec,
            Some(netlist),
            &result,
            Some(environment),
        )
        .expect("the HB result forms a typed dependency")
        .expect("HB always retains its numerical state");
        let mut resolved = ResolvedExecutionDependencies::resolve(
            snapshot,
            vec![PreparedDependencyBinding::hb_state(
                producer,
                revision,
                config_digest,
            )],
            &HashMap::from([(producer, artifact)]),
        )
        .expect("the exact producer binding resolves");
        resolved.bind_source(
            netlist,
            rspice_design::netlist_document::content_digest(netlist),
        );
        let (metadata, buffers) =
            crate::runner::worker_contract::copy_dependency_transfer(&resolved)
                .expect("HB state serializes for worker transport");
        ResolvedExecutionDependencies::decode_transfer(&metadata, buffers)
            .expect("HB state authenticates after worker transport")
    }

    fn pss_producer_spec() -> AnalysisSpec {
        AnalysisSpec::Pss {
            method: rspice_simulation_contract::analysis_spec::PssMethod::Shooting,
            fundamental_freq: 1.0e6,
            tone_sources: vec!["P1".to_owned(), "P2".to_owned()],
            tstab_periods: 20,
            points_per_period: 512,
            tolerance: 1.0e-7,
            oscillator_mode: false,
            oscillator_node: None,
            num_harmonics: 8,
            integration_method: None,
            tstab: 0.0,
            max_iterations: 100,
            abstol: 1.0e-12,
            damping: 1.0,
            max_period_change: 0.1,
            verbose: false,
        }
    }

    pub(in crate::runner) fn transferred_pss_dependencies(
        netlist: &str,
    ) -> ResolvedExecutionDependencies {
        use svc_runner::test_entry::{ctx, driven_pss_config, parse};
        let producer_spec = pss_producer_spec();
        let netlist = parse(netlist);
        let produced = svc_runner::run_pss_analysis_on_materialized_with_context(
            &netlist,
            &driven_pss_config(&netlist, 1.0e6, 8, 1.0e-7),
            None,
            None,
            ctx(&rspice_core::abort_signal::NoAbort),
        )
        .expect("the PSS producer converges through the resolved service path");
        let result = SimulationResult::Transient {
            spectra: Vec::new(),
            hdl_output: Vec::new(),
            checks: Default::default(),
            time: produced.time.into(),
            waveforms: HashMap::new(),
            measurements: Vec::new(),
            periodic_state: Some(produced.operating_point),
            convergence: Default::default(),
            events: Default::default(),
            store: None,
        };
        let producer = AnalysisInstanceId::new();
        let revision = ObjectRevision::INITIAL;
        let snapshot = digest(0xc1);
        let config_digest = digest(0xc2);
        let artifact = ExecutionArtifactEnvelope::from_periodic_result_with_environment(
            snapshot,
            producer,
            revision,
            config_digest,
            &producer_spec,
            &result,
            None,
        )
        .expect("the PSS result forms a typed dependency")
        .expect("PSS retains its numerical periodic state");
        let resolved = ResolvedExecutionDependencies::resolve(
            snapshot,
            vec![PreparedDependencyBinding::periodic_state(
                producer,
                revision,
                config_digest,
            )],
            &HashMap::from([(producer, artifact)]),
        )
        .expect("the exact producer binding resolves");
        let (metadata, buffers) =
            crate::runner::worker_contract::copy_dependency_transfer(&resolved)
                .expect("PSS state serializes for worker transport");
        ResolvedExecutionDependencies::decode_transfer(&metadata, buffers)
            .expect("PSS state authenticates after worker transport")
    }

    fn periodic_ports() -> Vec<SpPort> {
        vec![
            SpPort {
                node_pos: "p1".to_owned(),
                node_neg: "0".to_owned(),
                z0: Some(50.0),
            },
            SpPort {
                node_pos: "p2".to_owned(),
                node_neg: "0".to_owned(),
                z0: Some(50.0),
            },
        ]
    }

    struct AbortOnPoll {
        abort_on: usize,
        polls: AtomicUsize,
    }

    impl AbortOnPoll {
        fn new(abort_on: usize) -> Self {
            Self {
                abort_on,
                polls: AtomicUsize::new(0),
            }
        }

        fn poll_count(&self) -> usize {
            self.polls.load(Ordering::Relaxed)
        }
    }

    impl AbortSignal for AbortOnPoll {
        fn is_aborted(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) + 1 >= self.abort_on
        }
    }

    struct TempDeckDir {
        path: PathBuf,
    }

    impl TempDeckDir {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "rspice-ui-spec-source-path-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("temp deck dir");
            Self { path }
        }

        fn deck_path(&self) -> PathBuf {
            self.path.join("deck.cir")
        }
    }

    impl Drop for TempDeckDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn parametric_spec_resolves_relative_includes_from_source_path() {
        let temp = TempDeckDir::new();
        fs::write(temp.path.join("params.inc"), ".param rload=1k\n").expect("include write");
        fs::write(temp.deck_path(), "").expect("deck path placeholder");
        let netlist = "relative include parametric\n\
.include \"params.inc\"\n\
V1 out 0 1\n\
R1 out 0 {rload}\n\
.step param rload 1k 2k 1k\n\
.end\n";

        let result = run_spec_request(
            &EngineBridge::new(),
            AnalysisSpec::Parametric,
            SpecExecutionOptions::default(),
            netlist,
            Some(&temp.deck_path()),
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        );

        assert!(
            result.is_ok(),
            "relative include should resolve: {result:?}"
        );
    }

    #[test]
    fn frequency_specs_resolve_relative_includes_from_source_path() {
        let temp = TempDeckDir::new();
        fs::write(temp.deck_path(), "").expect("deck path placeholder");
        let top = "relative include frequency analysis\n\
.include \"network.inc\"\n\
.end\n";
        let run = |spec| {
            run_spec_request(
                &EngineBridge::new(),
                spec,
                SpecExecutionOptions::default(),
                top,
                Some(&temp.deck_path()),
                &ResolvedExecutionDependencies::default(),
                &rspice_core::abort_signal::NoAbort,
            )
        };

        fs::write(temp.path.join("network.inc"), "R1 IN OUT 50\nR2 OUT 0 50\n")
            .expect("S-parameter include write");
        let sparameter = run(AnalysisSpec::SParameter {
            do_noise: false,
            start_freq: 1.0e6,
            stop_freq: 1.0e7,
            points_per_unit: 1,
            sweep: rspice_simulation_contract::config::FrequencySweep::Decade,
            z0: 50.0,
            ports: vec![
                rspice_simulation_contract::analysis_spec::SpPort {
                    node_pos: "IN".to_owned(),
                    node_neg: "0".to_owned(),
                    z0: None,
                },
                rspice_simulation_contract::analysis_spec::SpPort {
                    node_pos: "OUT".to_owned(),
                    node_neg: "0".to_owned(),
                    z0: None,
                },
            ],
        });
        assert!(
            matches!(sparameter, Ok(SimulationResult::Ac { .. })),
            "S-parameter relative include should resolve: {sparameter:?}"
        );

        fs::write(
            temp.path.join("network.inc"),
            "VIN IN 0 1\nR1 IN OUT 1k\nR2 OUT 0 2k\n",
        )
        .expect("TF include write");
        let transfer = run(AnalysisSpec::Tf {
            sweep: None,
            input_source: "VIN".to_owned(),
            output_expression: "V(OUT)".to_owned(),
            transfer_gain: true,
            input_resistance: true,
            output_resistance: true,
            normalization: rspice_simulation_contract::analysis_spec::TfNormalization::None,
            accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced,
        });
        assert!(
            matches!(transfer, Ok(SimulationResult::TransferFunction { .. })),
            "TF relative include should resolve: {transfer:?}"
        );

        fs::write(
            temp.path.join("network.inc"),
            "E1 EO 0 CTRL 0 -1000\n\
VPROBE EO X 0\n\
R1 X CTRL 1k\n\
C1 CTRL 0 159.154943091895n\n",
        )
        .expect("STB include write");
        let stability = run(AnalysisSpec::Stb {
            probe_node: "VPROBE".to_owned(),
            start_freq: 10.0,
            stop_freq: 1.0e4,
            sweep: rspice_simulation_contract::config::FrequencySweep::Decade,
            points_per_decade: 2,
            compute_nyquist: false,
            probe_pair: None,
        });
        assert!(
            matches!(stability, Ok(SimulationResult::Stb { .. })),
            "STB relative include should resolve: {stability:?}"
        );
    }

    /// A .TF or .STB run that elaboration refuses reports the refusal as
    /// every other analysis does: typed, with its instance and the card that
    /// wrote it, not as "Invalid configuration" prose around it.
    #[test]
    fn stb_and_tf_report_an_elaboration_refusal_typed() {
        let temp = TempDeckDir::new();
        fs::write(temp.deck_path(), "").expect("deck path placeholder");
        fs::write(
            temp.path.join("ares.va"),
            "`include \"disciplines.vams\"\n\
module ares(p, n);\n\
inout p, n;\n\
electrical p, n;\n\
analog I(p, n) <+ V(p, n) / 1k;\n\
endmodule\n",
        )
        .expect("Verilog-A write");
        let deck = "an X line with three nets on a two-terminal module\n\
.hdl \"ares.va\"\n\
VIN in 0 1\n\
E1 eo 0 in 0 -10\n\
VPROBE eo x 0\n\
R1 x in 1k\n\
XA in 0 b ares\n\
.end\n";
        let run = |spec| {
            run_spec_request(
                &EngineBridge::new(),
                spec,
                SpecExecutionOptions::default(),
                deck,
                Some(&temp.deck_path()),
                &ResolvedExecutionDependencies::default(),
                &rspice_core::abort_signal::NoAbort,
            )
        };
        let transfer = run(AnalysisSpec::Tf {
            sweep: None,
            input_source: "VIN".to_owned(),
            output_expression: "V(x)".to_owned(),
            transfer_gain: true,
            input_resistance: true,
            output_resistance: true,
            normalization: rspice_simulation_contract::analysis_spec::TfNormalization::None,
            accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced,
        });
        let stability = run(AnalysisSpec::Stb {
            probe_node: "VPROBE".to_owned(),
            start_freq: 10.0,
            stop_freq: 1.0e4,
            sweep: rspice_simulation_contract::config::FrequencySweep::Decade,
            points_per_decade: 2,
            compute_nyquist: false,
            probe_pair: None,
        });
        for (label, result) in [("TF", transfer), ("STB", stability)] {
            let Err(SimulationError::Elaboration {
                instance,
                kind,
                location,
                ..
            }) = &result
            else {
                panic!("{label} must report the refusal typed: {result:?}");
            };
            assert_eq!(kind, "port_count", "{label}");
            assert_eq!(instance.as_deref(), Some("XA"), "{label}");
            assert!(
                location
                    .as_deref()
                    .is_some_and(|line| line.ends_with(":7") || line == "line 7"),
                "{label} names the X line: {location:?}"
            );
        }
    }

    /// A temperature step is solved one declared point at a time, so nothing
    /// solves the declaration. Refusing it here is what keeps the sweep from
    /// costing 2N: an executor that accepted it would quietly solve the whole
    /// space a second time and the duplicate would look like a slow run rather
    /// than a routing fault.
    #[test]
    fn a_temperature_step_is_refused_by_the_executor_rather_than_solved_whole() {
        let netlist = "temperature step routing\n\
V1 in 0 1\n\
R1 in out 1k\n\
R2 out 0 1k\n\
.end\n";

        let result = run_spec_request(
            &EngineBridge::new(),
            AnalysisSpec::Parametric,
            SpecExecutionOptions {
                temp: Some(crate::sweeps::TempRunConfig {
                    temperatures_c: vec![-40.0, 27.0],
                    base_mode: crate::sweeps::CornerBaseMode::Op,
                }),
                ..SpecExecutionOptions::default()
            },
            netlist,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        );

        let error = result.expect_err("a declaration must never reach an executor");
        assert!(
            error.to_string().contains("one declared point at a time"),
            "{error}"
        );
    }

    #[test]
    fn exact_noise_spec_executes_without_live_setup_dependency() {
        let netlist = "exact noise spec\n\
V1 in 0 AC 1\n\
R1 in out 1k\n\
R2 out 0 1k\n\
.end\n";

        let result = run_spec_request(
            &EngineBridge::new(),
            AnalysisSpec::Noise {
                output_node: "out".to_string(),
                reference_node: "0".to_string(),
                input_source: "V1".to_string(),
                start_freq: 1.0,
                stop_freq: 1.0e6,
                points_per_decade: 10,
                sweep: rspice_simulation_contract::config::NoiseSweepType::Decade,
                explicit_frequencies: None,
                data_table_name: None,
                parameter_columns: Vec::new(),
                contribution_detail:
                    rspice_simulation_contract::config::NoiseContributionDetail::Top50,
                integration_mode: rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
                temperature: 350.0,
            },
            SpecExecutionOptions::default(),
            netlist,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        );

        assert!(matches!(result, Ok(SimulationResult::Noise { .. })));
    }

    #[test]
    fn runnable_preview_envelope_reaches_dispatch_and_returns_complex_slow_time_data() {
        let spec = AnalysisSpec::Envelope {
            multirate: None,
            initialization: Default::default(),
            fundamental_freq: 1.0e3,
            additional_carrier_tones: Vec::new(),
            stop_time: 2.0e-3,
            num_harmonics: 1,
            envelope_step: Some(2.5e-4),
            modulation_sources: Vec::new(),
            initial_periodic_solve: EnvelopeInitialPeriodicSolve::TransientSpectralEstimate,
            adaptive_mode: EnvelopeAdaptiveMode::FixedEnvelopeStep,
            extraction_path: EnvelopeExtractionPath::Projection,
        };

        let result = run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            "preview envelope dispatch\n\
             V1 in 0 SIN(0 1 1k)\n\
             R1 in out 1k\n\
             C1 out 0 100n\n\
             .end\n",
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("the runnable preview Envelope spec reaches its solver");

        let SimulationResult::Transient {
            time, waveforms, ..
        } = result
        else {
            panic!("Envelope must retain a slow-time transient result family");
        };
        assert!(!time.is_empty());
        let envelope = waveforms
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("ENV(V(out))"))
            .map(|(_, waveform)| waveform)
            .expect("the dispatched result retains the output envelope");
        assert_eq!(envelope.x_values, time);
        assert_eq!(envelope.y_imag.as_ref().map(Vec::len), Some(time.len()));
    }

    #[test]
    fn runnable_preview_hb_dependents_dispatch_from_authenticated_worker_state() {
        let netlist = "preview HB dependent dispatch\n\
                       .subckt ports a b\n\
                       P1 a 0 PORT=1 Z0=50\n\
                       P2 b 0 PORT=2 Z0=50\n\
                       .ends\n\
                       XP p1 p2 ports\n\
                       R1 p1 p2 50\n\
                       C1 p1 0 1e-18\n\
                       VIN bias 0 0\n\
                       RNOISE bias p2 1k\n\
                       .end\n";
        let dependencies = transferred_hb_dependencies(netlist);

        let hbsp = AnalysisSpec::Hbsp {
            start_freq: 1.0e4,
            stop_freq: 2.0e4,
            points_per_unit: 2,
            sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
            ports: periodic_ports(),
            max_sideband: 1,
            reltol: 1.0e-3,
            abstol: 1.0e-12,
            mixed_mode: false,
            noise_parameters: false,
            noise_reference: None,
        };
        let hbsp_result = run_spec_request(
            &EngineBridge::new(),
            hbsp,
            SpecExecutionOptions::default(),
            netlist,
            None,
            &dependencies,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("HBSP consumes the authenticated transferred HB state");
        let SimulationResult::Ac {
            frequencies,
            waveforms,
            reference_impedances_ohm,
            ..
        } = hbsp_result
        else {
            panic!("HBSP must retain the periodic S-parameter result family");
        };
        assert_eq!(frequencies.len(), 2);
        assert_eq!(reference_impedances_ohm, Some(vec![50.0, 50.0]));
        assert!(waveforms.contains_key("S11"));
        assert!(waveforms.contains_key("S21[k=+0,m=+0]"));

        let hbnoise = AnalysisSpec::Hbnoise {
            input_sideband: -1,
            output_sideband: -1,
            noise_reference: Some(svc_runner::HbNoiseReference {
                source_resistor: "RNOISE".into(),
                temperature_kelvin: 290.0,
            }),
            start_freq: 1.0e4,
            stop_freq: 1.0e5,
            points_per_unit: 2,
            sweep: rspice_simulation_contract::config::FrequencySweep::Decade,
            output_node: "p2".to_owned(),
            output_ref: "0".to_owned(),
            input_source: "VIN".to_owned(),
            max_sideband: 1,
            integrated_noise: true,
            noise_figure: true,
            contributor_ranking: true,
        };
        let hbnoise_result = run_spec_request(
            &EngineBridge::new(),
            hbnoise.clone(),
            SpecExecutionOptions::default(),
            netlist,
            None,
            &dependencies,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("HBNOISE consumes the authenticated transferred HB state");
        let SimulationResult::Noise {
            frequencies,
            output_noise,
            summary,
            ..
        } = hbnoise_result
        else {
            panic!("HBNOISE must retain the noise result family");
        };
        assert!(frequencies.len() >= 2);
        assert!(
            summary
                .as_ref()
                .unwrap()
                .noise_figure
                .as_ref()
                .unwrap()
                .decibels
                .iter()
                .all(|value| value.is_finite())
        );
        let conversion = summary.as_ref().unwrap().conversion.as_ref().unwrap();
        assert_eq!(conversion.input_sideband, -1);
        assert_eq!(conversion.output_sideband, -1);
        assert_eq!(conversion.max_sideband, 1);
        assert!(conversion.carrier_hz > 0.0);
        assert_eq!(output_noise.len(), frequencies.len());
        assert!(
            output_noise
                .iter()
                .all(|value| value.is_finite() && *value >= 0.0)
        );
        assert!(summary.is_some(), "integrated HBNOISE retains its evidence");
        let mut spectrum_only = hbnoise;
        if let AnalysisSpec::Hbnoise {
            integrated_noise,
            noise_figure,
            contributor_ranking,
            ..
        } = &mut spectrum_only
        {
            *integrated_noise = false;
            *noise_figure = false;
            *contributor_ranking = false;
        }
        let spectrum_only = run_spec_request(
            &EngineBridge::new(),
            spectrum_only,
            SpecExecutionOptions::default(),
            netlist,
            None,
            &dependencies,
            &rspice_core::abort_signal::NoAbort,
        )
        .unwrap();
        let SimulationResult::Noise {
            summary: Some(summary),
            ..
        } = spectrum_only
        else {
            panic!(
                "Conversion channels must survive with optional band and figure evidence disabled"
            );
        };
        assert_eq!(summary.conversion.as_ref().unwrap(), conversion);
        assert!(summary.noise_figure.is_none());
        assert!(summary.total_rms.is_none());
        assert!(summary.input_rms.is_none());
        assert!(summary.rows.is_empty());
    }

    #[test]
    fn noise_input_units_survive_execution_worker_transport_and_retention() {
        use crate::runner::worker_contract::WorkerSimulationResult;
        use rspice_core::analysis::noise::NoiseInputQuantity;
        let netlist = "current-referred noise\nIref 0 out dc 0 ac 1\nR1 out 0 1k\n.end\n";
        let dependencies = transferred_hb_dependencies(netlist);
        let no_dependencies = ResolvedExecutionDependencies::default();
        let ordinary = AnalysisSpec::Noise {
            output_node: "out".into(),
            reference_node: "0".into(),
            input_source: "Iref".into(),
            start_freq: 1e3,
            stop_freq: 1e4,
            points_per_decade: 3,
            sweep: rspice_simulation_contract::config::NoiseSweepType::Linear,
            explicit_frequencies: None,
            data_table_name: None,
            parameter_columns: Vec::new(),
            contribution_detail: rspice_simulation_contract::config::NoiseContributionDetail::Top50,
            integration_mode: rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
            temperature: 300.15,
        };
        let hbnoise = AnalysisSpec::Hbnoise {
            input_sideband: 0,
            output_sideband: 0,
            noise_reference: None,
            start_freq: 1e3,
            stop_freq: 1e4,
            points_per_unit: 3,
            sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
            output_node: "out".into(),
            output_ref: "0".into(),
            input_source: "Iref".into(),
            max_sideband: 0,
            integrated_noise: true,
            noise_figure: false,
            contributor_ranking: true,
        };
        let pnoise_options = SpecExecutionOptions {
            pnoise: Some(crate::periodic::PnoiseRunConfig {
                output_node: "out".into(),
                input_source: "Iref".into(),
                noise_ref: crate::periodic::PnoiseReference::Input,
                start_freq: 1e3,
                stop_freq: 1e4,
                points_per_unit: 3,
                sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
                pss_num_harmonics: 8,
                max_sideband: 0,
                integrated_noise: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        for (spec, options, kind) in [
            (
                ordinary,
                SpecExecutionOptions::default(),
                rspice_results::analysis_type::AnalysisType::Noise,
            ),
            (
                hbnoise,
                SpecExecutionOptions::default(),
                rspice_results::analysis_type::AnalysisType::Hbnoise,
            ),
            (
                AnalysisSpec::Pnoise,
                pnoise_options,
                rspice_results::analysis_type::AnalysisType::Pnoise,
            ),
        ] {
            let result = run_spec_request(
                &EngineBridge::new(),
                spec,
                options,
                netlist,
                None,
                if kind == rspice_results::analysis_type::AnalysisType::Noise {
                    &no_dependencies
                } else {
                    &dependencies
                },
                &rspice_core::abort_signal::NoAbort,
            )
            .unwrap();
            let worker = WorkerSimulationResult::try_from(result).unwrap();
            let json = serde_json::to_string(&worker).unwrap();
            let result = SimulationResult::from(
                serde_json::from_str::<WorkerSimulationResult>(&json).unwrap(),
            );
            let retained =
                crate::result_conversion::convert(result, kind, "current-referred noise", || 0.0);
            let input = retained
                .waveforms
                .iter()
                .find(|wave| wave.name == "inoise")
                .unwrap();
            assert_eq!(input.unit.as_deref(), Some("A²/Hz"));
            let expected = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 / 1e3;
            for density in input.y.read_whole().unwrap().iter() {
                assert!(
                    (density / expected - 1.0).abs() < 1e-10,
                    "{kind:?}: {density:e}"
                );
            }
            let summary = retained.noise_summary.as_ref().unwrap();
            assert_eq!(summary.input_quantity, Some(NoiseInputQuantity::Current));
            assert_eq!(summary.input_rms_unit(), "A rms");
            assert_eq!(
                &input.x.read_whole().unwrap()[..],
                &[1e3, 5.5e3, 1e4],
                "{kind:?} frequency grid"
            );
            assert!(
                (summary.input_rms.unwrap().powi(2) / (expected * 9e3) - 1.0).abs() < 1e-10,
                "{kind:?}: RMS {:?}, expected {}, band {:?}",
                summary.input_rms,
                (expected * 9e3).sqrt(),
                summary.band
            );
            assert_eq!(retained.validate_retained_evidence(), Ok(()));
            let mut changed = retained.clone();
            changed.noise_summary.as_mut().unwrap().input_quantity =
                Some(NoiseInputQuantity::Voltage);
            assert_ne!(
                changed
                    .result_data_ref()
                    .digest(rspice_results::result_digest::ResultDigestEncoding::CURRENT),
                retained
                    .result_data_ref()
                    .digest(rspice_results::result_digest::ResultDigestEncoding::CURRENT),
            );
            assert!(changed.validate_retained_evidence().is_err());
        }
    }

    #[test]
    fn pnoise_reported_contributors_keep_their_physical_spectra_and_band_powers() {
        let netlist = "PNOISE contributor spectrum\nV1 in 0 0\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 1n\n.end\n";
        let dependencies = transferred_hb_dependencies(netlist);
        let mut config = crate::periodic::PnoiseRunConfig {
            pss_num_harmonics: 8,
            max_sideband: 1,
            start_freq: 1e3,
            stop_freq: 1e6,
            points_per_unit: 3,
            sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
            output_node: "out".into(),
            integrated_noise: true,
            noise_summary: true,
            ..Default::default()
        };
        let execute = |config| {
            run_spec_request(
                &EngineBridge::new(),
                AnalysisSpec::Pnoise,
                SpecExecutionOptions {
                    pnoise: Some(config),
                    ..Default::default()
                },
                netlist,
                None,
                &dependencies,
                &rspice_core::abort_signal::NoAbort,
            )
        };
        let SimulationResult::Noise {
            contributors,
            frequencies,
            output_noise,
            summary: Some(summary),
            measurements,
            ..
        } = execute(config.clone()).unwrap()
        else {
            panic!("noise");
        };
        assert_eq!(contributors.len(), 2);
        assert_eq!(summary.rows.len(), 2);
        for index in 0..frequencies.len() {
            let sum: f64 = contributors.values().map(|values| values[index]).sum();
            assert!((sum / output_noise[index] - 1.0).abs() < 1e-12);
        }
        assert!(
            contributors
                .values()
                .all(|values| values[0] > 5.0 * values[2])
        );
        let power: f64 = summary.rows.iter().map(|row| row.power).sum();
        assert!((power / summary.total_rms.unwrap().powi(2) - 1.0).abs() < 1e-12);
        assert!(
            summary
                .rows
                .iter()
                .all(|row| (row.share_pct - 50.0).abs() < 1e-10)
        );
        assert_eq!(measurements.len(), 2);
        assert!(
            measurements
                .iter()
                .all(|measurement| (measurement.value.unwrap() - 50.0).abs() < 1e-10)
        );
        config.noise_summary = false;
        let SimulationResult::Noise {
            contributors,
            summary: Some(summary),
            measurements,
            ..
        } = execute(config.clone()).unwrap()
        else {
            panic!("noise");
        };
        assert!(contributors.is_empty() && summary.rows.is_empty() && measurements.is_empty());
        config.noise_summary = true;
        config.points_per_unit = 1;
        assert!(
            execute(config.clone())
                .unwrap_err()
                .to_string()
                .contains("at least two distinct")
        );
        config.integrated_noise = false;
        let SimulationResult::Noise {
            contributors,
            summary: Some(summary),
            measurements,
            ..
        } = execute(config).unwrap()
        else {
            panic!("noise");
        };
        assert_eq!(contributors.len(), 2);
        assert!(summary.rows.is_empty() && summary.total_rms.is_none());
        assert_eq!(measurements.len(), 2);
    }

    #[test]
    fn runnable_preview_psp_dispatches_from_authenticated_worker_state() {
        let netlist = "preview PSP dispatch\n\
                       P1 p1 0 SIN(0 0 1Meg) PORT=1 Z0=50\n\
                       R1 p1 p2 50\n\
                       P2 p2 0 SIN(0 0 1Meg) PORT=2 Z0=50\n\
                       .end\n";
        let dependencies = transferred_pss_dependencies(netlist);
        assert!(
            dependencies
                .periodic_state()
                .unwrap()
                .operating_point()
                .shooting_state()
                .is_empty()
        );
        let psp = AnalysisSpec::Psp {
            start_freq: 1.0e4,
            stop_freq: 2.0e4,
            points_per_unit: 2,
            sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
            ports: periodic_ports(),
            max_sideband: 1,
            reltol: 1.0e-3,
            abstol: 1.0e-12,
            mixed_mode: false,
            noise_parameters: false,
            noise_reference: None,
        };

        let result = run_spec_request(
            &EngineBridge::new(),
            psp,
            SpecExecutionOptions::default(),
            netlist,
            None,
            &dependencies,
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("PSP consumes the authenticated transferred PSS state");
        let SimulationResult::Ac {
            frequencies,
            waveforms,
            ..
        } = result
        else {
            panic!("PSP must retain the periodic S-parameter result family");
        };
        assert_eq!(frequencies.len(), 2);
        assert!(waveforms.contains_key("S11"));
        assert!(waveforms.contains_key("S21[k=+0,m=+0]"));
        for value in waveforms["S21[k=+0,m=+0]"]
            .y_values
            .read_whole()
            .unwrap()
            .iter()
        {
            assert!((*value - 2.0 / 3.0).abs() < 1e-7);
        }
    }

    /// A resistor divider run with device noise on, twice from the same seed
    /// and once from another.
    ///
    /// The deck is the smallest circuit with a noise source in it: a resistor
    /// has thermal noise and nothing else, so what the run injects is the one
    /// mechanism under test rather than a device model's whole family.
    fn transient_noise_divider_run(seed: u64) -> Vec<f64> {
        const DECK: &str = "transient noise divider\n\
                            V1 in 0 DC 1\n\
                            R1 in out 10k\n\
                            R2 out 0 10k\n\
                            .end\n";
        let spec = AnalysisSpec::TransientNoise {
            stop_time: 1.0e-6,
            step_time: 1.0e-9,
            start_time: 0.0,
            max_timestep: Some(1.0e-9),
            seed: Some(seed),
            noise_fmax: 1.0e9,
            noise_fmin: None,
            scale: 1.0,
            uic: false,
        };
        // The deck the run executes is the card the Studio writes, spliced in
        // by the same builder the Analyses page displays. Writing a `.tran`
        // line here by hand would prove the engine can be asked for noise and
        // say nothing about whether the Studio asks for it.
        let card = crate::analysis_preparation::build_transient_noise_command(&spec)
            .expect("the specification writes its card");
        let deck = DECK.replace(".end\n", &format!("{card}\n.end\n"));

        let result = run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            &deck,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("a transient-noise specification reaches the engine");

        let SimulationResult::Transient {
            time, waveforms, ..
        } = result
        else {
            panic!("transient noise retains the transient result family");
        };
        assert!(!time.is_empty(), "the run produced no time axis");
        // A retained node voltage is keyed by the node's own name, as the
        // transient conversion writes it.
        waveforms
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("out"))
            .map(|(_, waveform)| waveform.y_values.read_whole().unwrap().to_vec())
            .unwrap_or_else(|| {
                panic!(
                    "the divider's output node is retained; the run returned {:?}",
                    waveforms.keys().collect::<Vec<_>>()
                )
            })
    }

    /// The kind that was refused before dispatch now reaches its solver, and
    /// what comes back is a noisy waveform that the seed reproduces.
    ///
    /// Three properties, because any two of them pass for the wrong reason.
    /// A run that succeeds proves only that the refusal is gone. A waveform
    /// that differs from the deterministic divider proves noise was injected
    /// — a divider with no noise sits at exactly half the supply for the whole
    /// window, so a constant 0.5 V trace is the run silently ignoring the
    /// card. And the same seed reproducing it bit for bit is what makes the
    /// result a measurement rather than a sample: without it the Studio would
    /// be showing a number nobody can get back.
    #[test]
    fn a_transient_noise_run_reaches_the_engine_and_returns_waveforms() {
        let first = transient_noise_divider_run(97);
        let again = transient_noise_divider_run(97);
        let other = transient_noise_divider_run(98);

        assert!(
            first.iter().any(|value| (value - 0.5).abs() > f64::EPSILON),
            "every sample sat at the deterministic half-supply; no noise was injected"
        );
        assert_eq!(
            first.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            again.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            "the same seed must reproduce the same realization bit for bit"
        );
        assert_ne!(
            first.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            other.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            "a different seed must play a different realization"
        );
    }

    /// The kind is no longer refused before its solver is asked.
    ///
    /// Replaces this kind's entry in the blocked-kinds walk above. Both halves
    /// are asserted: the blocker is gone from the canonical tag, and the
    /// runner routes the specification instead of returning the
    /// `rejected before dispatch` refusal that walk checks for.
    #[test]
    fn transient_noise_is_no_longer_refused_before_dispatch() {
        let spec = AnalysisSpec::TransientNoise {
            stop_time: 1.0e-6,
            step_time: 1.0e-9,
            start_time: 0.0,
            max_timestep: Some(1.0e-9),
            seed: Some(1),
            noise_fmax: 1.0e8,
            noise_fmin: None,
            scale: 1.0,
            uic: false,
        };
        assert!(
            config::analysis_config_from_spec(&spec).is_some(),
            "transient noise routes with the config-backed group"
        );

        let result = run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            "transient noise dispatch\n\
             V1 in 0 DC 1\n\
             R1 in out 10k\n\
             R2 out 0 10k\n\
             .tran 1n 1u 0 1n NOISEFMAX=100000000 NOISESEED=1\n\
             .end\n",
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        );
        match result {
            Err(SimulationError::InvalidConfig(message))
                if message.contains("rejected before dispatch") =>
            {
                panic!("transient noise is still refused before dispatch: {message}")
            }
            Err(other) => panic!("transient noise must reach its solver, got {other:?}"),
            Ok(_) => {}
        }
    }

    /// An engine refusal is the engine's, word for word.
    ///
    /// The Studio does not pre-judge which devices can be rendered as noise
    /// sources: the mechanisms transient noise cannot inject — a tabulated
    /// density, a correlated BSIM4 channel/gate pair — are refused inside the
    /// engine, against the elaborated circuit, and the Studio has no second
    /// opinion to offer. What it must not do is translate the refusal, so this
    /// checks the engine's own sentence arrives at the run outcome unchanged.
    #[test]
    fn an_engine_noise_refusal_reaches_the_run_outcome_unchanged() {
        // A BSIM4 model card at `tnoiMod=2`: the mechanism is a cross-spectrum
        // between the channel and gate currents, which no pair of independent
        // injected currents reproduces. Nothing about the deck is malformed,
        // and nothing the Studio can see says so — only the elaborated circuit
        // does, which is exactly why the judgement is the engine's.
        let deck = "correlated thermal refusal\n\
                    vdd dd 0 dc 1.0\n\
                    rl dd d 10k\n\
                    vin g 0 dc 0.8\n\
                    m1 d g 0 0 n45 w=1u l=45n\n\
                    .model n45 nmos level=54 version=4.8 fnoimod=1 tnoimod=2\n\
                    .tran 1n 1u 0 1n NOISEFMAX=100000000 NOISESEED=1\n\
                    .end\n";
        let spec = AnalysisSpec::TransientNoise {
            stop_time: 1.0e-6,
            step_time: 1.0e-9,
            start_time: 0.0,
            max_timestep: Some(1.0e-9),
            seed: Some(1),
            noise_fmax: 1.0e8,
            noise_fmin: None,
            scale: 1.0,
            uic: false,
        };
        let error = run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            deck,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect_err("a correlated channel/gate pair has no independent-current rendering");
        let message = error.to_string();
        assert!(
            message.contains("correlated channel/gate thermal noise"),
            "the engine's own refusal must survive the Studio: {message}"
        );
        assert!(
            message.contains("tnoiMod=0 or 1"),
            "the engine's own remedy must survive with it: {message}"
        );
        assert!(
            !message.contains("rejected before dispatch"),
            "the refusal is the engine's, not a Studio pre-judgement: {message}"
        );
    }

    #[test]
    fn pole_zero_spec_rejects_invalid_analysis_type_before_config_routing() {
        let netlist = "invalid pz spec\n\
V1 in 0 DC 1 AC 1\n\
R1 in out 1k\n\
R2 out 0 1k\n\
.end\n";

        let result = run_spec_request(
            &EngineBridge::new(),
            AnalysisSpec::PoleZero {
                input_node: "in".to_string(),
                input_ref: "0".to_string(),
                output_node: "out".to_string(),
                output_ref: "0".to_string(),
                transfer_type: "VOL".to_string(),
                analysis_type: "NOT_A_MODE".to_string(),
            },
            SpecExecutionOptions::default(),
            netlist,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        );

        match result {
            Err(SimulationError::InvalidConfig(message)) => {
                assert!(message.contains("analysis_type"));
                assert!(message.contains("PZ, POL, or ZER"));
            }
            other => panic!("expected invalid PZ analysis type, got {other:?}"),
        }
    }

    #[test]
    fn config_backed_specs_have_explicit_config_mapping() {
        for spec in config_backed_specs() {
            assert!(
                config::analysis_config_from_spec(&spec).is_some(),
                "config-backed spec must be converted before dispatch: {spec:?}"
            );
        }
    }

    #[test]
    fn config_backed_routing_guard_reports_invalid_config() {
        let mut specs = config_backed_specs();
        specs.push(AnalysisSpec::Noise {
            output_node: "out".to_string(),
            reference_node: "0".to_string(),
            input_source: "V1".to_string(),
            start_freq: 1.0,
            stop_freq: 1.0e6,
            points_per_decade: 10,
            sweep: rspice_simulation_contract::config::NoiseSweepType::Decade,
            explicit_frequencies: None,
            data_table_name: None,
            parameter_columns: Vec::new(),
            contribution_detail: rspice_simulation_contract::config::NoiseContributionDetail::Top50,
            integration_mode: rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
            temperature: 300.0,
        });

        for spec in specs {
            match config_backed_spec_routing_error(&spec) {
                SimulationError::InvalidConfig(message) => {
                    assert!(
                        message.contains(config_backed_spec_name(&spec)),
                        "routing error should name the spec variant: {message}"
                    );
                    assert!(
                        message.contains("AnalysisConfig"),
                        "routing error should tell callers which path to use: {message}"
                    );
                }
                other => panic!("expected InvalidConfig for {spec:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn specialized_runners_report_invalid_config_for_misrouted_specs() {
        let cases = [
            (
                "sweep",
                sweeps::run_sweep_spec(
                    AnalysisSpec::dc_op(),
                    SpecExecutionOptions::default(),
                    "",
                    None,
                    svc_runner::ServiceContext::with_defaults(None, &rspice_core::NoAbort),
                ),
                "AnalysisSpec::DcOp",
            ),
            (
                "device",
                device::run_device_spec(
                    AnalysisSpec::dc_op(),
                    "",
                    None,
                    svc_runner::ServiceContext::with_defaults(None, &rspice_core::NoAbort),
                ),
                "AnalysisSpec::DcOp",
            ),
            (
                "periodic",
                periodic::run_periodic_spec(
                    AnalysisSpec::dc_op(),
                    "",
                    &ResolvedExecutionDependencies::default(),
                    svc_runner::ServiceContext::with_defaults(None, &rspice_core::NoAbort),
                ),
                "AnalysisSpec::DcOp",
            ),
            (
                "frequency",
                frequency::run_frequency_spec(
                    AnalysisSpec::dc_op(),
                    SpecExecutionOptions::default(),
                    "",
                    &ResolvedExecutionDependencies::default(),
                    svc_runner::ServiceContext::with_defaults(None, &rspice_core::NoAbort),
                ),
                "AnalysisSpec::DcOp",
            ),
        ];

        for (runner, result, variant) in cases {
            match result {
                Err(SimulationError::InvalidConfig(message)) => {
                    assert!(
                        message.contains(runner),
                        "message should name the runner: {message}"
                    );
                    assert!(
                        message.contains(variant),
                        "message should name the misrouted spec: {message}"
                    );
                }
                other => panic!("expected InvalidConfig from {runner} runner, got {other:?}"),
            }
        }
    }

    #[test]
    fn specialized_spec_families_observe_the_supplied_counter_signal() {
        let cases = [
            (
                "sweep",
                AnalysisSpec::MonteCarlo {
                    variation_source: Default::default(),
                    params: Vec::new(),
                },
            ),
            (
                "device",
                AnalysisSpec::DcMismatch {
                    moment_options: Default::default(),
                    output_expression: "V(out)".to_owned(),
                    sigma_multiplier: 1.0,
                    contributor_limit: 0,
                    include_process: false,
                    include_mismatch: true,
                    normalized_contributions: true,
                    contribution_threshold: None,
                },
            ),
            (
                "periodic",
                AnalysisSpec::HarmonicBalance {
                    tones: vec![rspice_simulation_contract::analysis_spec::HbToneSpec::new(
                        1.0e6, 3,
                    )],
                    reltol: 1.0e-6,
                    abstol: 1.0e-12,
                    max_iterations: 40,
                    damping: 0.7,
                    min_damping: 0.01,
                    oversample: 4,
                    collocation_points: Some(7),
                    max_mixing_order: 3,
                    use_krylov: false,
                    gmres_restart: 12,
                    source_stepping: false,
                    use_exact_jacobian: true,
                    verbose: false,
                },
            ),
            (
                "frequency",
                AnalysisSpec::Tf {
                    sweep: None,
                    input_source: "V1".to_owned(),
                    output_expression: "V(out)".to_owned(),
                    transfer_gain: true,
                    input_resistance: true,
                    output_resistance: true,
                    normalization: rspice_simulation_contract::analysis_spec::TfNormalization::None,
                    accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced,
                },
            ),
        ];

        for (family, spec) in cases {
            let periodic = matches!(spec, AnalysisSpec::HarmonicBalance { .. });
            let deck = if periodic {
                "cancellation boundary\nV1 out 0 1\nR1 out 0 1k\n.end\n"
            } else {
                "cancellation boundary\n.end\n"
            };
            let dependencies = if periodic {
                op_dependencies(deck, deck, deck, Default::default())
            } else {
                ResolvedExecutionDependencies::default()
            };
            let signal = AbortOnPoll::new(3);
            let result = run_spec_request(
                &EngineBridge::new(),
                spec,
                SpecExecutionOptions::default(),
                deck,
                None,
                &dependencies,
                &signal,
            );

            match result {
                Err(SimulationError::Aborted) => {}
                Err(SimulationError::InvalidConfig(message)) => panic!(
                    "{family} cancellation was incorrectly reported as InvalidConfig: {message}"
                ),
                Err(other) => panic!("{family} expected typed Aborted, got {other}"),
                Ok(_) => panic!("{family} should have observed cancellation"),
            }
            assert!(
                signal.poll_count() >= 3,
                "{family} dispatcher did not poll the supplied signal"
            );
        }
    }

    #[test]
    fn typed_service_abort_maps_to_runner_abort() {
        let result: Result<(), SimulationError> =
            run_abort_aware_service(&rspice_core::abort_signal::NoAbort, || {
                Err(svc_runner::ServiceRunError::Aborted)
            });

        assert!(matches!(result, Err(SimulationError::Aborted)));
    }

    #[test]
    fn typed_service_resource_limit_maps_to_runner_resource_limit() {
        let result: Result<(), SimulationError> =
            run_abort_aware_service(&rspice_core::abort_signal::NoAbort, || {
                Err(svc_runner::ServiceRunError::resource_limit(
                    rspice_core::ResourceKind::BatchRuns,
                    3,
                    2,
                ))
            });

        assert_eq!(
            result,
            Err(SimulationError::ResourceLimit {
                resource: "batch_runs".to_string(),
                requested: 3,
                limit: 2,
            })
        );
    }

    #[test]
    fn typed_service_failure_maps_to_invalid_config() {
        let result: Result<(), SimulationError> =
            run_abort_aware_service(&rspice_core::abort_signal::NoAbort, || {
                Err(svc_runner::ServiceRunError::Failure(
                    "bad input".to_string(),
                ))
            });

        assert!(matches!(
            result,
            Err(SimulationError::InvalidConfig(message)) if message == "bad input"
        ));
    }

    /// A stated frequency axis reaches the AC solve, and the answer is the one
    /// the circuit has at exactly those frequencies.
    ///
    /// The deck is the smallest circuit with an exact closed-form response: a
    /// series RC low-pass, whose transfer function is `1/(1 + j·2πfRC)`. Three
    /// frequencies are authored an octave apart and deliberately *not* on any
    /// decade or octave grid a graded `.ac` would land on, so a run that
    /// quietly substituted a graded sweep could not pass.
    ///
    /// The deck the run executes is the pair of cards the Studio writes —
    /// `.ac DATA=` and its `.DATA` table — spliced in by the same builder the
    /// Analyses page displays, because the axis reaches the engine only
    /// through them.
    #[test]
    fn sp_single_point_and_zero_linear_grids_survive_configuration_and_solve() {
        use rspice_simulation_contract::config::FrequencySweep;
        use rspice_simulation_contract::sp_config::SpConfig;
        use rspice_simulation_contract::sp_draft::SpDialogState;
        for (kind, sweep, start, stop, count, expected, noise) in [
            (
                FrequencySweep::Linear,
                FrequencySweep::Linear,
                0.0,
                0.0,
                1,
                vec![0.0],
                false,
            ),
            (
                FrequencySweep::Linear,
                FrequencySweep::Linear,
                0.0,
                1000.0,
                3,
                vec![0.0, 500.0, 1000.0],
                false,
            ),
            (
                FrequencySweep::Decade,
                FrequencySweep::Decade,
                1000.0,
                1000.0,
                10,
                vec![1000.0],
                false,
            ),
            (
                FrequencySweep::Octave,
                FrequencySweep::Octave,
                1000.0,
                1000.0,
                10,
                vec![1000.0],
                true,
            ),
        ] {
            let config = SpConfig {
                sweep_type: kind,
                start_freq: start,
                stop_freq: stop,
                num_points: count,
                do_noise: noise,
                ports: Vec::new(),
                ..Default::default()
            };
            config.validate().unwrap();
            SpDialogState::from_config(&config).to_config(None).unwrap();
            let result = run_spec_request(
                &EngineBridge::new(),
                AnalysisSpec::SParameter {
                    start_freq: start,
                    stop_freq: stop,
                    points_per_unit: count as usize,
                    sweep,
                    z0: 50.0,
                    ports: Vec::new(),
                    do_noise: noise,
                },
                SpecExecutionOptions::default(),
                "SP grid\nP1 in 0 PORT=1 Z0=50\nP2 out 0 PORT=2 Z0=50\nR1 in out 50\n.end\n",
                None,
                &ResolvedExecutionDependencies::default(),
                &rspice_core::NoAbort,
            )
            .unwrap();
            let SimulationResult::Ac {
                frequencies,
                waveforms,
                ..
            } = result
            else {
                panic!("expected SP")
            };
            assert_eq!(frequencies, expected);
            let reflection = &waveforms["S11"];
            assert!(
                reflection
                    .y_values
                    .read_whole()
                    .unwrap()
                    .iter()
                    .all(|value| (value - 1.0 / 3.0).abs() < 1e-10)
            );
        }
        let config = SpConfig {
            sweep_type: FrequencySweep::Linear,
            start_freq: 0.0,
            do_noise: true,
            ..Default::default()
        };
        assert!(
            config.validate().is_err(),
            "noise never evaluates at zero Hz"
        );
    }

    #[test]
    fn an_explicit_frequency_table_reaches_the_ac_solve() {
        const RESISTANCE: f64 = 1.0e3;
        const CAPACITANCE: f64 = 1.0e-6;
        const DECK: &str = "ac frequency table low pass\n\
                            V1 in 0 AC 1\n\
                            R1 in out 1k\n\
                            C1 out 0 1u\n\
                            .end\n";
        let authored = vec![148.0, 0.0, 37.0, 37.0, 74.0];

        let spec = AnalysisSpec::AcData {
            table_name: rspice_simulation_contract::config::AC_FREQUENCY_TABLE.to_owned(),
            frequencies: authored.clone(),
            table_options: Default::default(),
        };
        let cards = crate::analysis_preparation::build_ac_data_command(&spec)
            .expect("the specification writes its card and its table");
        let deck = DECK.replace(".end\n", &format!("{cards}\n.end\n"));

        let result = run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            &deck,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("an AC frequency-table specification reaches the engine");

        let SimulationResult::Ac {
            frequencies,
            waveforms,
            ..
        } = result
        else {
            panic!("an AC frequency table retains the AC result family");
        };
        assert_eq!(
            frequencies, authored,
            "the solved axis must be exactly the authored one"
        );

        let response = waveforms
            .iter()
            .find(|(name, _)| name.to_ascii_lowercase().contains("out"))
            .map(|(_, waveform)| waveform.clone())
            .unwrap_or_else(|| {
                panic!(
                    "the low-pass output is retained; the run returned {:?}",
                    waveforms.keys().collect::<Vec<_>>()
                )
            });
        let imaginary = response
            .y_imag
            .as_ref()
            .expect("an AC response retains both components");
        assert_eq!(response.y_values.len(), authored.len());

        for (index, frequency) in authored.iter().copied().enumerate() {
            let magnitude = response.y_values.read_whole().unwrap()[index].hypot(imaginary[index]);
            let omega_rc = std::f64::consts::TAU * frequency * RESISTANCE * CAPACITANCE;
            let exact = 1.0 / (1.0 + omega_rc * omega_rc).sqrt();
            assert!(
                (magnitude - exact).abs() <= 1.0e-9 * exact,
                "at {frequency} Hz the solve returned {magnitude} and the circuit has {exact}"
            );
        }
    }

    #[test]
    fn ac_table_row_parameters_reach_the_studio_result_and_axis_mismatch_is_refused() {
        let deck = "AC table\nV1 in 0 AC 1\n.param load=1k\nR1 in out 1k\nR2 out 0 {load}\n.data pts FREQ load\n1000 1000\n0 2000\n1000 500\n.enddata\n.end\n";
        let run = |frequencies| {
            run_spec_request(
                &EngineBridge::new(),
                AnalysisSpec::AcData {
                    table_name: "pts".into(),
                    frequencies,
                    table_options: Default::default(),
                },
                SpecExecutionOptions::default(),
                deck,
                None,
                &ResolvedExecutionDependencies::default(),
                &rspice_core::NoAbort,
            )
        };
        let SimulationResult::Ac {
            frequencies,
            waveforms,
            ..
        } = run(vec![1000.0, 0.0, 1000.0]).unwrap()
        else {
            panic!("expected AC")
        };
        assert_eq!(frequencies, vec![1000.0, 0.0, 1000.0]);
        for (value, expected) in waveforms["V(OUT)"]
            .y_values
            .read_whole()
            .unwrap()
            .iter()
            .zip([0.5, 2.0 / 3.0, 1.0 / 3.0])
        {
            assert!((value - expected).abs() < 1e-10);
        }
        let error = run(vec![1000.0, 10.0, 1000.0]).unwrap_err();
        assert!(error.to_string().contains("does not match"), "{error}");
    }

    #[test]
    fn ac_data_dispatch_threads_cancellation_into_the_frequency_solver_path() {
        let signal = AbortOnPoll::new(5);
        let result = run_spec_request(
            &EngineBridge::new(),
            AnalysisSpec::AcData {
                table_name: "measured".to_string(),
                frequencies: vec![1.0, 10.0, 100.0],
                table_options: Default::default(),
            },
            SpecExecutionOptions::default(),
            "AC DATA cancellation\n\
             Vin in 0 AC 1\n\
             R1 in out 1k\n\
             C1 out 0 1n\n\
             .end\n",
            None,
            &ResolvedExecutionDependencies::default(),
            &signal,
        );

        match result {
            Err(SimulationError::Aborted) => {}
            Err(SimulationError::InvalidConfig(message)) => {
                panic!("AC DATA cancellation became InvalidConfig: {message}")
            }
            Err(other) => panic!("AC DATA expected typed Aborted, got {other}"),
            Ok(_) => panic!("AC DATA should have observed cancellation"),
        }
        assert!(signal.poll_count() >= 5);
    }

    fn config_backed_specs() -> Vec<AnalysisSpec> {
        vec![
            AnalysisSpec::dc_op(),
            AnalysisSpec::DcSweep {
                source_name: "V1".to_string(),
                start: 0.0,
                stop: 1.0,
                step: 0.1,
                source2: None,
                start2: None,
                stop2: None,
                step2: None,
                hysteresis: false,
                modes: Default::default(),
            },
            AnalysisSpec::Transient {
                stop_time: 1.0e-6,
                step_time: 1.0e-9,
                start_time: 0.0,
                max_timestep: None,
                uic: false,
            },
            AnalysisSpec::Ac {
                start_freq: 1.0,
                stop_freq: 1.0e6,
                points_per_unit: 10,
                sweep: rspice_simulation_contract::config::FrequencySweep::Decade,
            },
            AnalysisSpec::PoleZero {
                input_node: "in".to_string(),
                input_ref: "0".to_string(),
                output_node: "out".to_string(),
                output_ref: "0".to_string(),
                transfer_type: "VOL".to_string(),
                analysis_type: "PZ".to_string(),
            },
            AnalysisSpec::Sensitivity {
                output_var: "V(out)".to_string(),
                ac_mode: false,
                frequency: None,
                filter: String::new(),
                sweep: None,
            },
        ]
    }

    // ------------------------------------------------------------ DC mismatch
    //
    // `.DCMATCH` has no default spread: a deck with no `statistics` block is
    // refused by name. So the fixture brings one, lowered through the same
    // public Spectre adapter the include expander runs a `.scs` library
    // through — which means these tests need no file system and run on a
    // wasm-shaped target.

    /// Two resistances with independent per-instance mismatch, declared the
    /// way a PDK declares it.
    const DIVIDER_STATISTICS: &str = "\
// Resistor divider mismatch.
parameters r1v=1000 r2v=2000
statistics {
 mismatch {
  vary r1v dist=gauss std=10
  vary r2v dist=gauss std=10
 }
}
";

    const MISMATCH_DIVIDER: &str = "dc mismatch divider\n\
V1 in 0 1\n\
R1 in out {r1v}\n\
R2 out 0 {r2v}\n";

    /// The divider deck with the statistics library lowered into it.
    fn statistical_divider(cards: &str) -> String {
        let lowered = rspice_core::library::adapt_spectre_model_library(
            std::path::Path::new("statistics.scs"),
            DIVIDER_STATISTICS,
        )
        .expect("the statistics library lowers to executable SPICE");
        let (title, body) = MISMATCH_DIVIDER
            .split_once('\n')
            .expect("a deck carries a title line and a body");
        format!("{title}\n{lowered}{body}{cards}.end\n")
    }

    fn dc_mismatch_spec(sigma_multiplier: f64, contributor_limit: usize) -> AnalysisSpec {
        AnalysisSpec::DcMismatch {
            moment_options: Default::default(),
            output_expression: "V(out)".to_owned(),
            sigma_multiplier,
            contributor_limit,
            include_process: false,
            include_mismatch: true,
            normalized_contributions: true,
            contribution_threshold: None,
        }
    }

    fn run_dc_mismatch(
        deck: &str,
        spec: AnalysisSpec,
    ) -> Result<SimulationResult, SimulationError> {
        run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            deck,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::NoAbort,
        )
    }

    #[test]
    fn dc_mismatch_moment_controls_reach_the_solver() {
        use rspice_core::netlist::{
            SpectreDistribution, SpectreSpread, SpectreStatisticsPlan, SpectreVariation,
            SpectreVariationBounds, SpectreVariationScope,
        };
        let statistics = SpectreStatisticsPlan {
            variations: vec![SpectreVariation {
                line: 1,
                scope: SpectreVariationScope::Mismatch,
                parameter: "r".into(),
                distribution: SpectreDistribution::Gaussian,
                spread: SpectreSpread::StandardDeviation("10".into()),
                percent: false,
                bounds: Some(SpectreVariationBounds {
                    lower: Some("990".into()),
                    upper: Some("1010".into()),
                    ..Default::default()
                }),
            }],
            correlations: Vec::new(),
            ..Default::default()
        };
        let deck = format!(
            "bounded resistor\n{}\n.param r=1000\nI1 0 out 1m\nR1 out 0 {{r}}\n.end\n",
            statistics.to_parser_directive().unwrap()
        );
        let mut spec = dc_mismatch_spec(1.0, 0);
        let AnalysisSpec::DcMismatch { moment_options, .. } = &mut spec else {
            unreachable!()
        };
        moment_options.relative_tolerance = 1e-12;
        moment_options.max_points = 1024;
        let error = run_dc_mismatch(&deck, spec.clone())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("did not converge within 1024 integration points"),
            "{error}"
        );

        let AnalysisSpec::DcMismatch { moment_options, .. } = &mut spec else {
            unreachable!()
        };
        moment_options.relative_tolerance = 0.002;
        moment_options.max_points = 131_072;
        let SimulationResult::DcMismatch { evidence } = run_dc_mismatch(&deck, spec).unwrap()
        else {
            panic!("DC mismatch evidence expected");
        };
        // Normal truncated at one sigma: Var(Z) = 1 - 2 phi(1)/(2 Phi(1)-1).
        let expected =
            0.01 * (1.0_f64 - 2.0 * 0.241_970_724_519_143_37 / 0.682_689_492_137_085_9).sqrt();
        assert!((evidence.sigma_total / expected - 1.0).abs() < 0.002);
        assert!((evidence.nominal_value - 1.0).abs() < 1e-9);
        assert_eq!(evidence.validate(), Ok(()));
    }

    /// The whole route, ending on numbers a hand calculation can check.
    ///
    /// A 1 V source over 1k and 2k: the output sits at 2/3, and one standard
    /// deviation of each resistance displaces it by `V * r_other / (r1+r2)^2`
    /// times that deviation. The two displacements are independent, so the
    /// spread is their root sum of squares and the shares are 4/5 and 1/5.
    /// Nothing here is a golden number — every value is the divider's own.
    #[test]
    fn a_dc_mismatch_run_reaches_the_engine_and_returns_the_analytic_divider_spread() {
        let result = run_dc_mismatch(&statistical_divider(""), dc_mismatch_spec(1.0, 0))
            .expect("a design with statistics runs");
        let SimulationResult::DcMismatch { evidence } = result else {
            panic!("DC mismatch must retain its own evidence family");
        };
        assert_eq!(evidence.validate(), Ok(()));
        assert_eq!(evidence.output_unit, "V");
        assert!(
            (evidence.nominal_value - 2.0 / 3.0).abs() < 1.0e-12,
            "{}",
            evidence.nominal_value
        );

        let expected =
            ((2000.0 * 10.0 / 9.0e6_f64).powi(2) + (1000.0 * 10.0 / 9.0e6_f64).powi(2)).sqrt();
        assert!(
            ((evidence.sigma_total - expected) / expected).abs() < 1.0e-3,
            "{} against {expected}",
            evidence.sigma_total
        );
        // Mismatch only, so the whole spread is the mismatch half.
        assert_eq!(evidence.sigma_process, 0.0);
        assert!((evidence.sigma_mismatch - evidence.sigma_total).abs() < 1.0e-18);
        assert_eq!(evidence.applied_correlations_mismatch, 0);
        assert_eq!(evidence.applied_correlations_process, 0);

        // Each resistance reads its own variable and the source reads none,
        // so the two pairs that carry the variance are all that is evaluated,
        // and a limit of zero keeps both.
        assert_eq!(evidence.evaluated_contributors, 2);
        assert_eq!(evidence.retained_contributors(), 2);
        let owners: Vec<(&str, &str, f64)> = evidence
            .contributors
            .iter()
            .filter(|row| row.share != 0.0)
            .map(|row| (row.instance.as_str(), row.parameter.as_str(), row.share))
            .collect();
        assert_eq!(owners.len(), 2, "{:?}", evidence.contributors);
        assert_eq!(owners[0].0, "R1");
        assert_eq!(owners[0].1, "R1V");
        assert!((owners[0].2 - 0.8).abs() < 1.0e-6, "{:?}", owners[0]);
        assert_eq!(owners[1].0, "R2");
        assert_eq!(owners[1].1, "R2V");
        assert!((owners[1].2 - 0.2).abs() < 1.0e-6, "{:?}", owners[1]);
    }

    /// The run executes the card the Studio wrote, not another card that
    /// happens to be in the deck.
    ///
    /// A generated deck carries every queued analysis's directive and a
    /// hand-written deck may carry several `.DCMATCH` cards; nothing in the
    /// deck says which of them is this task's. The line the task was
    /// dispatched with does.
    #[test]
    fn a_dc_mismatch_run_executes_the_card_the_studio_wrote_not_another_card_in_the_deck() {
        let deck = statistical_divider(".DCMATCH OUT=V(out) SIGMA=6\n");
        let result = run_dc_mismatch(&deck, dc_mismatch_spec(3.0, 1))
            .expect("the deck's own card does not stop the task's card running");
        let SimulationResult::DcMismatch { evidence } = result else {
            panic!("DC mismatch must retain its own evidence family");
        };
        assert_eq!(evidence.sigma_multiplier, 3.0, "the spec's multiplier ran");
        // And the spec's limit trimmed the list, not the deck's default.
        assert_eq!(evidence.contributor_limit, 1);
        assert_eq!(evidence.retained_contributors(), 1);
        assert!(evidence.is_trimmed());
    }

    /// The kind is no longer refused before the engine is asked.
    #[test]
    fn dc_mismatch_is_no_longer_refused_before_dispatch() {
        let error = run_dc_mismatch(
            "no statistics\nV1 in 0 1\nR1 in out 1k\nR2 out 0 2k\n.end\n",
            dc_mismatch_spec(1.0, 10),
        )
        .expect_err("a design with no statistics is still refused");
        assert!(
            !format!("{error}").contains("rejected before dispatch"),
            "{error}"
        );
    }

    /// A design with no statistics is refused in the engine's own words,
    /// with the Studio's remedy after them.
    #[test]
    fn a_design_without_statistics_is_refused_in_the_engines_words_with_the_studio_remedy() {
        let error = run_dc_mismatch(
            "no statistics\nV1 in 0 1\nR1 in out 1k\nR2 out 0 2k\n.end\n",
            dc_mismatch_spec(1.0, 10),
        )
        .expect_err("a design with no statistics is refused");
        let message = format!("{error}");
        // The engine's sentence, closed, then the Studio's remedy.
        assert!(
            message.contains(
                ".DCMATCH needs a `statistics { mismatch { vary ... } }` block; none is bound to \
                 this design. Attach a Spectre model library whose bound section declares one, or \
                 include a Spectre file that does."
            ),
            "{message}"
        );
        // A design that does declare statistics and fails for another reason
        // must not be told to attach a library it already has.
        let error = run_dc_mismatch(
            &statistical_divider(""),
            AnalysisSpec::DcMismatch {
                moment_options: Default::default(),
                output_expression: "V(nowhere)".to_owned(),
                sigma_multiplier: 1.0,
                contributor_limit: 10,
                include_process: false,
                include_mismatch: true,
                normalized_contributions: true,
                contribution_threshold: None,
            },
        )
        .expect_err("a probe that names nothing is refused");
        assert!(
            !format!("{error}").contains("Attach a Spectre model library"),
            "{error}"
        );
    }

    /// A cancelled DC mismatch run stays cancelled rather than degrading to a
    /// configuration failure.
    #[test]
    fn a_cancelled_dc_mismatch_run_stays_cancelled() {
        let error = run_spec_request(
            &EngineBridge::new(),
            dc_mismatch_spec(1.0, 10),
            SpecExecutionOptions::default(),
            &statistical_divider(""),
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::abort_signal::ImmediateAbort,
        )
        .expect_err("an aborted run does not produce evidence");
        assert!(matches!(error, SimulationError::Aborted), "{error:?}");
    }

    // ------------------------------------------------------------ AC mismatch
    //
    // The same divider and statistics, driven by an AC source: a resistive
    // divider's response does not move with frequency, so its AC spread is
    // its DC spread at every point of the band.

    fn ac_statistical_divider(cards: &str) -> String {
        statistical_divider(cards).replacen("V1 in 0 1\n", "V1 in 0 DC 1 AC 1\n", 1)
    }

    fn ac_mismatch_spec(sigma_multiplier: f64, contributor_limit: usize) -> AnalysisSpec {
        AnalysisSpec::AcMismatch {
            start_freq: 1.0,
            stop_freq: 1.0e6,
            points_per_unit: 2,
            sweep: rspice_simulation_contract::config::FrequencySweep::Decade,
            moment_options: Default::default(),
            output_expression: "V(out)".to_owned(),
            sigma_multiplier,
            contributor_limit,
            include_process: false,
            include_mismatch: true,
            contribution_threshold: None,
        }
    }

    /// The whole route, ending on the divider's own numbers at every
    /// frequency: the nominal 2/3, the root sum of the two displacements, and
    /// shares of 4/5 and 1/5.
    #[test]
    fn an_ac_mismatch_run_of_a_divider_returns_its_dc_spread_at_every_frequency() {
        let deck = ac_statistical_divider("");
        assert!(deck.contains("V1 in 0 DC 1 AC 1"), "{deck}");
        let result = run_dc_mismatch(&deck, ac_mismatch_spec(3.0, 0))
            .expect("a design with statistics runs");
        let SimulationResult::AcMismatch { evidence } = result else {
            panic!("AC mismatch must retain its own evidence family");
        };
        assert_eq!(evidence.validate(), Ok(()));
        assert_eq!(evidence.output_unit, "V");
        assert_eq!(evidence.sigma_multiplier, 3.0);
        // Two points a decade over six decades, both ends included.
        assert_eq!(evidence.frequencies.len(), 13);
        assert_eq!(evidence.frequencies.first(), Some(&1.0));
        assert!((evidence.frequencies[12] / 1.0e6 - 1.0).abs() < 1.0e-12);

        let expected =
            ((2000.0 * 10.0 / 9.0e6_f64).powi(2) + (1000.0 * 10.0 / 9.0e6_f64).powi(2)).sqrt();
        for (point, frequency) in evidence.frequencies.iter().enumerate() {
            assert!(
                (evidence.nominal_real[point] - 2.0 / 3.0).abs() < 1.0e-12,
                "{frequency} Hz: {}",
                evidence.nominal_real[point]
            );
            let sigma = evidence.sigma_deviation[point];
            assert!(
                ((sigma - expected) / expected).abs() < 1.0e-3,
                "{frequency} Hz: {sigma} against {expected}"
            );
        }
        // The two resistances, each paired with the variable it reads.
        assert_eq!(evidence.evaluated_contributors, 2);
        let owners: Vec<(&str, &str, f64)> = evidence
            .contributors
            .iter()
            .filter(|row| row.peak_share() != 0.0)
            .map(|row| (row.instance.as_str(), row.parameter.as_str(), row.shares[0]))
            .collect();
        assert_eq!(owners.len(), 2, "{:?}", evidence.contributors);
        assert_eq!((owners[0].0, owners[0].1), ("R1", "R1V"));
        assert!((owners[0].2 - 0.8).abs() < 1.0e-6, "{:?}", owners[0]);
        assert_eq!((owners[1].0, owners[1].1), ("R2", "R2V"));
        assert!((owners[1].2 - 0.2).abs() < 1.0e-6, "{:?}", owners[1]);
    }

    /// The run executes the band and report the Studio wrote, not another
    /// `.ACMATCH` card that happens to be in the deck.
    #[test]
    fn an_ac_mismatch_run_executes_the_card_the_studio_wrote_not_another_card_in_the_deck() {
        let deck = ac_statistical_divider(".ACMATCH DEC 1 1 10 OUT=V(out) SIGMA=6\n");
        let result = run_dc_mismatch(&deck, ac_mismatch_spec(3.0, 1))
            .expect("the deck's own card does not stop the task's card running");
        let SimulationResult::AcMismatch { evidence } = result else {
            panic!("AC mismatch must retain its own evidence family");
        };
        assert_eq!(evidence.frequencies.len(), 13, "the spec's band ran");
        assert_eq!(evidence.sigma_multiplier, 3.0, "the spec's multiplier ran");
        assert_eq!(evidence.contributor_limit, 1);
        assert_eq!(evidence.retained_contributors(), 1);
        assert!(evidence.is_trimmed());
    }

    /// A design with no statistics is refused in the engine's words, with
    /// the Studio's remedy after them, as `.DCMATCH` is.
    #[test]
    fn an_ac_mismatch_run_of_a_design_without_statistics_is_refused_with_the_studio_remedy() {
        let error = run_dc_mismatch(
            "no statistics\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nR2 out 0 2k\n.end\n",
            ac_mismatch_spec(1.0, 10),
        )
        .expect_err("a design with no statistics is refused");
        let message = format!("{error}");
        assert!(
            message.contains(
                ".ACMATCH needs a `statistics { mismatch { vary ... } }` block; none is bound to \
                 this design. Attach a Spectre model library whose bound section declares one"
            ),
            "{message}"
        );
        // The account a log keeps is the same words: the analysis's own name
        // and the label of the engine's category add nothing to them.
        assert!(message.starts_with(".ACMATCH needs"), "{message}");
        assert_eq!(
            error.sentence(),
            ".ACMATCH needs a `statistics { mismatch { vary ... } }` block; none is bound to this \
             design. Attach a Spectre model library whose bound section declares one, or include \
             a Spectre file that does."
        );
    }
}
