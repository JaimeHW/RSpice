//! Expands authored PVT points into exact executable tasks.
//!
//! Applies per-point model sections, temperature, supply, and parameter overrides
//! while retaining the operating-point contract used by authorization.

use super::*;

/// Whether a point is the run's own reference point.
///
/// Exact comparison, not a tolerance: the reference temperature is the same
/// value the axes were resolved from, so a point that sits on the reference
/// carries its bits unchanged. A model file's row is nominal at its first
/// value, as the run set's nominal point takes it. A supply axis is nominal
/// only at the resolved nominal supply; a run with no supply axis left the
/// deck's own supply standing, which is nominal by construction.
pub(super) fn point_is_nominal(
    point: &PreparedPvtPoint,
    nominal_supply_voltage: Option<f64>,
    reference_temperature_celsius: f64,
) -> bool {
    if !point.on_first_sections || point.temperature_celsius != reference_temperature_celsius {
        return false;
    }
    match (point.voltage, nominal_supply_voltage) {
        (None, _) => true,
        (Some(voltage), Some(nominal)) => voltage == nominal,
        (Some(_), None) => false,
    }
}

/// The point a condition that varies only the temperature is: the sections
/// the test chooses at that temperature, with no supply axis and nothing to
/// materialize. A temperature step's point and a `.STEP TEMP` family member
/// are both this point, so both are attributed the same way.
pub(super) fn temperature_point(temperature_celsius: f64) -> PreparedPvtPoint {
    PreparedPvtPoint {
        sections: ModelSections::chosen(),
        on_first_sections: true,
        voltage: None,
        supply_source_names: Vec::new(),
        temperature_celsius,
        parameter_overrides: Vec::new(),
        part_names: Vec::new(),
        source_overrides: Vec::new(),
        corner_contract: None,
        run_set_point_key: None,
        corner: None,
        monte_carlo: None,
    }
}

/// The attribution a point's results carry: the model sections, supply and
/// temperature it was solved at, the corner contract that bound its models,
/// whether it is the run's reference point, the design-variable and source
/// values it was solved at — parameters first, then sources, each in the run
/// set's declaration order and exactly as the deck was given them — and the
/// name of the named corner that made it.
pub(super) fn attributed_pvt_point(
    point: &PreparedPvtPoint,
    nominal: bool,
) -> Result<rspice_results::provenance::AnalysisResultPvtPoint, String> {
    use rspice_results::provenance::{AnalysisResultSweptAxis, AnalysisResultSweptValue};
    // A swept part's value is labelled by the part, not by the deck
    // parameter the run wrote it as.
    let swept = |axis, overrides: &[(String, String)]| {
        overrides
            .iter()
            .map(move |(name, value)| AnalysisResultSweptValue {
                axis,
                name: point
                    .part_names
                    .iter()
                    .find(|(deck, _)| deck == name)
                    .map_or_else(|| name.clone(), |(_, shown)| shown.clone()),
                value: value.clone(),
            })
            .collect::<Vec<_>>()
    };
    let mut swept_values = swept(
        AnalysisResultSweptAxis::Parameter,
        &point.parameter_overrides,
    );
    swept_values.extend(swept(
        AnalysisResultSweptAxis::Source,
        &point.source_overrides,
    ));
    rspice_results::provenance::AnalysisResultPvtPoint::new(
        point.sections.words(),
        point.voltage,
        point.temperature_celsius,
        point
            .corner_contract
            .as_ref()
            .map(|contract| contract.digest),
        nominal,
    )?
    .with_swept_values(swept_values)?
    .with_corner(point.corner.clone())
    .map(|attributed| {
        attributed
            .with_trial(point.monte_carlo.as_ref().and_then(|(trial, _)| *trial))
            .reading(point.sections.clone())
    })
}

/// Run a noise analysis at `celsius`. Its card states the temperature it runs
/// at, which is the circuit's; any other analysis is left as it is.
pub(super) fn set_noise_temperature(task: &mut QueuedAnalysis, celsius: f64) {
    use rspice_simulation_contract::config::AnalysisConfig;
    let kelvin = rspice_core::constants::celsius_to_kelvin(celsius);
    if let Some(AnalysisConfig::Noise(config)) = task.config.as_mut() {
        config.temperature_kelvin = kelvin;
    }
    if let AnalysisSpec::Noise { temperature, .. } = &mut task.spec {
        *temperature = kelvin;
    }
}

/// Expand every task that is declared over the run set's PVT points into one
/// prepared task per point.
///
/// Three declarations reach this: an operating point bound to the run-set
/// axis, and the corner run and the temperature step, whose base analysis *is*
/// the thing declared over the points. All expand through the same per-point
/// ingredients — the point's model sections materialized into its own deck,
/// the point recorded on the task so its result can be attributed, and an
/// instance identity derived from the point so two points can never share one.
pub(super) fn expand_pvt_point_tasks(
    tasks: Vec<PreparedTask>,
    pvt_points: &[PreparedPvtPoint],
    point_decks: &PointDecks,
    run_deck: &TaskDeck,
    reference_temperature_celsius: f64,
) -> Result<Vec<PreparedTask>, PreparationError> {
    use rspice_simulation_contract::config::AnalysisConfig;
    use rspice_simulation_contract::config::OpRunPointContext;
    use rspice_simulation_contract::config::OpTemperatureMode;

    let mut expanded = Vec::with_capacity(tasks.len().saturating_add(pvt_points.len()));
    let mut final_task = HashMap::<
        AnalysisInstanceId,
        (
            AnalysisInstanceId,
            ObjectRevision,
            ContentDigest,
            Option<TaskDeck>,
        ),
    >::new();

    for mut prepared in tasks {
        let original_identity = prepared.instance_id;
        prepared.dependencies = prepared
            .dependencies
            .iter()
            .map(|dependency| {
                final_task
                    .get(dependency)
                    .map_or(*dependency, |(identity, _, _, _)| *identity)
            })
            .collect();
        let inherited_op_source_override = prepared
            .dependency_bindings
            .iter()
            .find(|binding| {
                matches!(
                    binding.kind(),
                    ExecutionArtifactKind::DcOperatingPointSeed
                        | ExecutionArtifactKind::QpssState
                        | ExecutionArtifactKind::PeriodicState
                        | ExecutionArtifactKind::HbState
                )
            })
            .and_then(|binding| final_task.get(&binding.producer_instance_id()))
            .map(|(_, _, _, source)| source.clone());
        for binding in &mut prepared.dependency_bindings {
            if let Some((identity, revision, digest, _)) =
                final_task.get(&binding.producer_instance_id())
            {
                binding.rebind_producer(*identity, *revision, *digest);
            }
        }
        if matches!(
            prepared.task.spec,
            AnalysisSpec::Pss {
                method: rspice_simulation_contract::analysis_spec::PssMethod::Shooting,
                ..
            } | AnalysisSpec::Qpss { .. }
                | AnalysisSpec::HarmonicBalance { .. }
                | AnalysisSpec::Hbsp { .. }
                | AnalysisSpec::Hbnoise { .. }
                | AnalysisSpec::Qpac { .. }
                | AnalysisSpec::Qpxf { .. }
                | AnalysisSpec::Qpnoise { .. }
                | AnalysisSpec::Qpsp { .. }
                | AnalysisSpec::Pac
                | AnalysisSpec::Hbac
                | AnalysisSpec::Hbstb { .. }
                | AnalysisSpec::Pxf
                | AnalysisSpec::Pnoise
                | AnalysisSpec::Pstb { .. }
                | AnalysisSpec::Psp { .. }
                | AnalysisSpec::PssSpectrum { .. }
        ) && let Some(source) = inherited_op_source_override
        {
            prepared.executable_netlist_override = source;
        }

        // A deck's temperature step is not one analysis swept along an axis:
        // it is a base analysis solved once per declared point, and
        // collapsing those solves into one scalar per node is what threw the
        // waveforms and the `.MEAS` results away. Each point earns its own task
        // so its result carries its own evidence and the point that produced
        // it.
        //
        // The declaration is no longer solved. Solving it would solve every
        // point a second time, and the family its plot reads is one scalar per
        // node per point — a view over the point results. It stays a task
        // because the run's authenticated receipt is built from this list and
        // the retained results must line up with it one for one; its turn in
        // the queue assembles the family instead of reaching the engine.
        //
        // Its position after the points is load-bearing. Results must remain an
        // exact ordered prefix of the receipt's tasks even when a run is
        // aborted or a task is blocked, and the assembly cannot produce a
        // result until its points have. Any earlier position would leave a hole
        // at the declaration's own index in every partial run.
        //
        // Its points are deliberately not its dependencies. The queue is
        // strictly vector order — a `VecDeque` popped from the front with one
        // task in flight — so the position alone orders it, whereas a
        // dependency edge would skip the family outright the moment a single
        // point failed to converge, which is the point a plot most needs.
        //
        // A dependent of the declaration binds to the last *point*: the
        // assembly produces no execution artifact, and the last point is the
        // task whose completion means the declared space has been solved. That
        // is the same rule the operating-point expansion below applies.
        let declared_point_tasks = match &prepared.task.spec {
            // A parametric run declares a PVT space only when it carries a
            // temperature contract. Without one it steps a design parameter,
            // which the engine sweeps for itself inside a single solve and
            // which is not a condition a specification can be scoped to.
            AnalysisSpec::Parametric => match prepared.task.spec_options.temp.as_ref() {
                Some(contract) => Some(expand_temperature_run_point_tasks(
                    &prepared,
                    contract,
                    run_deck,
                    reference_temperature_celsius,
                )?),
                None => None,
            },
            _ => None,
        };
        if let Some(points) = declared_point_tasks {
            let last = points
                .last()
                .expect("an expansion refuses an empty declared space");
            final_task.insert(
                original_identity,
                (
                    last.instance_id,
                    last.source_revision,
                    last.config_digest,
                    last.executable_netlist_override.clone(),
                ),
            );
            expanded.extend(points);
            expanded.push(prepared);
            continue;
        }

        let Some(base_config) = operating_point_config(&prepared.task.spec) else {
            if matches!(prepared.task.spec, AnalysisSpec::Noise { .. }) {
                set_noise_temperature(&mut prepared.task, reference_temperature_celsius);
                prepared.config_digest = prepared.payload_digest();
            }
            final_task.insert(
                original_identity,
                (
                    original_identity,
                    prepared.source_revision,
                    prepared.config_digest,
                    prepared.executable_netlist_override.clone(),
                ),
            );
            expanded.push(prepared);
            continue;
        };
        if !matches!(base_config.temperature_mode, OpTemperatureMode::RunSet) {
            final_task.insert(
                original_identity,
                (
                    original_identity,
                    prepared.source_revision,
                    prepared.config_digest,
                    prepared.executable_netlist_override.clone(),
                ),
            );
            expanded.push(prepared);
            continue;
        }

        let base_dependencies = prepared.dependencies.clone();
        let original_label = prepared.label.clone();
        let mut previous_point_identity = None;
        for (index, point) in pvt_points.iter().enumerate() {
            let mut point_task = prepared.clone();
            if pvt_points.len() > 1 {
                let derivation = prepared.derive(operating_point_run_point_role(
                    index,
                    pvt_points.len(),
                    point,
                ));
                point_task.adopt_derived_identity(derivation);
            }
            let instance_id = point_task.instance_id;
            point_task.dependencies = base_dependencies.clone();
            if let Some(previous) = previous_point_identity {
                point_task.dependencies.push(previous);
            }

            let mut config = base_config.clone();
            config.temperature_celsius = point.temperature_celsius;
            let own = point_decks.point(index);
            let nominal_supply_voltage = own.nominal_supply_voltage;
            config.run_point = OpRunPointContext {
                index,
                count: pvt_points.len(),
                sections: point.sections.clone(),
                supply_voltage: point.voltage,
                nominal_supply_voltage,
                supply_source_names: point.supply_source_names.clone(),
            };
            point_task.pvt_point = Some(
                attributed_pvt_point(
                    point,
                    point_is_nominal(point, nominal_supply_voltage, reference_temperature_celsius),
                )
                .map_err(|error| {
                    PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Operating-point run point {}/{} cannot be attributed: {error}",
                            index + 1,
                            pvt_points.len()
                        ),
                    )
                })?,
            );
            point_task.executable_netlist_override = own.deck.clone();
            point_task.task.spec = operating_point_spec(&config);
            point_task.task.config = Some(AnalysisConfig::DcOp(config));
            if pvt_points.len() > 1 {
                point_task.label =
                    run_set_point_task_label(&original_label, point, index, pvt_points.len());
            }
            point_task.saved_output_contracts = prepared
                .saved_output_contracts
                .iter()
                .map(|contract| {
                    contract
                        .rebind_analysis(instance_id, &point_task.task.spec)
                        .map_err(|error| {
                            PreparationError::new(
                                PreparationStage::AnalysisPlan,
                                format!(
                                    "Failed to bind saved output to operating-point run point {}/{}: {error}",
                                    index + 1,
                                    pvt_points.len()
                                ),
                            )
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            point_task.config_digest = point_task.payload_digest();
            previous_point_identity = Some(instance_id);
            expanded.push(point_task);
        }
        let final_identity = previous_point_identity.expect("validated PVT point set is non-empty");
        let final_prepared = expanded
            .last()
            .expect("expanded operating-point task retains its final point");
        final_task.insert(
            original_identity,
            (
                final_identity,
                final_prepared.source_revision,
                final_prepared.config_digest,
                final_prepared.executable_netlist_override.clone(),
            ),
        );
    }

    Ok(expanded)
}

pub(super) fn operating_point_config(
    spec: &AnalysisSpec,
) -> Option<rspice_simulation_contract::config::OpConfig> {
    use rspice_simulation_contract::config::OpConfig;

    match spec {
        AnalysisSpec::LegacyDcOp => Some(OpConfig::default()),
        AnalysisSpec::DcOp {
            temperature_mode,
            temperature_celsius,
            initial_guess,
            node_initialization,
            homotopy,
            annotation,
            device_detail,
            save_device_op,
            accuracy,
            selected_devices,
            previous_state,
            violation_devices,
            violation_source_content_digest,
            run_point,
            bias_files,
        } => Some(OpConfig {
            temperature_mode: *temperature_mode,
            temperature_celsius: *temperature_celsius,
            initial_guess: *initial_guess,
            node_initialization: *node_initialization,
            homotopy: *homotopy,
            annotation: *annotation,
            device_detail: *device_detail,
            save_device_op: *save_device_op,
            accuracy: *accuracy,
            selected_devices: selected_devices.clone(),
            previous_state: previous_state.clone(),
            violation_devices: violation_devices.clone(),
            violation_source_content_digest: *violation_source_content_digest,
            run_point: run_point.clone(),
            bias_files: bias_files.clone(),
        }),
        _ => None,
    }
}

pub(super) fn operating_point_spec(
    config: &rspice_simulation_contract::config::OpConfig,
) -> AnalysisSpec {
    AnalysisSpec::DcOp {
        temperature_mode: config.temperature_mode,
        temperature_celsius: config.temperature_celsius,
        initial_guess: config.initial_guess,
        node_initialization: config.node_initialization,
        homotopy: config.homotopy,
        annotation: config.annotation,
        device_detail: config.device_detail,
        save_device_op: config.save_device_op,
        accuracy: config.accuracy,
        selected_devices: config.selected_devices.clone(),
        previous_state: config.previous_state.clone(),
        violation_devices: config.violation_devices.clone(),
        violation_source_content_digest: config.violation_source_content_digest,
        run_point: config.run_point.clone(),
        bias_files: config.bias_files.clone(),
    }
}

/// Check what an operating point keeps of earlier runs against the deck it
/// runs now: `source_digest` and `executable_source` are read only where it
/// keeps something.
pub(super) fn validate_retained_operating_point_contract<'a>(
    task: &QueuedAnalysis,
    source_digest: impl FnOnce() -> ContentDigest,
    executable_source: impl FnOnce() -> std::borrow::Cow<'a, str>,
) -> Result<(), String> {
    let spec_config = operating_point_config(&task.spec);
    let Some(spec_config) = spec_config else {
        return Ok(());
    };
    spec_config.validate_for_execution()?;
    if let Some(previous) = spec_config.previous_state.as_ref()
        && spec_config.initial_guess
            != rspice_simulation_contract::config::OpInitialGuess::PreviousCompatible
        && previous.source_content_digest
            != crate::execution_identity::operating_point_effective_source_digest(
                &executable_source(),
                spec_config.run_point.clone(),
            )
    {
        return Err(
            "the retained previous solution belongs to different executable source content"
                .to_owned(),
        );
    }
    if let Some(soa_source_digest) = spec_config.violation_source_content_digest
        && soa_source_digest != source_digest()
    {
        return Err(
            "the retained SOA violation evidence belongs to different executable source content"
                .to_owned(),
        );
    }
    if let Some(rspice_simulation_contract::config::AnalysisConfig::DcOp(config)) =
        task.config.as_ref()
        && config != &spec_config
    {
        return Err(
            "the operating-point spec and engine configuration carry different contracts"
                .to_owned(),
        );
    }
    Ok(())
}
