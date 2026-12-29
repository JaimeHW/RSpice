mod dc_sweep;
mod dc_tangents;
mod design_gradient;
#[cfg(test)]
mod design_parameter_tests;
#[cfg(test)]
mod expression_value_tests;
mod parameter;
mod refinement;
pub use dc_sweep::DcSweepSensitivityPoint;
use dc_tangents::{
    DcSensitivityDeck, DcSensitivityPointDeck, ONE_SIDED_AGREEMENT, ONE_SIDED_RESOLUTION,
    ObjectiveTangents, ResidualProbeCache, UnknownLayout,
};
pub use design_gradient::{
    DesignParameterTangent, DesignParameterTangents, DesignTangentMethod, DesignVoltageTangents,
    OperatingPointDirection,
};

use super::core::DcOpStartup;
use super::dc::DcOperatingPointState;
use super::progress::StudyProgress;
use super::{Engine, SimulationError};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::sensitivity::{
    AcSensitivity, AcSensitivityDerived, AcSensitivityOutput, AcSensitivityResult, ElementDesc,
    ElementType, Sensitivity, SensitivityAnalysisError, SensitivityAnalyzer, SensitivityResult,
    SensitivityValue,
};
use crate::circuit::DcSourceSweep;
use crate::netlist::{ElementKind, ParametricValue, SourceSpec};
use crate::solver::SimulationResult;
use crate::{CircuitData, Complex64, Netlist, Value};
use rspice_veriloga_runtime::arithmetic::{ArithmeticError, ScaledValue};
use std::collections::{HashMap, HashSet};

impl AcSensitivityOutput {
    fn resolved_dc_drop(&self, drops: &crate::circuit::DcVoltageDrops) -> Option<Value> {
        match self {
            Self::Voltage {
                positive,
                negative: Some(negative),
            } => drops.get(*positive, *negative),
            _ => None,
        }
    }

    pub(in crate::engine) fn dc_observation(
        &self,
        point: &DcOperatingPointState,
    ) -> Result<Value, SimulationError> {
        let value = Engine::dc_sensitivity_output_value(&point.result, self)?;
        Ok(self.resolved_dc_drop(&point.drops).unwrap_or(value))
    }

    // A projected lead has a parameter-dependent selector. Until the
    // tangent and adjoint paths include its direct derivative, differentiate
    // the public observation at each perturbed point.
    fn needs_lead_replay(&self, circuit: &CircuitData) -> bool {
        matches!(self, Self::BranchCurrent(name) if circuit.has_projected_lead(name))
    }
}

fn finite_sensitivity(value: ScaledValue) -> Result<Value, SimulationError> {
    let result = value.binary64();
    if !result.is_finite() || (result == 0.0 && !value.is_zero()) {
        return Err(SimulationError::Circuit(
            "Sensitivity value exceeds finite representable precision".to_owned(),
        ));
    }
    Ok(result)
}

fn sensitivity_ratio(
    numerator: impl Iterator<Item = [ScaledValue; 3]> + Clone,
    denominator: impl Iterator<Item = [ScaledValue; 3]> + Clone,
) -> Result<Value, SimulationError> {
    let result = ScaledValue::sum_triple_products_ratio(numerator, denominator)
        .map_err(|error| SimulationError::Circuit(format!("Sensitivity arithmetic: {error:?}")))?;
    finite_sensitivity(result)
}

/// Derivative of the quadratic interpolant at points[0], for either a
/// central or one-sided stencil. Nonuniform representable spacing is valid.
fn sensitivity_three_point(
    points: [Value; 3],
    values: [Value; 3],
) -> Result<Value, SimulationError> {
    if points.iter().chain(&values).any(|value| !value.is_finite())
        || points[0] == points[1]
        || points[0] == points[2]
        || points[1] == points[2]
    {
        return Err(SimulationError::Circuit(
            "Sensitivity stencil needs three distinct finite coordinates and finite samples"
                .to_owned(),
        ));
    }
    let one = ScaledValue::new(1.0);
    let difference = |left: Value, right: Value| {
        ScaledValue::product_sum(ScaledValue::new(left), one, ScaledValue::new(-right), one)
    };
    let a = difference(points[1], points[0]);
    let b = difference(points[2], points[0]);
    let distance = difference(points[2], points[1]);
    sensitivity_ratio(
        [
            [ScaledValue::new(values[1]), b, b],
            [ScaledValue::new(-values[0]), b, b],
            [ScaledValue::new(-values[2]), a, a],
            [ScaledValue::new(values[0]), a, a],
        ]
        .into_iter(),
        [[a, b, distance]].into_iter(),
    )
}

/// Fatal study failures stop before another perturbation is attempted;
/// recoverable failures can be retried at smaller steps. Only typed domain
/// violations can justify one-sided estimates in the refinement driver.
fn sensitivity_trial<T>(
    sample: Result<T, SimulationError>,
) -> Result<Result<T, SimulationError>, SimulationError> {
    match sample {
        Err(error)
            if !matches!(
                &error,
                SimulationError::Circuit(_)
                    | SimulationError::ParameterDomain(_)
                    | SimulationError::Netlist(_)
                    | SimulationError::Solver(_)
                    | SimulationError::ConvergenceFailed(_)
                    | SimulationError::ContinuationFailed(_)
                    | SimulationError::MixedConvergenceFailed { .. }
            ) =>
        {
            Err(error)
        }
        sample => Ok(sample),
    }
}

#[derive(Debug, Clone, Copy)]
enum AcSensitivityElementField {
    ResistorValue,
    CapacitorValue,
    InductorValue,
    JilesAthertonValue,
    VcvsGain,
    CccsGain,
    VccsTransconductance,
    CcvsTransresistance,
    SourceMultiplicity,
    BehavioralTc1,
    BehavioralTc2,
    TransmissionZ0,
    TransmissionDelay,
    TransmissionFrequency,
    TransmissionLength,
    Coupling,
}

#[derive(Debug, Clone)]
enum AcSensitivityLocation {
    ElementField {
        element_index: usize,
        field: AcSensitivityElementField,
    },
    ElementParameter {
        element_index: usize,
        parameter_index: usize,
    },
    ElementNamedParameter {
        element_index: usize,
        parameter: String,
    },
    ElementVectorParameter {
        element_index: usize,
        parameter_index: usize,
        entry_index: usize,
    },
    /// A value the line of a Verilog-A instance gives one of its parameters.
    ModuleParameter {
        element_index: usize,
        parameter_index: usize,
    },
    /// One element of a parameter array the line of a Verilog-A instance gives.
    ModuleArrayElement {
        element_index: usize,
        parameter_index: usize,
        entry_index: usize,
    },
    ElementNamedVectorParameter {
        element_index: usize,
        parameter: String,
        entry_index: usize,
        resolved_values: Vec<Value>,
    },
    SourceDc {
        element_index: usize,
    },
    SourceAcMagnitude {
        element_index: usize,
    },
    SourceAcPhaseDegrees {
        element_index: usize,
    },
    ModelParameter {
        model_index: usize,
        parameter: String,
    },
    ModelVectorParameter {
        model_index: usize,
        parameter_index: usize,
        entry_index: usize,
    },
    ModelNamedVectorParameter {
        model_index: usize,
        parameter: String,
        entry_index: usize,
        resolved_values: Vec<Value>,
    },
    /// A root-scope `.PARAM`/`.GLOBAL_PARAM` of the authored deck.
    ///
    /// A design parameter is not a field of any element, so it is never
    /// stamped into a perturbed circuit the way the locations above are. It is
    /// differentiated by replaying the deck with the parameter moved, which is
    /// what makes the derivative total: every parameter defined from it moves
    /// with it.
    DesignParameter {
        name: String,
    },
}

/// The design-parameter namespace prefix of a `.SENS` filter item.
///
/// A filter addresses the design parameters if and only if it begins with this
/// literal; the remainder is a glob over parameter names. A filter without it
/// never selects a design parameter — not `*`, and not `R*` beside a
/// `.param rload`.
const DESIGN_PARAMETER_FILTER_PREFIX: &str = "PARAM:";

/// The glob a filter applies to design-parameter names, if it names them.
fn design_parameter_filter_glob(filter: &str) -> Option<&str> {
    let (prefix, glob) = filter.split_at_checked(DESIGN_PARAMETER_FILTER_PREFIX.len())?;
    prefix
        .eq_ignore_ascii_case(DESIGN_PARAMETER_FILTER_PREFIX)
        .then_some(glob)
}

/// One design parameter's probe response: the nominal trace the computation
/// observed and the derivative taken at it, one entry per frequency (one entry
/// with a zero imaginary part for a DC study).
#[derive(Debug, Clone)]
struct DesignParameterResponse {
    nominal: Vec<Complex64>,
    derivative: Vec<Complex64>,
}

#[derive(Debug, Clone)]
struct AcSensitivityTarget {
    vector_name: String,
    element: String,
    element_type: ElementType,
    parameter: String,
    nominal_value: Value,
    location: AcSensitivityLocation,
}

/// The nominal values a sweep point holds apart from the deck its
/// [`DcSensitivityDeck`] rows were read from.
#[derive(Clone, Copy, Default)]
pub(super) struct MovedNominals<'a> {
    /// The source the sweep moves, and the value it moved it to.
    pub(super) swept_source: Option<(&'a str, Value)>,
    /// The root sources a swept parameter moved, and the DC value each
    /// holds at this point.
    pub(super) sources: &'a [(String, Value)],
    /// The swept parameter, and its value at this point.
    pub(super) parameter: Option<(&'a str, Value)>,
}

/// Which override of a replay is followed through the deck, and how: its
/// direction (the derivative every reader carries) or its reach (the cards
/// and elements that read it).
#[derive(Clone, Copy, Default)]
pub(super) struct ReplayCapture<'a> {
    pub(super) direction: Option<&'a str>,
    pub(super) reach: Option<&'a str>,
    pub(super) temperature: super::core::ReplayTemperature,
}

impl Engine {
    pub(in crate::engine) fn collect_sensitivity_elements(
        circuit: &CircuitData,
    ) -> Vec<ElementDesc> {
        let mut elements = Vec::new();

        for (idx, stamp) in circuit.resistors.stamps.iter().enumerate() {
            let name = circuit
                .resistors
                .names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("R{}", idx + 1));
            let g = circuit
                .resistors
                .small_signal_conductances
                .get(idx)
                .copied()
                .unwrap_or_else(|| {
                    circuit
                        .resistors
                        .conductances
                        .get(idx)
                        .copied()
                        .unwrap_or(0.0)
                });
            if !g.is_finite() || g == 0.0 || circuit.is_translated_code_model_element(&name) {
                continue;
            }

            elements.push(ElementDesc::resistor(
                &name,
                Self::optional_system_index(stamp.pp.row),
                Self::optional_system_index(stamp.nn.row),
                1.0 / g,
            ));
        }

        for (idx, name) in circuit.resistor_branches.names.iter().enumerate() {
            let resistance = circuit.resistor_branches.small_signal_resistances[idx];
            let branch = circuit.resistor_branches.branch_indices[idx];
            if !resistance.is_finite()
                || branch == 0
                || circuit.is_translated_code_model_element(name)
            {
                continue;
            }
            let mut element = ElementDesc::resistor(
                name,
                Self::optional_system_index(circuit.resistor_branches.node_pos[idx]),
                Self::optional_system_index(circuit.resistor_branches.node_neg[idx]),
                resistance,
            );
            element.branch_index = Some(circuit.get_branch_matrix_index(branch) - 1);
            elements.push(element);
        }

        for idx in 0..circuit.current_sources.names.len() {
            let name = circuit.current_sources.names[idx].clone();
            let value = circuit.current_sources.dc_values[idx];
            if !value.is_finite() || circuit.is_translated_code_model_element(&name) {
                continue;
            }

            elements.push(ElementDesc::current_source(
                &name,
                Self::optional_system_index(circuit.current_sources.node_pos[idx]),
                Self::optional_system_index(circuit.current_sources.node_neg[idx]),
                value,
            ));
        }

        for idx in 0..circuit.voltage_sources.names.len() {
            let name = circuit.voltage_sources.names[idx].clone();
            let value = circuit.voltage_sources.dc_values[idx];
            let branch_ordinal = circuit.voltage_sources.branch_indices[idx];
            if !value.is_finite()
                || branch_ordinal == 0
                || circuit.is_part_tie(idx)
                || circuit.is_translated_code_model_element(&name)
            {
                continue;
            }

            elements.push(ElementDesc::voltage_source(
                &name,
                Self::optional_system_index(circuit.voltage_sources.node_pos[idx]),
                Self::optional_system_index(circuit.voltage_sources.node_neg[idx]),
                circuit.get_branch_matrix_index(branch_ordinal) - 1,
                value,
            ));
        }

        elements
    }

    /// Run DC operating-point sensitivity using the linearized MNA system.
    /// Slopes use effective resistance after scaling and temperature adjustment
    /// (see [`Self::run_sensitivity_dc_complete_with_abort`] for authored resistor fields).
    pub fn run_sensitivity_linearized(
        &self,
        netlist: &Netlist,
        output_pos: usize,
        output_neg: Option<usize>,
    ) -> Result<SensitivityResult, SimulationError> {
        self.run_sensitivity_linearized_with_abort(netlist, output_pos, output_neg, &NoAbort)
    }

    /// Run adjoint DC sensitivity with cooperative cancellation of its
    /// operating-point solve.
    /// Slopes use effective resistance (see [`Self::run_sensitivity_dc_complete_with_abort`]
    /// for authored resistor fields).
    pub fn run_sensitivity_linearized_with_abort(
        &self,
        netlist: &Netlist,
        output_pos: usize,
        output_neg: Option<usize>,
        abort: &dyn AbortSignal,
    ) -> Result<SensitivityResult, SimulationError> {
        let progress = StudyProgress::new(abort)?;
        let setup = progress.stage(0.0, 0.2);
        let abort: &dyn AbortSignal = &setup;
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;

        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Sens)?;
        Self::validate_sensitivity_node("output", output_pos, circuit.num_nodes())?;
        if let Some(output_neg) = output_neg {
            Self::validate_sensitivity_node("reference", output_neg, circuit.num_nodes())?;
        }
        let matrix_size = circuit.small_signal_matrix_size();
        engine.ensure_result_shape(matrix_size, matrix_size.saturating_mul(4).saturating_add(1))?;
        progress.report(0.2)?;
        let bias = progress.stage(0.2, 0.6);
        let abort: &dyn AbortSignal = &bias;

        // The adjoint form reads the Jacobian at the held equilibrium (S9).
        let super::small_signal_bias::SmallSignalBias {
            mut circuit,
            matrix,
            bias: dc_solution,
        } = engine.prepare_small_signal_bias(
            netlist,
            Some(circuit),
            super::CapabilityAnalysis::Sens,
            0,
            super::small_signal_bias::BiasSource::OperatingPoint,
            abort,
        )?;
        let drops = circuit.dc_voltage_drops(&dc_solution);
        circuit.linearize_the_operating_point();
        progress.report(0.6)?;
        let derivatives = progress.stage(0.6, 0.95);
        let abort: &dyn AbortSignal = &derivatives;

        let mut small_signal =
            Self::try_build_small_signal_ac_matrix(&circuit, &matrix, &dc_solution, 0.0)?;
        // DC tangents carry the same junction shunts as the bias solve.
        // Restore only the branches excluded from the AC operator.
        for jfet in &circuit.jfets {
            if let Some((p, n, g)) = jfet.dc_only_gate_shunt(&dc_solution) {
                Self::stamp_real_two_terminal(&mut small_signal, p, n, g);
            }
        }
        for vdmos in &circuit.vdmoses.devices {
            if let Some(branches) = vdmos.dc_only_gmin_branches() {
                for (p, n, g) in branches {
                    Self::stamp_real_two_terminal(&mut small_signal, p, n, g);
                }
            }
        }
        for mos in &circuit.mosfets.devices {
            mos.stamp_dc_channel_correction(&dc_solution, |row, col, v| {
                small_signal.add_real(row, col, v)
            })
            .map_err(SimulationError::Circuit)?;
        }
        let elements = Self::collect_sensitivity_elements(&circuit);
        if elements.is_empty() {
            return Err(SimulationError::Circuit(
                "Sensitivity analysis found no eligible linear elements or independent sources"
                    .to_string(),
            ));
        }
        engine.ensure_result_values(elements.len().saturating_mul(3).saturating_add(1))?;

        let output_index = Self::optional_system_index(output_pos);
        let reference_index = output_neg.and_then(Self::optional_system_index);
        let mut observation = vec![Complex64::new(0.0, 0.0); matrix_size];
        if let Some(output_index) = output_index {
            observation[output_index] = Complex64::new(1.0, 0.0);
        }
        if let Some(reference) = reference_index {
            observation[reference] -= Complex64::new(1.0, 0.0);
        }
        let mut complex_adjoint = Vec::with_capacity(matrix_size);
        small_signal
            .solve_transpose_into(&observation, &mut complex_adjoint)
            .map_err(SimulationError::Solver)?;
        drop(observation);
        let mut adjoint = Vec::with_capacity(matrix_size);
        for &value in &complex_adjoint {
            let imaginary_tolerance = 64.0 * Value::EPSILON * value.re.abs().max(1.0);
            if !value.re.is_finite()
                || !value.im.is_finite()
                || value.im.abs() > imaginary_tolerance
            {
                return Err(SimulationError::Circuit(
                    "DC sensitivity sparse adjoint produced a non-real or non-finite value"
                        .to_string(),
                ));
            }
            adjoint.push(value.re);
        }

        let output_value = drops.voltage(&dc_solution, output_pos, output_neg.unwrap_or(0));
        let output_name = Self::sensitivity_output_name(
            &AcSensitivityOutput::Voltage {
                positive: output_pos,
                negative: output_neg,
            },
            |node| circuit.node_name_by_id(node),
        )?;
        let analyzer =
            SensitivityAnalyzer::with_precomputed_adjoint(dc_solution, adjoint, elements).ok_or(
                SimulationError::Solver(crate::solver::SolverError::SingularMatrix),
            )?;
        let result = analyzer
            .build_result_with_abort(&output_name, output_value, abort, |p, n| {
                // This API observes a node pair, so no branch row is driven
                // on the right-hand side of the transposed system.
                let adjoint =
                    if super::transfer::cancellation(complex_adjoint[p], complex_adjoint[n]) {
                        super::transfer::adjoint_branch_drop(
                            &small_signal,
                            &circuit,
                            [p, n],
                            &complex_adjoint,
                            &[],
                        )
                        .map(|drop| drop.re)
                    } else {
                        None
                    };
                (drops.get(p + 1, n + 1), adjoint)
            })
            .map_err(|error| match error {
                SensitivityAnalysisError::Aborted => SimulationError::Aborted,
            })?
            .ok_or(SimulationError::Solver(
                crate::solver::SolverError::SingularMatrix,
            ))?;
        progress.complete(result)
    }

    /// The capability gate for the perturbation (complete) forms, which solve
    /// through the operating-point and AC entries and so would otherwise be
    /// gated, if at all, under those analyses' names.
    fn ensure_sensitivity_capability(
        &self,
        flat: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let circuit = self
            .resolved_for_netlist(flat)
            .build_circuit_with_abort(flat, abort)?;
        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Sens)
    }

    fn validate_sensitivity_node(
        role: &str,
        node: usize,
        num_nodes: usize,
    ) -> Result<(), SimulationError> {
        if node > num_nodes {
            return Err(SimulationError::Circuit(format!(
                "Sensitivity {role} node {node} is outside circuit node range 0..={num_nodes}"
            )));
        }
        Ok(())
    }

    /// Clone a netlist with parameter overrides applied.
    ///
    /// Returns the materialized netlist and the number of substitutions made, so a
    /// caller can tell "applied nothing" from "applied everything".
    pub fn create_perturbed_netlist_multi(
        netlist: &Netlist,
        overrides: &[(String, Value)],
    ) -> Result<(Netlist, usize), SimulationError> {
        Self::create_perturbed_netlist_multi_with_abort(netlist, overrides, &NoAbort)
    }

    pub(crate) fn create_perturbed_netlist_multi_with_abort(
        netlist: &Netlist,
        overrides: &[(String, Value)],
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        Self::create_perturbed_netlist_multi_with_limits_and_abort(
            netlist,
            overrides,
            crate::resource::ResourceLimits::default(),
            abort,
        )
    }

    #[cfg(test)]
    pub(crate) fn create_perturbed_netlist_with_limits_and_abort(
        netlist: &Netlist,
        param_name: &str,
        param_value: Value,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        Self::create_perturbed_netlist_multi_with_limits_and_abort(
            netlist,
            &[(param_name.to_ascii_uppercase(), param_value)],
            resource_limits,
            abort,
        )
    }

    /// Materialize parameter overrides using the caller's resource policy and
    /// cancellation signal. This preserves the original elaboration context.
    pub fn create_perturbed_netlist_multi_with_limits_and_abort(
        netlist: &Netlist,
        overrides: &[(String, Value)],
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        Self::replay_parameter_overrides(netlist, overrides, None, resource_limits, abort)
    }

    pub(super) fn replay_parameter_overrides(
        netlist: &Netlist,
        overrides: &[(String, Value)],
        direction: Option<&str>,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        Self::replay_parameter_overrides_with_seed(
            netlist,
            overrides,
            ReplayCapture {
                direction,
                ..Default::default()
            },
            None,
            resource_limits,
            abort,
        )
    }

    /// A design derivative moves only the requested coordinate. If the run
    /// pins TEMP, keep the value used for the nominal deck's eager bindings
    /// in both the directed replay and the numerical trials.
    fn replay_design_parameters(
        &self,
        netlist: &Netlist,
        overrides: &[(String, Value)],
        direction: Option<&str>,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        let capture = ReplayCapture {
            direction,
            temperature: self.replay_temperature(netlist, None),
            ..Default::default()
        };
        Self::replay_parameter_overrides_with_seed(
            netlist,
            overrides,
            capture,
            None,
            resource_limits,
            abort,
        )
    }

    /// Bind a sweep point at its physical temperature. The first DC point
    /// can also observe which cards and elements read the swept parameter.
    pub(super) fn replay_sweep_parameters(
        &self,
        netlist: &Netlist,
        overrides: &[(String, Value)],
        reach: Option<&str>,
        statistical_seed: Option<u64>,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        Self::replay_parameter_overrides_with_seed(
            netlist,
            overrides,
            ReplayCapture {
                direction: None,
                reach,
                temperature: self.replay_temperature(netlist, None),
            },
            statistical_seed,
            self.config.resource_limits,
            abort,
        )
    }

    /// Replay the deck with overrides, drawing from `statistical_seed` when
    /// given and from the netlist's own stream otherwise.
    pub(super) fn replay_parameter_overrides_with_seed(
        netlist: &Netlist,
        overrides: &[(String, Value)],
        capture: ReplayCapture<'_>,
        statistical_seed: Option<u64>,
        resource_limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(Netlist, usize), SimulationError> {
        let ReplayCapture {
            direction,
            reach,
            temperature,
        } = capture;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut override_map: HashMap<String, Value> = HashMap::new();
        for (index, (name, value)) in overrides.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Parameter override '{name}' must be finite"
                )));
            }
            override_map.insert(name.to_ascii_uppercase(), *value);
        }

        let mut ordered_overrides: Vec<(String, Value)> = override_map.into_iter().collect();
        ordered_overrides.sort_by(|a, b| a.0.cmp(&b.0));

        let mut param_overrides = Vec::new();
        let mut device_overrides = Vec::new();
        for (index, (name, value)) in ordered_overrides.into_iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if let Some((device_name, param_name)) = Self::split_device_parameter_override(&name) {
                device_overrides.push((device_name, param_name, value));
            } else {
                param_overrides.push((name, value));
            }
        }

        let mut retained_parameters = netlist.ast_overlay().parameters.clone();
        // A fixed host ambient selects the device temperature. Only a
        // physical TEMP coordinate replaces an authored parameter binding.
        retained_parameters.extend(param_overrides.iter().cloned());
        let effective_overrides: Vec<_> = retained_parameters
            .iter()
            .map(|(name, value)| crate::netlist::ParameterOverride {
                name: name.clone(),
                value: *value,
                global: !netlist.params.has_parameter_binding(name)
                    && netlist.params.has_any_parameter_binding(name),
                direction: direction.is_some_and(|target| name.eq_ignore_ascii_case(target)),
                reach: reach.is_some_and(|target| name.eq_ignore_ascii_case(target)),
            })
            .collect();
        // A netlist with its source is replayed from it, and a copy with the
        // overrides set in place is then needed only to check the device
        // overrides against the netlist as it stands before the replay.
        let mut perturbed = (netlist.source_text.is_none() || !device_overrides.is_empty())
            .then(|| netlist.clone());
        if let Some(perturbed) = &mut perturbed {
            if let Some(seed) = statistical_seed {
                perturbed.params.set_random_seed(seed);
            }
            if let Some(celsius) = temperature.fixed {
                perturbed.options.temp = Some(celsius);
                perturbed.params.set_temperature_defaults(celsius);
            }
            for (index, parameter) in effective_overrides.iter().enumerate() {
                if index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if parameter.global {
                    perturbed
                        .params
                        .set_global(&parameter.name, parameter.value);
                } else {
                    perturbed.params.set(&parameter.name, parameter.value);
                }
            }
            perturbed.retain_overlay_parameters(retained_parameters.clone());
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::NetlistBytes,
            netlist.retained_source_bytes_with_parameters(&retained_parameters),
            resource_limits.max_netlist_bytes,
        )?;
        let applied_device_overrides = match &mut perturbed {
            Some(perturbed) => Self::apply_device_parameter_overrides_with_abort(
                perturbed,
                &device_overrides,
                abort,
            )?,
            None => 0,
        };

        // Identity comes from the resolved environment. Source occurrences
        // cannot distinguish dependencies, included definitions or zero influence.
        let defined_parameters = param_overrides
            .iter()
            .filter(|(name, _)| netlist.params.has_any_parameter_binding(name))
            .count();
        let Some(source) = &netlist.source_text else {
            let perturbed = perturbed.expect("a netlist without its source is copied");
            return Ok((perturbed, defined_parameters + applied_device_overrides));
        };
        let parse_options = crate::netlist::NetlistParseOptions {
            explicit_search_paths_only: netlist.ast_overlay().explicit_search_paths_only,
            default_temperature: temperature
                .fixed
                .map(crate::netlist::DefaultTemperature::fixed_for_run)
                .transpose()
                .map_err(|error| SimulationError::Circuit(error.to_string()))?
                .or(netlist.ast_overlay().default_temperature)
                .or(temperature.fallback),
            retain_control_script: netlist.control_script.is_some(),
            statistical_mode: netlist.params.statistical_mode(),
            statistical_seed: Some(statistical_seed.unwrap_or(netlist.params.random().seed())),
            expression_dialect: netlist.ast_overlay().caller_expressions,
            spice_dialect: netlist.ast_overlay().caller_dialect,
            spice_profile: netlist.ast_overlay().caller_profile,
            parameter_redefinition_policy: netlist.params.parameter_redefinition_policy(),
            parameter_redefinition_diagnostic_policy: netlist
                .params
                .parameter_redefinition_diagnostic_policy(),
            resource_limits,
            skip_unreferenced_models: netlist.skips_unreferenced_models(),
            read_as_include: false,
        };
        let mut reparsed = netlist
            .replay_root_source_with_parameter_overrides_and_abort(
                source,
                parse_options,
                &effective_overrides,
                abort,
            )
            .map_err(|error| match error {
                crate::netlist::ParseWithAbortError::Aborted => SimulationError::Aborted,
                crate::netlist::ParseWithAbortError::Parse(
                    crate::netlist::ParseError::ResourceLimit(error),
                ) => SimulationError::ResourceLimit(error),
                crate::netlist::ParseWithAbortError::Parse(error) => {
                    SimulationError::Netlist(format!(
                        "Failed to reparse netlist for parameter override set {:?}: {}",
                        param_overrides, error
                    ))
                }
            })?;
        Self::reapply_ast_overlay_with_abort(&mut reparsed, netlist.ast_overlay(), abort)?;
        reparsed.retain_overlay_parameters(retained_parameters);
        // API callers can bind a statistical plan after parsing a plain deck.
        // In that case there is no statistics block for replay to recover.
        if reparsed.spectre_statistics == Default::default() {
            reparsed
                .spectre_statistics
                .clone_from(&netlist.spectre_statistics);
        }
        // Parameter replay changes this trial's equations, not its random coordinate.
        reparsed.spectre_statistical_coordinate = netlist.spectre_statistical_coordinate.clone();
        let applied_device_overrides = Self::apply_device_parameter_overrides_with_abort(
            &mut reparsed,
            &device_overrides,
            abort,
        )?;

        Ok((reparsed, defined_parameters + applied_device_overrides))
    }

    fn split_device_parameter_override(name: &str) -> Option<(String, String)> {
        let (device_name, param_name) = name.rsplit_once(':')?;
        let device_name = device_name.trim();
        let param_name = param_name.trim();
        (!device_name.is_empty() && !param_name.is_empty())
            .then(|| (device_name.to_string(), param_name.to_string()))
    }

    pub(super) fn apply_device_parameter_overrides_with_abort(
        netlist: &mut Netlist,
        overrides: &[(String, String, Value)],
        abort: &dyn AbortSignal,
    ) -> Result<usize, SimulationError> {
        for (index, (device_name, param_name, value)) in overrides.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            Self::apply_step_target(
                netlist,
                crate::netlist::StepTarget::Device,
                device_name,
                Some(param_name),
                *value,
            )?;
        }
        Ok(overrides.len())
    }

    pub(super) fn reapply_ast_overlay_with_abort(
        netlist: &mut Netlist,
        overlay: &crate::netlist::NetlistAstOverlay,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if let Some(options) = &overlay.control_options {
            super::control::apply_runtime_options(&mut netlist.options, options);
        }
        if let Some((saves, requests)) = &overlay.output_selection {
            netlist.override_output_selection(saves.clone(), requests.clone());
        }
        for (device_name, waveform) in &overlay.device_waveforms {
            let element = netlist
                .elements
                .iter_mut()
                .find(|element| element.name.eq_ignore_ascii_case(device_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "retained waveform of '{device_name}' no longer resolves after source replay"
                    ))
                })?;
            Self::set_source_waveform(element, waveform.clone())?;
        }
        for (index, ((device_name, parameter_name), value)) in
            overlay.device_parameters.iter().enumerate()
        {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if device_name.contains(':') {
                Self::apply_hierarchical_device_step_value(
                    netlist,
                    device_name,
                    Some(parameter_name),
                    *value,
                )?;
                continue;
            }
            let element = netlist
                .elements
                .iter_mut()
                .find(|element| element.name.eq_ignore_ascii_case(device_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "retained device override '{}:{}' no longer resolves after source replay",
                        device_name, parameter_name
                    ))
                })?;
            // A .DC source binding can add a DC component to a purely AC
            // or transient card. Ordinary .STEP validation still runs when
            // a device parameter is first set.
            let multiplier = element.current_source_multiplier();
            if parameter_name == "DC"
                && let ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) =
                    &mut element.kind
            {
                spec.set_dc_value(*value * multiplier);
            } else {
                Self::apply_device_step_value(element, Some(parameter_name), *value)?;
            }
        }
        for ((model_name, parameter_name), value) in &overlay.model_parameters {
            let model = netlist
                .models
                .iter_mut()
                .find(|model| model.name.eq_ignore_ascii_case(model_name))
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "retained model override '{model_name}:{parameter_name}' no longer resolves after source replay"
                    ))
                })?;
            Self::apply_model_step_value(model, parameter_name, *value);
        }
        netlist.replace_ast_overlay(overlay.clone());
        Ok(())
    }

    fn validate_parameter_sensitivity_inputs(
        param_value: Value,
        delta: Option<Value>,
    ) -> Result<(), SimulationError> {
        if !param_value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Sensitivity param_value must be finite, got {param_value}"
            )));
        }
        if let Some(delta) = delta
            && (!delta.is_finite() || delta <= 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "Sensitivity delta must be a positive finite number, got {delta}"
            )));
        }
        Ok(())
    }

    fn sensitivity_step(
        param_value: Value,
        delta: Option<Value>,
    ) -> Result<Value, SimulationError> {
        Self::validate_parameter_sensitivity_inputs(param_value, delta)?;
        // A dimensionful floor can exceed the entire nominal value (for
        // example a 100 fF capacitance) and cross its physical domain.
        let h = delta.unwrap_or_else(|| Self::relative_sensitivity_step(param_value, 1e-12));
        let lower = param_value - h;
        let upper = param_value + h;
        if !(lower.is_finite() && lower < param_value || upper.is_finite() && upper > param_value) {
            return Err(SimulationError::Circuit(
                "Sensitivity perturbations must be distinct, finite, representable values around the nominal parameter".to_owned(),
            ));
        }
        Ok(h)
    }

    fn relative_sensitivity_step(nominal: Value, zero_scale: Value) -> Value {
        if nominal == 0.0 {
            zero_scale
        } else {
            let magnitude = nominal.abs();
            let upward = magnitude.next_up();
            let ulp = if upward.is_finite() {
                upward - magnitude
            } else {
                magnitude - magnitude.next_down()
            };
            // Leave enough distinct coordinates for a coarse and refined
            // stencil, including at subnormal and maximum finite values.
            (magnitude * 1e-3).max(8.0 * ulp)
        }
    }

    /// Run sensitivity analysis
    ///
    /// Computes dVout/dparam using captured analytic derivatives when available,
    /// or finite-difference refinement otherwise.
    /// Useful for design optimization and tolerance analysis.
    /// A defined parameter may have zero influence on the selected output.
    /// `delta` is an initial step; calibration may enlarge it to resolve probe changes.
    pub fn run_sensitivity(
        &self,
        netlist: &Netlist,
        output_node: usize,
        param_name: &str,
        param_value: Value,
        delta: Option<Value>,
    ) -> Result<Value, SimulationError> {
        self.run_sensitivity_with_abort(
            netlist,
            output_node,
            param_name,
            param_value,
            delta,
            &NoAbort,
        )
    }

    /// Run parameter DC sensitivity with cooperative cancellation.
    #[allow(clippy::too_many_arguments)]
    pub fn run_sensitivity_with_abort(
        &self,
        netlist: &Netlist,
        output_node: usize,
        param_name: &str,
        param_value: Value,
        delta: Option<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<Value, SimulationError> {
        self.run_output_sensitivity_with_abort(
            netlist,
            AcSensitivityOutput::Voltage {
                positive: output_node,
                negative: None,
            },
            param_name,
            param_value,
            delta,
            &mut 0,
            abort,
        )
    }

    /// Differentiate a DC voltage or branch-current probe with respect to an authored design parameter.
    /// Qualified linear circuits use captured field derivatives and a sparse
    /// adjoint. Other circuits replay expressions through the refinement driver.
    /// `runs` includes prior study runs and each nominal or refinement run.
    /// `delta` sets the initial step when refinement is needed.
    #[allow(clippy::too_many_arguments)]
    pub fn run_output_sensitivity_with_abort(
        &self,
        netlist: &Netlist,
        output: AcSensitivityOutput,
        param_name: &str,
        param_value: Value,
        delta: Option<Value>,
        runs: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<Value, SimulationError> {
        let progress = StudyProgress::new(abort)?;
        Self::validate_parameter_sensitivity_inputs(param_value, delta)?;
        progress.report(0.05)?;
        let work = progress.stage(0.05, 0.95);
        let abort: &dyn AbortSignal = &work;
        let response = self.design_parameter_derivatives(
            netlist,
            &output,
            param_name,
            param_value,
            None,
            delta,
            runs,
            abort,
        )?;
        progress.report(0.95)?;
        progress.complete(response.derivative[0].re)
    }

    /// Run AC sensitivity analysis for a parameter across frequencies.
    ///
    /// Differentiates the complex output voltage, then projects that derivative
    /// onto the nominal output phasor to compute d|Vout|/dp. A zero nominal
    /// output with a nonzero complex derivative has no magnitude derivative;
    /// this numeric-only API returns a diagnostic in that case.
    pub fn run_sensitivity_ac(
        &self,
        netlist: &Netlist,
        output_node: usize,
        param_name: &str,
        param_value: Value,
        frequencies: &[Value],
        delta: Option<Value>,
    ) -> Result<Vec<Value>, SimulationError> {
        self.run_sensitivity_ac_with_abort(
            netlist,
            output_node,
            param_name,
            param_value,
            frequencies,
            delta,
            &NoAbort,
        )
    }

    /// Run parameter AC sensitivity with cooperative cancellation.
    #[allow(clippy::too_many_arguments)]
    pub fn run_sensitivity_ac_with_abort(
        &self,
        netlist: &Netlist,
        output_node: usize,
        param_name: &str,
        param_value: Value,
        frequencies: &[Value],
        delta: Option<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let progress = StudyProgress::new(abort)?;
        let work = progress.stage(0.0, 0.95);
        let abort: &dyn AbortSignal = &work;
        let result = self.run_output_sensitivity_ac_with_abort(
            netlist,
            AcSensitivityOutput::Voltage {
                positive: output_node,
                negative: None,
            },
            param_name,
            param_value,
            frequencies,
            delta,
            &mut 0,
            abort,
        )?
        .into_iter()
        .zip(frequencies)
        .map(|(value, frequency)| {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            match value {
                SensitivityValue::Available(value) => Ok(value),
                SensitivityValue::Unavailable { unavailable } => Err(SimulationError::Circuit(format!(
                    "AC output-magnitude sensitivity to parameter '{param_name}' at {frequency} Hz is unavailable ({})",
                    unavailable.as_str()
                ))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
        progress.complete(result)
    }

    /// Differentiate AC probe magnitude with respect to an authored design parameter.
    /// Undefined or unrepresentable magnitudes retain their explicit reason per point.
    /// Qualified linear circuits use captured field derivatives and a sparse
    /// adjoint. Other circuits replay expressions through the refinement driver.
    /// `runs` includes prior study runs and each nominal or refinement run.
    /// `delta` sets the initial step when refinement is needed.
    #[allow(clippy::too_many_arguments)]
    pub fn run_output_sensitivity_ac_with_abort(
        &self,
        netlist: &Netlist,
        output: AcSensitivityOutput,
        param_name: &str,
        param_value: Value,
        frequencies: &[Value],
        delta: Option<Value>,
        runs: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<SensitivityValue<Value>>, SimulationError> {
        let progress = StudyProgress::new(abort)?;
        Self::validate_parameter_sensitivity_inputs(param_value, delta)?;
        super::ac::validate_ac_frequencies(frequencies)?;
        progress.report(0.05)?;
        let work = progress.stage(0.05, 0.9);
        let abort: &dyn AbortSignal = &work;
        let response = self.design_parameter_derivatives(
            netlist,
            &output,
            param_name,
            param_value,
            Some(frequencies),
            delta,
            runs,
            abort,
        )?;
        progress.report(0.9)?;
        let result =
            Self::project_parameter_magnitude(&response.nominal, response.derivative, abort)?;
        progress.complete(result)
    }

    /// Differentiate one probe with respect to one authored design parameter.
    ///
    /// This is the one design-parameter computation in the engine: the
    /// single-parameter primitives above are wrappers around it, and the
    /// complete `.SENS` entries call it for every `PARAM:` row a card selects.
    /// A qualified linear circuit takes the exact path — the parser's captured
    /// expression derivatives contracted with one transpose solve per
    /// frequency; everything else replays the deck through the shared
    /// refinement driver. The derivative is TOTAL: replaying moves every
    /// parameter defined from this one.
    ///
    /// The nominal probe trace is returned beside the derivative because the
    /// two paths obtain it differently (the exact path from its own build, the
    /// refinement path from the replay at the requested coordinate) and the
    /// single-parameter AC primitive projects magnitude against exactly the
    /// one its own path produced. A complete study normalizes against its own
    /// nominal instead, so that one study has one operating point.
    #[allow(clippy::too_many_arguments)]
    fn design_parameter_derivatives(
        &self,
        netlist: &Netlist,
        output: &AcSensitivityOutput,
        name: &str,
        value: Value,
        frequencies: Option<&[Value]>,
        delta: Option<Value>,
        runs: &mut usize,
        abort: &dyn AbortSignal,
    ) -> Result<DesignParameterResponse, SimulationError> {
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        if let Some((nominal, derivative)) = self.linear_parameter_sensitivity(
            netlist,
            output,
            name,
            value,
            frequencies,
            runs,
            abort,
        )? {
            return Ok(DesignParameterResponse {
                nominal,
                derivative,
            });
        }
        let h = Self::sensitivity_step(value, delta)?;
        *runs = runs.saturating_add(1);
        self.ensure_batch_runs(*runs)?;
        // Replay at every coordinate, including the requested nominal value:
        // it need not equal the value originally authored in the netlist.
        // Retain only this probe between runs, not every node's traces.
        let evaluate = |candidate| {
            let (perturbed, references) = self.replay_design_parameters(
                netlist,
                &[(name.to_ascii_uppercase(), candidate)],
                None,
                self.config.resource_limits,
                abort,
            )?;
            if references == 0 {
                return Err(SimulationError::Circuit(format!(
                    "Parameter '{name}' is not bound to any netlist expression"
                )));
            }
            match frequencies {
                None => {
                    let point = self.run_dc_op_state_with_startup_and_abort(
                        &perturbed,
                        DcOpStartup::Automatic { use_hints: true },
                        abort,
                    )?;
                    let value = output.dc_observation(&point)?;
                    Ok(vec![Complex64::new(value, 0.0)])
                }
                Some(frequencies) => self
                    .ac_sensitivity_sweep(&perturbed, output, frequencies, None, abort)
                    .map(|(_, values)| values),
            }
        };
        let nominal = evaluate(value)?;
        let derivative =
            self.refine_sensitivity(name, value, h, &nominal, runs, abort, evaluate)?;
        Ok(DesignParameterResponse {
            nominal,
            derivative,
        })
    }

    fn project_parameter_magnitude(
        nominal: &[Complex64],
        derivatives: Vec<Complex64>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<SensitivityValue<Value>>, SimulationError> {
        nominal
            .iter()
            .zip(derivatives)
            .map(|(&value, derivative)| {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                Ok(SensitivityValue::magnitude(value, derivative))
            })
            .collect()
    }

    fn flattened_sensitivity_netlist(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Netlist, SimulationError> {
        let flattened = crate::netlist::flatten_netlist_with_models_config_with_abort(
            netlist,
            crate::netlist::FlattenerConfig {
                max_depth: self.config.resource_limits.max_hierarchy_depth,
                max_elements: self.config.resource_limits.max_flattened_elements,
                // A moved length or width can land in another bin.
                every_bin_card: true,
                ..crate::netlist::FlattenerConfig::default()
            },
            abort,
        )
        .map_err(|error| match error {
            crate::netlist::ParseWithAbortError::Aborted => SimulationError::Aborted,
            crate::netlist::ParseWithAbortError::Parse(
                crate::netlist::ParseError::ResourceLimit(error),
            ) => SimulationError::ResourceLimit(error),
            crate::netlist::ParseWithAbortError::Parse(error) => {
                SimulationError::Netlist(error.to_string())
            }
        })?;
        let mut flat = netlist.clone();
        flat.elements = flattened.elements;
        flat.subcircuits.clear();
        flat.models.extend(flattened.scoped_models);
        flat.initial_conditions
            .extend(flattened.scoped_initial_conditions);
        flat.node_sets.extend(flattened.scoped_node_sets);
        // Parameter perturbations below edit the resolved AST directly. A
        // retained source would cause generic override helpers to reparse the
        // original hierarchy and discard those edits.
        flat.source_text = None;
        flat.source_path = None;
        self.resolve_element_value_expressions(&mut flat);
        Ok(flat)
    }

    /// Give an element whose value the deck spelled as an expression the number
    /// the build resolves it to, on the copy this study perturbs.
    ///
    /// Only a root-scope element can still carry one here. Every element inside
    /// a subcircuit was substituted in its instance scope while the hierarchy
    /// was flattened (`resolve_passive_value_expr`, `netlist/flattener.rs`),
    /// but a root-scope element is never substituted: its expression survives
    /// to the builder, which evaluates it into the built circuit and writes
    /// nothing back onto the element. The target collector reads the element,
    /// so `R2 out 0 {2*r}` had no row at all — not a zero row, no row — on
    /// every surface, while an equal `R2 out 0 2k` had one.
    ///
    /// Resolving here is also what makes a device target mean what it says. A
    /// target perturbs THE ELEMENT'S VALUE, not the parameters inside its
    /// expression: with the number in hand, a replay moves this element alone
    /// and every other element that reads the same `.param` keeps its nominal
    /// value. That is the whole distinction between the device row `R2` and the
    /// design row `PARAM:R`, which is total and moves every element defined
    /// from the parameter together. It is also why the perturbation itself
    /// clears the expression (see `apply_ac_sensitivity_target`): a surviving
    /// expression would win at build time and make the row a silent zero.
    ///
    /// An expression that is not a number is left exactly as authored. One that
    /// reads circuit state builds a behavioural element, which has no scalar
    /// value to differentiate and gets the treatment every behavioural element
    /// gets: no value row, the same answer `B1 out 0 V={...}` has always given.
    fn resolve_element_value_expressions(&self, flat: &mut Netlist) {
        fn scalar_value(kind: &ElementKind) -> Option<(Value, &str)> {
            let (value, value_expr) = match kind {
                ElementKind::Resistor {
                    value, value_expr, ..
                }
                | ElementKind::Capacitor {
                    value, value_expr, ..
                }
                | ElementKind::Inductor {
                    value, value_expr, ..
                } => (*value, value_expr.as_deref()?),
                _ => return None,
            };
            Some((value, value_expr))
        }

        let pending = flat
            .elements
            .iter()
            .enumerate()
            .filter_map(|(index, element)| {
                let (value, expression) = scalar_value(&element.kind)?;
                (!value.is_finite()).then(|| (index, expression.to_owned()))
            })
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return;
        }
        // Freeze the scalar at the same temperature as the circuit builder,
        // including deck options, fixed overrides and a swept TEMP coordinate.
        let temperature_kelvin = self.config_for_deck(flat).temperature;
        for (index, expression) in pending {
            let Some(resolved) = crate::engine::builder::resolved_element_value_expression(
                flat,
                temperature_kelvin,
                &expression,
            ) else {
                continue;
            };
            let Some(element) = flat.elements.get_mut(index) else {
                continue;
            };
            match &mut element.kind {
                ElementKind::Resistor {
                    value, value_expr, ..
                }
                | ElementKind::Capacitor {
                    value, value_expr, ..
                }
                | ElementKind::Inductor {
                    value, value_expr, ..
                } => {
                    *value = resolved;
                    *value_expr = None;
                }
                _ => {}
            }
        }
    }

    fn source_has_explicit_ac(spec: &SourceSpec) -> bool {
        match spec {
            SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
                Self::source_has_explicit_ac(inner)
            }
            SourceSpec::Ac { .. }
            | SourceSpec::DcAc { .. }
            | SourceSpec::AcTransient { .. }
            | SourceSpec::DcAcTransient { .. } => true,
            SourceSpec::DcTransient { transient, .. } => Self::source_has_explicit_ac(transient),
            _ => false,
        }
    }

    fn sensitivity_element_type(kind: &ElementKind) -> ElementType {
        match kind {
            ElementKind::Resistor { .. } => ElementType::Resistor,
            ElementKind::Capacitor { .. } => ElementType::Capacitor,
            ElementKind::Inductor { .. } | ElementKind::JilesAthertonInductor { .. } => {
                ElementType::Inductor
            }
            ElementKind::VoltageSource(_)
            | ElementKind::VoltageSourceDeferred(_)
            | ElementKind::RfPortDeferred { .. } => ElementType::VoltageSource,
            ElementKind::CurrentSource(_) | ElementKind::CurrentSourceDeferred(_) => {
                ElementType::CurrentSource
            }
            ElementKind::Diode { .. } => ElementType::Diode,
            ElementKind::Bjt { .. } => ElementType::Bjt,
            ElementKind::Mosfet { .. } => ElementType::Mosfet,
            ElementKind::Jfet { .. } => ElementType::Jfet,
            ElementKind::Mesfet { .. } => ElementType::Mesfet,
            ElementKind::XyceMemristor { .. }
            | ElementKind::NPort { .. }
            | ElementKind::SpecialFunction { .. }
            | ElementKind::ElectronicLoad { .. }
            | ElementKind::StateMachine(_) => ElementType::Other,
            ElementKind::Vccs { .. } => ElementType::Transconductance,
            ElementKind::Ccvs { .. } => ElementType::Transresistance,
            ElementKind::Vcvs { .. } | ElementKind::Cccs { .. } => ElementType::Other,
            ElementKind::BehavioralVoltage { .. } | ElementKind::BehavioralCurrent { .. } => {
                ElementType::BehavioralSource
            }
            ElementKind::VSwitch { .. }
            | ElementKind::ISwitch { .. }
            | ElementKind::GenericSwitch { .. } => ElementType::Switch,
            ElementKind::TransmissionLine { .. } => ElementType::TransmissionLine,
            ElementKind::Coupling { .. } => ElementType::Coupling,
            ElementKind::Xspice { .. } => ElementType::Xspice,
            ElementKind::Subcircuit { .. }
            | ElementKind::DeferredTransfer { .. }
            | ElementKind::UrcLine(_) => ElementType::Other,
        }
    }

    fn sensitivity_instance_params(kind: &ElementKind) -> Option<&[(String, Value)]> {
        match kind {
            ElementKind::Resistor {
                instance_params, ..
            }
            | ElementKind::Capacitor {
                instance_params, ..
            }
            | ElementKind::Inductor {
                instance_params, ..
            }
            | ElementKind::Diode {
                instance_params, ..
            }
            | ElementKind::Bjt {
                instance_params, ..
            }
            | ElementKind::Mosfet {
                instance_params, ..
            }
            | ElementKind::Jfet {
                instance_params, ..
            }
            | ElementKind::Mesfet {
                instance_params, ..
            } => Some(instance_params),
            ElementKind::Xspice { params, .. } => Some(params),
            _ => None,
        }
    }

    fn sensitivity_model_name(kind: &ElementKind) -> Option<&str> {
        match kind {
            ElementKind::Resistor { model, .. }
            | ElementKind::Capacitor { model, .. }
            | ElementKind::Inductor { model, .. }
            | ElementKind::TransmissionLine { model, .. } => model.as_deref(),
            ElementKind::JilesAthertonInductor { model, .. }
            | ElementKind::Diode { model, .. }
            | ElementKind::Bjt { model, .. }
            | ElementKind::Mosfet { model, .. }
            | ElementKind::Jfet { model, .. }
            | ElementKind::Mesfet { model, .. }
            | ElementKind::VSwitch { model, .. }
            | ElementKind::ISwitch { model, .. }
            | ElementKind::GenericSwitch { model, .. }
            | ElementKind::Xspice { model, .. } => Some(model),
            _ => None,
        }
    }

    fn is_discrete_sensitivity_parameter(parameter: &str) -> bool {
        let upper = parameter.trim().to_ascii_uppercase();
        matches!(
            upper.as_str(),
            "LEVEL"
                | "VERSION"
                | "TYPE"
                | "POLARITY"
                | "PARAMCHK"
                | "BINUNIT"
                | "OFF"
                | "ON"
                | "SELECT"
                | "METHOD"
                | "TLEV"
                | "TLEVC"
                | "ACM"
                | "NLEV"
                | "CAPOP"
                | "SUBS"
        ) || upper.ends_with("MOD")
            || upper.ends_with("MODE")
            || upper.ends_with("FLAG")
    }

    fn is_continuous_sensitivity_parameter(
        parameter: &str,
        specs: Option<&[crate::xspice::ParamSpec]>,
        vector: bool,
    ) -> bool {
        if let Some(spec) = specs.and_then(|specs| {
            specs
                .iter()
                .find(|spec| spec.name.eq_ignore_ascii_case(parameter))
        }) {
            return spec.param_type
                == if vector {
                    crate::xspice::ParamType::RealVector
                } else {
                    crate::xspice::ParamType::Real
                };
        }
        // Native device families do not yet all publish parameter descriptors.
        // A declared code-model type always takes precedence over this fallback.
        !Self::is_discrete_sensitivity_parameter(parameter)
    }

    fn add_ac_sensitivity_target(
        targets: &mut Vec<AcSensitivityTarget>,
        seen: &mut HashSet<String>,
        target: AcSensitivityTarget,
    ) {
        if target.nominal_value.is_finite() && seen.insert(target.vector_name.to_ascii_uppercase())
        {
            targets.push(target);
        }
    }

    fn resolved_model_scalar_params(
        netlist: &Netlist,
        model: &crate::netlist::ModelDef,
    ) -> Result<Vec<(String, Value)>, SimulationError> {
        Self::resolved_expression_params(
            &netlist.params,
            &model.params,
            &model.expr_params,
            &format!("model '{}'", model.name),
        )
    }

    fn resolved_expression_params(
        base_context: &crate::netlist::ParamContext,
        numeric: &[(String, Value)],
        expressions: &[(String, String)],
        owner: &str,
    ) -> Result<Vec<(String, Value)>, SimulationError> {
        let mut resolved = Vec::new();
        let mut seen = HashSet::new();
        let mut context = base_context.clone();
        for (name, value) in numeric {
            context.set(name, *value);
            if seen.insert(name.to_ascii_uppercase()) {
                resolved.push((name.clone(), *value));
            }
        }

        let mut pending = expressions.to_vec();
        while !pending.is_empty() {
            let mut next = Vec::new();
            let mut progressed = false;
            for (name, expression) in pending {
                match crate::netlist::expr::eval_expression(&expression, &context) {
                    Ok(value) if value.is_finite() => {
                        context.set(&name, value);
                        if seen.insert(name.to_ascii_uppercase()) {
                            resolved.push((name, value));
                        }
                        progressed = true;
                    }
                    Ok(value) => {
                        return Err(SimulationError::Circuit(format!(
                            "AC sensitivity {owner} parameter '{name}' resolved to non-finite value {value}"
                        )));
                    }
                    Err(_) => next.push((name, expression)),
                }
            }
            if !progressed {
                let unresolved = next
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(SimulationError::Circuit(format!(
                    "AC sensitivity could not resolve {owner} parameter(s): {unresolved}"
                )));
            }
            pending = next;
        }
        Ok(resolved)
    }

    fn resolved_vector_expression_params(
        base_context: &crate::netlist::ParamContext,
        scalar_params: &[(String, Value)],
        vectors: &[(String, Vec<String>)],
        owner: &str,
    ) -> Result<Vec<(String, Vec<Value>)>, SimulationError> {
        let mut context = base_context.clone();
        for (name, value) in scalar_params {
            context.set(name, *value);
        }
        vectors
            .iter()
            .map(|(name, expressions)| {
                let values = expressions
                    .iter()
                    .map(|expression| {
                        crate::netlist::expr::eval_expression(expression, &context).map_err(
                            |error| {
                                SimulationError::Circuit(format!(
                                    "AC sensitivity could not resolve {owner} vector parameter '{name}' entry '{expression}': {error}"
                                ))
                            },
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(value) = values.iter().find(|value| !value.is_finite()) {
                    return Err(SimulationError::Circuit(format!(
                        "AC sensitivity {owner} vector parameter '{name}' resolved to non-finite value {value}"
                    )));
                }
                Ok((name.clone(), values))
            })
            .collect()
    }

    fn collect_ac_sensitivity_targets(
        netlist: &Netlist,
        dialect: crate::config::SpiceDialect,
        resource_limits: crate::resource::ResourceLimits,
    ) -> Result<Vec<AcSensitivityTarget>, SimulationError> {
        let mut targets = Vec::new();
        let mut seen = HashSet::new();
        let mut referenced_models = HashSet::new();
        // Use the same builtin catalog as circuit construction, and only pay
        // for it when an A-device is present. Keep resolved aliases for the
        // model-card pass as well as direct instance parameters.
        let xspice_registry = netlist
            .elements
            .iter()
            .any(|element| matches!(element.kind, ElementKind::Xspice { .. }))
            .then(crate::xspice::CodeModelRegistry::with_builtins);
        let mut xspice_models = HashMap::new();

        for (element_index, element) in netlist.elements.iter().enumerate() {
            let name = element.name.clone();
            let element_type = Self::sensitivity_element_type(&element.kind);
            if let Some(model) = Self::sensitivity_model_name(&element.kind) {
                referenced_models.insert(model.to_ascii_uppercase());
            }
            let code_model = if let ElementKind::Xspice { model, .. } = &element.kind {
                let model_type = netlist
                    .models
                    .iter()
                    .find(|definition| definition.name.eq_ignore_ascii_case(model))
                    .map_or(model.as_str(), |definition| definition.model_type.as_str());
                let resolved = xspice_registry
                    .as_ref()
                    .and_then(|registry| registry.get(model_type));
                if let Some(resolved) = &resolved {
                    xspice_models.insert(model.to_ascii_uppercase(), resolved.clone());
                }
                resolved
            } else {
                None
            };
            let parameter_specs = code_model.as_ref().map(|model| model.parameters());

            let mut primary_aliases: &[&str] = &[];
            let mut add_field =
                |field: AcSensitivityElementField, parameter: &str, nominal_value: Value| {
                    // GM owns the bare G name. A separate M vector keeps
                    // both directions selectable on a controlled source.
                    let vector_name =
                        if matches!(field, AcSensitivityElementField::SourceMultiplicity) {
                            format!("{name}_M")
                        } else {
                            name.clone()
                        };
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name,
                            element: name.clone(),
                            element_type,
                            parameter: parameter.to_string(),
                            nominal_value,
                            location: AcSensitivityLocation::ElementField {
                                element_index,
                                field,
                            },
                        },
                    );
                };

            match &element.kind {
                ElementKind::Resistor { value, .. } if value.is_finite() => {
                    primary_aliases = &["R", "RES", "RESISTANCE", "VALUE"];
                    add_field(AcSensitivityElementField::ResistorValue, "R", *value);
                }
                ElementKind::Capacitor { value, .. } if value.is_finite() => {
                    primary_aliases = &["C", "CAP", "CAPACITANCE", "VALUE"];
                    add_field(AcSensitivityElementField::CapacitorValue, "C", *value);
                }
                ElementKind::Inductor { value, .. } if value.is_finite() => {
                    primary_aliases = &["L", "IND", "INDUCTANCE", "VALUE"];
                    add_field(AcSensitivityElementField::InductorValue, "L", *value);
                }
                ElementKind::JilesAthertonInductor { value, .. } => {
                    add_field(AcSensitivityElementField::JilesAthertonValue, "L", *value);
                }
                ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: name.clone(),
                            element: name.clone(),
                            element_type,
                            parameter: "DC".to_string(),
                            nominal_value: crate::engine::extract_dc_value_with_limits(
                                spec,
                                dialect,
                                resource_limits,
                            ),
                            location: AcSensitivityLocation::SourceDc { element_index },
                        },
                    );
                    if Self::source_has_explicit_ac(spec) {
                        let (magnitude, phase_radians) = crate::engine::extract_ac_value(spec);
                        for (suffix, parameter, nominal_value, location) in [
                            (
                                "AC_MAG",
                                "AC_MAG",
                                magnitude,
                                AcSensitivityLocation::SourceAcMagnitude { element_index },
                            ),
                            (
                                "AC_PHASE",
                                "AC_PHASE",
                                phase_radians.to_degrees(),
                                AcSensitivityLocation::SourceAcPhaseDegrees { element_index },
                            ),
                        ] {
                            Self::add_ac_sensitivity_target(
                                &mut targets,
                                &mut seen,
                                AcSensitivityTarget {
                                    vector_name: format!("{name}_{suffix}"),
                                    element: name.clone(),
                                    element_type,
                                    parameter: parameter.to_string(),
                                    nominal_value,
                                    location,
                                },
                            );
                        }
                    }
                }
                ElementKind::Vcvs { gain, .. } => {
                    add_field(AcSensitivityElementField::VcvsGain, "GAIN", *gain);
                }
                ElementKind::Cccs { gain, .. } => {
                    add_field(AcSensitivityElementField::CccsGain, "GAIN", *gain);
                }
                ElementKind::Vccs {
                    transconductance,
                    multiplicity,
                    ..
                } => {
                    add_field(
                        AcSensitivityElementField::VccsTransconductance,
                        "GM",
                        *transconductance,
                    );
                    add_field(
                        AcSensitivityElementField::SourceMultiplicity,
                        "M",
                        multiplicity.value,
                    );
                }
                ElementKind::Ccvs {
                    transresistance, ..
                } => add_field(
                    AcSensitivityElementField::CcvsTransresistance,
                    "RM",
                    *transresistance,
                ),
                ElementKind::BehavioralVoltage {
                    tc1,
                    tc2,
                    multiplicity,
                    ..
                }
                | ElementKind::BehavioralCurrent {
                    tc1,
                    tc2,
                    multiplicity,
                    ..
                } => {
                    add_field(
                        AcSensitivityElementField::SourceMultiplicity,
                        "M",
                        multiplicity.value,
                    );
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: format!("{name}_TC1"),
                            element: name.clone(),
                            element_type,
                            parameter: "TC1".to_string(),
                            nominal_value: *tc1,
                            location: AcSensitivityLocation::ElementField {
                                element_index,
                                field: AcSensitivityElementField::BehavioralTc1,
                            },
                        },
                    );
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: format!("{name}_TC2"),
                            element: name.clone(),
                            element_type,
                            parameter: "TC2".to_string(),
                            nominal_value: *tc2,
                            location: AcSensitivityLocation::ElementField {
                                element_index,
                                field: AcSensitivityElementField::BehavioralTc2,
                            },
                        },
                    );
                }
                ElementKind::TransmissionLine {
                    z0, td, freq, nl, ..
                } => {
                    for (field, parameter, nominal) in [
                        (AcSensitivityElementField::TransmissionZ0, "Z0", *z0),
                        (AcSensitivityElementField::TransmissionDelay, "TD", *td),
                        (
                            AcSensitivityElementField::TransmissionFrequency,
                            "FREQ",
                            *freq,
                        ),
                        (AcSensitivityElementField::TransmissionLength, "NL", *nl),
                    ] {
                        if let Some(nominal) = nominal {
                            Self::add_ac_sensitivity_target(
                                &mut targets,
                                &mut seen,
                                AcSensitivityTarget {
                                    vector_name: format!("{name}_{parameter}"),
                                    element: name.clone(),
                                    element_type,
                                    parameter: parameter.to_string(),
                                    nominal_value: nominal,
                                    location: AcSensitivityLocation::ElementField {
                                        element_index,
                                        field,
                                    },
                                },
                            );
                        }
                    }
                }
                ElementKind::Coupling { coefficient, .. } => {
                    add_field(AcSensitivityElementField::Coupling, "K", *coefficient);
                }
                _ => {}
            }

            if let Some(parameters) = Self::sensitivity_instance_params(&element.kind) {
                for (parameter_index, (parameter, nominal_value)) in parameters.iter().enumerate() {
                    if !Self::is_continuous_sensitivity_parameter(parameter, parameter_specs, false)
                        || (primary_aliases
                            .iter()
                            .any(|alias| parameter.eq_ignore_ascii_case(alias))
                            && matches!(
                                element.kind,
                                ElementKind::Resistor { value, .. }
                                    | ElementKind::Capacitor { value, .. }
                                    | ElementKind::Inductor { value, .. }
                                    if value.is_finite()
                            ))
                    {
                        continue;
                    }
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: format!("{name}_{}", parameter.to_ascii_uppercase()),
                            element: name.clone(),
                            element_type,
                            parameter: parameter.to_ascii_uppercase(),
                            nominal_value: *nominal_value,
                            location: AcSensitivityLocation::ElementParameter {
                                element_index,
                                parameter_index,
                            },
                        },
                    );
                }
            }

            if let ElementKind::Xspice {
                params,
                expr_params,
                real_vector_params,
                real_vector_expr_params,
                ..
            } = &element.kind
            {
                let resolved_scalars = Self::resolved_expression_params(
                    &netlist.params,
                    params,
                    expr_params,
                    &format!("code-model instance '{name}'"),
                )?;
                for (parameter, nominal_value) in &resolved_scalars {
                    if !Self::is_continuous_sensitivity_parameter(parameter, parameter_specs, false)
                    {
                        continue;
                    }
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: format!("{name}_{}", parameter.to_ascii_uppercase()),
                            element: name.clone(),
                            element_type,
                            parameter: parameter.to_ascii_uppercase(),
                            nominal_value: *nominal_value,
                            location: AcSensitivityLocation::ElementNamedParameter {
                                element_index,
                                parameter: parameter.clone(),
                            },
                        },
                    );
                }
                for (parameter_index, (parameter, values)) in real_vector_params.iter().enumerate()
                {
                    if !Self::is_continuous_sensitivity_parameter(parameter, parameter_specs, true)
                    {
                        continue;
                    }
                    for (entry_index, nominal_value) in values.iter().copied().enumerate() {
                        Self::add_ac_sensitivity_target(
                            &mut targets,
                            &mut seen,
                            AcSensitivityTarget {
                                vector_name: format!(
                                    "{name}_{}[{entry_index}]",
                                    parameter.to_ascii_uppercase()
                                ),
                                element: name.clone(),
                                element_type,
                                parameter: format!(
                                    "{}[{entry_index}]",
                                    parameter.to_ascii_uppercase()
                                ),
                                nominal_value,
                                location: AcSensitivityLocation::ElementVectorParameter {
                                    element_index,
                                    parameter_index,
                                    entry_index,
                                },
                            },
                        );
                    }
                }
                for (parameter, values) in Self::resolved_vector_expression_params(
                    &netlist.params,
                    &resolved_scalars,
                    real_vector_expr_params,
                    &format!("code-model instance '{name}'"),
                )? {
                    if !Self::is_continuous_sensitivity_parameter(&parameter, parameter_specs, true)
                    {
                        continue;
                    }
                    for (entry_index, nominal_value) in values.iter().copied().enumerate() {
                        Self::add_ac_sensitivity_target(
                            &mut targets,
                            &mut seen,
                            AcSensitivityTarget {
                                vector_name: format!(
                                    "{name}_{}[{entry_index}]",
                                    parameter.to_ascii_uppercase()
                                ),
                                element: name.clone(),
                                element_type,
                                parameter: format!(
                                    "{}[{entry_index}]",
                                    parameter.to_ascii_uppercase()
                                ),
                                nominal_value,
                                location: AcSensitivityLocation::ElementNamedVectorParameter {
                                    element_index,
                                    parameter: parameter.clone(),
                                    entry_index,
                                    resolved_values: values.clone(),
                                },
                            },
                        );
                    }
                }
            }
        }

        for (element_index, element) in netlist.elements.iter().enumerate() {
            let ElementKind::Subcircuit {
                subckt_name,
                params,
            } = &element.kind
            else {
                continue;
            };
            referenced_models.insert(subckt_name.to_ascii_uppercase());
            let name = &element.name;
            let element_type = Self::sensitivity_element_type(&element.kind);
            for (parameter_index, (parameter, value)) in params.iter().enumerate() {
                if !Self::is_continuous_sensitivity_parameter(parameter, None, false) {
                    continue;
                }
                let upper = parameter.to_ascii_uppercase();
                match value {
                    ParametricValue::Resolved(nominal_value) if nominal_value.is_finite() => {
                        Self::add_ac_sensitivity_target(
                            &mut targets,
                            &mut seen,
                            AcSensitivityTarget {
                                vector_name: format!("{name}_{upper}"),
                                element: name.clone(),
                                element_type,
                                parameter: upper.clone(),
                                nominal_value: *nominal_value,
                                location: AcSensitivityLocation::ModuleParameter {
                                    element_index,
                                    parameter_index,
                                },
                            },
                        );
                    }
                    ParametricValue::Array(values) => {
                        for (entry_index, entry) in values.iter().enumerate() {
                            let ParametricValue::Resolved(nominal_value) = entry else {
                                continue;
                            };
                            Self::add_ac_sensitivity_target(
                                &mut targets,
                                &mut seen,
                                AcSensitivityTarget {
                                    vector_name: format!("{name}_{upper}[{entry_index}]"),
                                    element: name.clone(),
                                    element_type,
                                    parameter: format!("{upper}[{entry_index}]"),
                                    nominal_value: *nominal_value,
                                    location: AcSensitivityLocation::ModuleArrayElement {
                                        element_index,
                                        parameter_index,
                                        entry_index,
                                    },
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        for (model_index, model) in netlist.models.iter().enumerate() {
            if !referenced_models.contains(&model.name.to_ascii_uppercase()) {
                continue;
            }
            let parameter_specs = xspice_models
                .get(&model.name.to_ascii_uppercase())
                .map(|code_model| code_model.parameters());
            for (parameter, nominal_value) in Self::resolved_model_scalar_params(netlist, model)? {
                if !Self::is_continuous_sensitivity_parameter(&parameter, parameter_specs, false) {
                    continue;
                }
                Self::add_ac_sensitivity_target(
                    &mut targets,
                    &mut seen,
                    AcSensitivityTarget {
                        vector_name: format!("{}:{}", model.name, parameter.to_ascii_uppercase()),
                        element: model.name.clone(),
                        element_type: ElementType::Model,
                        parameter: parameter.to_ascii_uppercase(),
                        nominal_value,
                        location: AcSensitivityLocation::ModelParameter {
                            model_index,
                            parameter,
                        },
                    },
                );
            }
            for (parameter_index, (parameter, values)) in
                model.real_vector_params.iter().enumerate()
            {
                if !Self::is_continuous_sensitivity_parameter(parameter, parameter_specs, true) {
                    continue;
                }
                for (entry_index, nominal_value) in values.iter().copied().enumerate() {
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: format!(
                                "{}:{}[{entry_index}]",
                                model.name,
                                parameter.to_ascii_uppercase()
                            ),
                            element: model.name.clone(),
                            element_type: ElementType::Model,
                            parameter: format!("{}[{entry_index}]", parameter.to_ascii_uppercase()),
                            nominal_value,
                            location: AcSensitivityLocation::ModelVectorParameter {
                                model_index,
                                parameter_index,
                                entry_index,
                            },
                        },
                    );
                }
            }
            let resolved_scalars = Self::resolved_model_scalar_params(netlist, model)?;
            for (parameter, values) in Self::resolved_vector_expression_params(
                &netlist.params,
                &resolved_scalars,
                &model.real_vector_expr_params,
                &format!("model '{}'", model.name),
            )? {
                if !Self::is_continuous_sensitivity_parameter(&parameter, parameter_specs, true) {
                    continue;
                }
                for (entry_index, nominal_value) in values.iter().copied().enumerate() {
                    Self::add_ac_sensitivity_target(
                        &mut targets,
                        &mut seen,
                        AcSensitivityTarget {
                            vector_name: format!(
                                "{}:{}[{entry_index}]",
                                model.name,
                                parameter.to_ascii_uppercase()
                            ),
                            element: model.name.clone(),
                            element_type: ElementType::Model,
                            parameter: format!("{}[{entry_index}]", parameter.to_ascii_uppercase()),
                            nominal_value,
                            location: AcSensitivityLocation::ModelNamedVectorParameter {
                                model_index,
                                parameter: parameter.clone(),
                                entry_index,
                                resolved_values: values.clone(),
                            },
                        },
                    );
                }
            }
        }

        targets.sort_by(|left, right| {
            left.vector_name
                .to_ascii_uppercase()
                .cmp(&right.vector_name.to_ascii_uppercase())
        });
        Ok(targets)
    }

    /// Every root-scope design parameter a `.SENS` card can differentiate.
    ///
    /// Collected from the AUTHORED netlist, never from the flattened copy:
    /// flattening discards the retained source a parameter replay needs, and
    /// the design-parameter namespace is the root scope's own. Non-finite
    /// values are skipped for the same reason device targets are — there is no
    /// coordinate to perturb around. No name is excluded by spelling: a
    /// `.param ic_bias=…` is the author's parameter like any other.
    fn collect_design_parameter_targets(netlist: &Netlist) -> Vec<AcSensitivityTarget> {
        let mut targets = netlist
            .params
            .all_params()
            .into_iter()
            .filter(|(_, value)| value.is_finite())
            .map(|(name, nominal_value)| {
                let name = name.to_ascii_uppercase();
                AcSensitivityTarget {
                    vector_name: format!("{DESIGN_PARAMETER_FILTER_PREFIX}{name}"),
                    element: name.clone(),
                    element_type: ElementType::DesignParameter,
                    parameter: name.clone(),
                    nominal_value,
                    location: AcSensitivityLocation::DesignParameter { name },
                }
            })
            .collect::<Vec<_>>();
        targets.sort_by(|left, right| left.element.cmp(&right.element));
        targets
    }

    fn update_primary_instance_aliases(
        parameters: &mut [(String, Value)],
        aliases: &[&str],
        value: Value,
    ) {
        for (name, existing) in parameters {
            if aliases.iter().any(|alias| name.eq_ignore_ascii_case(alias)) {
                *existing = value;
            }
        }
    }

    fn set_source_dc_for_sensitivity(spec: &mut SourceSpec, value: Value) {
        let owned = std::mem::replace(spec, SourceSpec::Dc(0.0));
        *spec = owned.with_dc_value(value);
    }

    fn set_source_ac_for_sensitivity(
        spec: &mut SourceSpec,
        magnitude: Value,
        phase_radians: Value,
    ) {
        let owned = std::mem::replace(spec, SourceSpec::Dc(0.0));
        *spec = owned.with_ac(magnitude, phase_radians);
    }

    fn apply_ac_sensitivity_target(
        netlist: &mut Netlist,
        target: &AcSensitivityTarget,
        value: Value,
    ) -> Result<(), SimulationError> {
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Sensitivity perturbation for '{}' is non-finite: {value}",
                target.vector_name
            )));
        }
        match &target.location {
            AcSensitivityLocation::ElementField {
                element_index,
                field,
            } => {
                let element = netlist.elements.get_mut(*element_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing element index {}",
                        target.vector_name, element_index
                    ))
                })?;
                match (field, &mut element.kind) {
                    (
                        AcSensitivityElementField::ResistorValue,
                        ElementKind::Resistor {
                            value: nominal,
                            value_expr,
                            instance_params,
                            ..
                        },
                    ) => {
                        *nominal = value;
                        *value_expr = None;
                        Self::update_primary_instance_aliases(
                            instance_params,
                            &["R", "RES", "RESISTANCE", "VALUE"],
                            value,
                        );
                    }
                    (
                        AcSensitivityElementField::CapacitorValue,
                        ElementKind::Capacitor {
                            value: nominal,
                            value_expr,
                            instance_params,
                            ..
                        },
                    ) => {
                        *nominal = value;
                        *value_expr = None;
                        Self::update_primary_instance_aliases(
                            instance_params,
                            &["C", "CAP", "CAPACITANCE", "VALUE"],
                            value,
                        );
                    }
                    (
                        AcSensitivityElementField::InductorValue,
                        ElementKind::Inductor {
                            value: nominal,
                            value_expr,
                            instance_params,
                            ..
                        },
                    ) => {
                        *nominal = value;
                        *value_expr = None;
                        Self::update_primary_instance_aliases(
                            instance_params,
                            &["L", "IND", "INDUCTANCE", "VALUE"],
                            value,
                        );
                    }
                    (
                        AcSensitivityElementField::JilesAthertonValue,
                        ElementKind::JilesAthertonInductor { value: nominal, .. },
                    ) => *nominal = value,
                    (
                        AcSensitivityElementField::VcvsGain,
                        ElementKind::Vcvs {
                            gain, gain_expr, ..
                        },
                    )
                    | (
                        AcSensitivityElementField::CccsGain,
                        ElementKind::Cccs {
                            gain, gain_expr, ..
                        },
                    ) => {
                        *gain = value;
                        *gain_expr = None;
                    }
                    (
                        AcSensitivityElementField::VccsTransconductance,
                        ElementKind::Vccs {
                            transconductance,
                            transconductance_expr,
                            ..
                        },
                    ) => {
                        *transconductance = value;
                        *transconductance_expr = None;
                    }
                    (
                        AcSensitivityElementField::CcvsTransresistance,
                        ElementKind::Ccvs {
                            transresistance,
                            transresistance_expr,
                            ..
                        },
                    ) => {
                        *transresistance = value;
                        *transresistance_expr = None;
                    }
                    (
                        AcSensitivityElementField::SourceMultiplicity,
                        ElementKind::Vccs { multiplicity, .. }
                        | ElementKind::BehavioralVoltage { multiplicity, .. }
                        | ElementKind::BehavioralCurrent { multiplicity, .. },
                    ) => {
                        multiplicity.value = value;
                        multiplicity.value_expr = None;
                        multiplicity.given = true;
                    }
                    (
                        AcSensitivityElementField::BehavioralTc1,
                        ElementKind::BehavioralVoltage { tc1, .. }
                        | ElementKind::BehavioralCurrent { tc1, .. },
                    ) => *tc1 = value,
                    (
                        AcSensitivityElementField::BehavioralTc2,
                        ElementKind::BehavioralVoltage { tc2, .. }
                        | ElementKind::BehavioralCurrent { tc2, .. },
                    ) => *tc2 = value,
                    (
                        AcSensitivityElementField::TransmissionZ0,
                        ElementKind::TransmissionLine { z0, .. },
                    ) => *z0 = Some(value),
                    (
                        AcSensitivityElementField::TransmissionDelay,
                        ElementKind::TransmissionLine { td, .. },
                    ) => *td = Some(value),
                    (
                        AcSensitivityElementField::TransmissionFrequency,
                        ElementKind::TransmissionLine { freq, .. },
                    ) => *freq = Some(value),
                    (
                        AcSensitivityElementField::TransmissionLength,
                        ElementKind::TransmissionLine { nl, .. },
                    ) => *nl = Some(value),
                    (
                        AcSensitivityElementField::Coupling,
                        ElementKind::Coupling { coefficient, .. },
                    ) => *coefficient = value,
                    _ => {
                        return Err(SimulationError::Circuit(format!(
                            "Sensitivity target '{}' no longer matches its element kind",
                            target.vector_name
                        )));
                    }
                }
            }
            AcSensitivityLocation::ElementParameter {
                element_index,
                parameter_index,
            } => {
                let element = netlist.elements.get_mut(*element_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing element index {}",
                        target.vector_name, element_index
                    ))
                })?;
                let parameters = match &mut element.kind {
                    ElementKind::Resistor {
                        instance_params, ..
                    }
                    | ElementKind::Capacitor {
                        instance_params, ..
                    }
                    | ElementKind::Inductor {
                        instance_params, ..
                    }
                    | ElementKind::Diode {
                        instance_params, ..
                    }
                    | ElementKind::Bjt {
                        instance_params, ..
                    }
                    | ElementKind::Mosfet {
                        instance_params, ..
                    }
                    | ElementKind::Jfet {
                        instance_params, ..
                    }
                    | ElementKind::Mesfet {
                        instance_params, ..
                    } => instance_params,
                    ElementKind::Xspice { params, .. } => params,
                    _ => {
                        return Err(SimulationError::Circuit(format!(
                            "Sensitivity target '{}' has no scalar instance parameters",
                            target.vector_name
                        )));
                    }
                };
                let (_, nominal) = parameters.get_mut(*parameter_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing parameter index {}",
                        target.vector_name, parameter_index
                    ))
                })?;
                *nominal = value;
            }
            AcSensitivityLocation::ElementNamedParameter {
                element_index,
                parameter,
            } => {
                let element = netlist.elements.get_mut(*element_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing element index {}",
                        target.vector_name, element_index
                    ))
                })?;
                let ElementKind::Xspice {
                    params,
                    expr_params,
                    ..
                } = &mut element.kind
                else {
                    return Err(SimulationError::Circuit(format!(
                        "Sensitivity target '{}' is not a named code-model parameter",
                        target.vector_name
                    )));
                };
                expr_params.retain(|(name, _)| !name.eq_ignore_ascii_case(parameter));
                if let Some((_, nominal)) = params
                    .iter_mut()
                    .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
                {
                    *nominal = value;
                } else {
                    params.push((parameter.to_ascii_uppercase(), value));
                }
            }
            AcSensitivityLocation::ElementVectorParameter {
                element_index,
                parameter_index,
                entry_index,
            } => {
                let element = netlist.elements.get_mut(*element_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing element index {}",
                        target.vector_name, element_index
                    ))
                })?;
                let ElementKind::Xspice {
                    real_vector_params, ..
                } = &mut element.kind
                else {
                    return Err(SimulationError::Circuit(format!(
                        "Sensitivity target '{}' is not a code-model vector parameter",
                        target.vector_name
                    )));
                };
                let (_, values) = real_vector_params.get_mut(*parameter_index).ok_or_else(
                    || {
                        SimulationError::Circuit(format!(
                            "Sensitivity target '{}' references missing vector parameter index {}",
                            target.vector_name, parameter_index
                        ))
                    },
                )?;
                let nominal = values.get_mut(*entry_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing vector entry {}",
                        target.vector_name, entry_index
                    ))
                })?;
                *nominal = value;
            }
            AcSensitivityLocation::ElementNamedVectorParameter {
                element_index,
                parameter,
                entry_index,
                resolved_values,
            } => {
                let element = netlist.elements.get_mut(*element_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing element index {}",
                        target.vector_name, element_index
                    ))
                })?;
                let ElementKind::Xspice {
                    real_vector_params,
                    real_vector_expr_params,
                    ..
                } = &mut element.kind
                else {
                    return Err(SimulationError::Circuit(format!(
                        "Sensitivity target '{}' is not a named code-model vector parameter",
                        target.vector_name
                    )));
                };
                real_vector_expr_params.retain(|(name, _)| !name.eq_ignore_ascii_case(parameter));
                let values = if let Some((_, values)) = real_vector_params
                    .iter_mut()
                    .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
                {
                    values
                } else {
                    real_vector_params
                        .push((parameter.to_ascii_uppercase(), resolved_values.clone()));
                    &mut real_vector_params
                        .last_mut()
                        .expect("just inserted vector parameter")
                        .1
                };
                let nominal = values.get_mut(*entry_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing vector entry {}",
                        target.vector_name, entry_index
                    ))
                })?;
                *nominal = value;
            }
            AcSensitivityLocation::SourceDc { element_index }
            | AcSensitivityLocation::SourceAcMagnitude { element_index }
            | AcSensitivityLocation::SourceAcPhaseDegrees { element_index } => {
                let element = netlist.elements.get_mut(*element_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing source index {}",
                        target.vector_name, element_index
                    ))
                })?;
                let spec = match &mut element.kind {
                    ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => spec,
                    _ => {
                        return Err(SimulationError::Circuit(format!(
                            "Sensitivity target '{}' is not an independent source",
                            target.vector_name
                        )));
                    }
                };
                match target.location {
                    AcSensitivityLocation::SourceDc { .. } => {
                        Self::set_source_dc_for_sensitivity(spec, value);
                    }
                    AcSensitivityLocation::SourceAcMagnitude { .. } => {
                        let (_, phase) = crate::engine::extract_ac_value(spec);
                        Self::set_source_ac_for_sensitivity(spec, value, phase);
                    }
                    AcSensitivityLocation::SourceAcPhaseDegrees { .. } => {
                        let (magnitude, _) = crate::engine::extract_ac_value(spec);
                        Self::set_source_ac_for_sensitivity(spec, magnitude, value.to_radians());
                    }
                    _ => unreachable!("matched source sensitivity location"),
                }
            }
            AcSensitivityLocation::ModelParameter {
                model_index,
                parameter,
            } => {
                let model = netlist.models.get_mut(*model_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing model index {}",
                        target.vector_name, model_index
                    ))
                })?;
                model
                    .expr_params
                    .retain(|(name, _)| !name.eq_ignore_ascii_case(parameter));
                if let Some((_, nominal)) = model
                    .params
                    .iter_mut()
                    .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
                {
                    *nominal = value;
                } else {
                    model.params.push((parameter.to_ascii_uppercase(), value));
                }
            }
            AcSensitivityLocation::ModelVectorParameter {
                model_index,
                parameter_index,
                entry_index,
            } => {
                let model = netlist.models.get_mut(*model_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing model index {}",
                        target.vector_name, model_index
                    ))
                })?;
                let (_, values) = model
                    .real_vector_params
                    .get_mut(*parameter_index)
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Sensitivity target '{}' references missing model vector index {}",
                            target.vector_name, parameter_index
                        ))
                    })?;
                let nominal = values.get_mut(*entry_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing model vector entry {}",
                        target.vector_name, entry_index
                    ))
                })?;
                *nominal = value;
            }
            AcSensitivityLocation::ModelNamedVectorParameter {
                model_index,
                parameter,
                entry_index,
                resolved_values,
            } => {
                let model = netlist.models.get_mut(*model_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing model index {}",
                        target.vector_name, model_index
                    ))
                })?;
                model
                    .real_vector_expr_params
                    .retain(|(name, _)| !name.eq_ignore_ascii_case(parameter));
                let values = if let Some((_, values)) = model
                    .real_vector_params
                    .iter_mut()
                    .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
                {
                    values
                } else {
                    model
                        .real_vector_params
                        .push((parameter.to_ascii_uppercase(), resolved_values.clone()));
                    &mut model
                        .real_vector_params
                        .last_mut()
                        .expect("just inserted model vector parameter")
                        .1
                };
                let nominal = values.get_mut(*entry_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing model vector entry {}",
                        target.vector_name, entry_index
                    ))
                })?;
                *nominal = value;
            }
            AcSensitivityLocation::ModuleParameter {
                element_index,
                parameter_index,
            } => {
                *Self::module_parameter_mut(netlist, target, *element_index, *parameter_index)? =
                    ParametricValue::Resolved(value);
            }
            AcSensitivityLocation::ModuleArrayElement {
                element_index,
                parameter_index,
                entry_index,
            } => {
                let parameter =
                    Self::module_parameter_mut(netlist, target, *element_index, *parameter_index)?;
                let ParametricValue::Array(values) = parameter else {
                    return Err(SimulationError::Circuit(format!(
                        "Sensitivity target '{}' is not an array parameter",
                        target.vector_name
                    )));
                };
                let entry = values.get_mut(*entry_index).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing array element {}",
                        target.vector_name, entry_index
                    ))
                })?;
                *entry = ParametricValue::Resolved(value);
            }
            AcSensitivityLocation::DesignParameter { name } => {
                // A design parameter is differentiated by replaying the deck,
                // not by editing a field of the flattened circuit. Reaching
                // here would mean a design row was routed through the device
                // driver and would silently return a device derivative.
                return Err(SimulationError::Circuit(format!(
                    "Sensitivity design parameter '{name}' cannot be stamped as a circuit field"
                )));
            }
        }
        Ok(())
    }

    fn module_parameter_mut<'n>(
        netlist: &'n mut Netlist,
        target: &AcSensitivityTarget,
        element_index: usize,
        parameter_index: usize,
    ) -> Result<&'n mut ParametricValue, SimulationError> {
        match netlist
            .elements
            .get_mut(element_index)
            .map(|element| &mut element.kind)
        {
            Some(ElementKind::Subcircuit { params, .. }) => params
                .get_mut(parameter_index)
                .map(|(_, value)| value)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity target '{}' references missing parameter index {}",
                        target.vector_name, parameter_index
                    ))
                }),
            _ => Err(SimulationError::Circuit(format!(
                "Sensitivity target '{}' is not a Verilog-A instance parameter",
                target.vector_name
            ))),
        }
    }

    fn sensitivity_glob_matches(pattern: &str, candidate: &str) -> bool {
        let pattern = pattern.to_ascii_uppercase();
        let candidate = candidate.to_ascii_uppercase();
        let pattern = pattern.as_bytes();
        let candidate = candidate.as_bytes();
        let (mut p, mut c) = (0usize, 0usize);
        let mut star = None;
        while c < candidate.len() {
            if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == candidate[c]) {
                p += 1;
                c += 1;
            } else if p < pattern.len() && pattern[p] == b'*' {
                star = Some((p, c));
                p += 1;
            } else if let Some((star_p, star_c)) = star {
                star = Some((star_p, star_c + 1));
                p = star_p + 1;
                c = star_c + 1;
            } else {
                return false;
            }
        }
        while p < pattern.len() && pattern[p] == b'*' {
            p += 1;
        }
        p == pattern.len()
    }

    /// Whether one filter item selects one target.
    ///
    /// The two namespaces never see each other's filters. A design parameter
    /// is matched against `PARAM:<NAME>` and nothing else, so `P*` cannot leak
    /// into it; a device, model or vector target is matched as it always was,
    /// and only by filters that do not name the design parameters.
    fn sensitivity_filter_selects(target: &AcSensitivityTarget, filter: &str) -> bool {
        match (
            &target.location,
            design_parameter_filter_glob(filter.trim()),
        ) {
            (AcSensitivityLocation::DesignParameter { name }, Some(glob)) => {
                !glob.is_empty() && Self::sensitivity_glob_matches(glob, name)
            }
            (AcSensitivityLocation::DesignParameter { .. }, None) | (_, Some(_)) => false,
            (_, None) => {
                Self::sensitivity_glob_matches(filter, &target.vector_name)
                    || Self::sensitivity_glob_matches(filter, &target.element)
                    || Self::sensitivity_glob_matches(
                        filter,
                        &format!("{}:{}", target.element, target.parameter),
                    )
            }
        }
    }

    /// Whether the filter list selects one target.
    ///
    /// An empty list keeps its meaning: every device and model variable, and
    /// no design parameter. Design-variable sensitivity is an explicit
    /// request, `PARAM:*`.
    fn sensitivity_target_selected(target: &AcSensitivityTarget, filters: &[String]) -> bool {
        if matches!(
            target.location,
            AcSensitivityLocation::DesignParameter { .. }
        ) {
            return filters
                .iter()
                .any(|filter| Self::sensitivity_filter_selects(target, filter));
        }
        filters.is_empty()
            || filters
                .iter()
                .any(|filter| Self::sensitivity_filter_selects(target, filter))
    }

    /// Refuse a design-parameter filter the deck would make ambiguous.
    ///
    /// The only collision the `PARAM:` rule can produce is an owner literally
    /// named `PARAM`, whose `owner:parameter` filter arm would be read as the
    /// design-parameter namespace. That is refused by name before anything is
    /// solved rather than silently resolved one way.
    fn validate_design_parameter_filters(
        flat: &Netlist,
        filters: &[String],
        domain: &str,
    ) -> Result<(), SimulationError> {
        let globs = filters
            .iter()
            .filter_map(|filter| {
                design_parameter_filter_glob(filter.trim()).map(|glob| (filter, glob))
            })
            .collect::<Vec<_>>();
        if globs.is_empty() {
            return Ok(());
        }
        if let Some((filter, _)) = globs.iter().find(|(_, glob)| glob.is_empty()) {
            return Err(SimulationError::Circuit(format!(
                "{domain} sensitivity cannot run: the filter '{filter}' names no design parameter; write PARAM:<name> or PARAM:* to select them"
            )));
        }
        let owner = flat
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("PARAM"))
            .map(|element| ("element", element.name.as_str()))
            .or_else(|| {
                flat.models
                    .iter()
                    .find(|model| model.name.eq_ignore_ascii_case("PARAM"))
                    .map(|model| ("model", model.name.as_str()))
            });
        if let Some((kind, name)) = owner {
            return Err(SimulationError::Circuit(format!(
                "{domain} sensitivity cannot run: `PARAM:` names the design parameters in a .SENS filter; {kind} '{name}' must be selected as `PARAM` or renamed"
            )));
        }
        Ok(())
    }

    /// Apply the filter list to the one variable universe a `.SENS` card
    /// selects from.
    ///
    /// The candidates are the device and model variables of the flattened
    /// circuit followed by the design parameters of the authored root scope;
    /// both pass the same filter list, and what survives keeps the one row
    /// order the result has always had.
    fn select_sensitivity_targets(
        candidates: Vec<AcSensitivityTarget>,
        filters: &[String],
    ) -> Vec<AcSensitivityTarget> {
        Self::select_sensitivity_target_indices(&candidates, filters)
            .into_iter()
            .map(|index| candidates[index].clone())
            .collect()
    }

    /// [`Self::select_sensitivity_targets`], as indices into `candidates`.
    fn select_sensitivity_target_indices(
        candidates: &[AcSensitivityTarget],
        filters: &[String],
    ) -> Vec<usize> {
        let mut selection = (0..candidates.len())
            .filter(|&index| Self::sensitivity_target_selected(&candidates[index], filters))
            .collect::<Vec<_>>();
        selection.sort_by(|&left, &right| {
            candidates[left]
                .vector_name
                .to_ascii_uppercase()
                .cmp(&candidates[right].vector_name.to_ascii_uppercase())
        });
        selection
    }

    /// Refuse a filter item that selects nothing.
    ///
    /// A list containing a name this deck does not have is a study that would
    /// silently answer a narrower question than the one asked — a mistyped
    /// `GIAN` beside a working `R*` cost the author the row they came for.
    /// Every dead item is named, not only the case where all of them are.
    fn refuse_dead_sensitivity_filters(
        candidates: &[AcSensitivityTarget],
        filters: &[String],
        domain: &str,
        noun: &str,
    ) -> Result<(), SimulationError> {
        let dead = filters
            .iter()
            .filter(|filter| {
                !candidates
                    .iter()
                    .any(|target| Self::sensitivity_filter_selects(target, filter))
            })
            .map(String::as_str)
            .collect::<Vec<_>>();
        if dead.is_empty() {
            return Ok(());
        }
        Err(SimulationError::Circuit(format!(
            "{domain} sensitivity cannot run: no {noun} matched filter(s) {}",
            dead.join(", ")
        )))
    }

    fn complete_sensitivity_step(target: &AcSensitivityTarget) -> Value {
        let parameter = target.parameter.to_ascii_uppercase();
        let absolute_floor = if parameter.contains("PHASE") {
            1.0e-3
        } else if matches!(
            parameter.as_str(),
            "C" | "CAP" | "CAPACITANCE" | "CJ" | "CJO" | "CGSO" | "CGDO" | "CGBO"
        ) || parameter.starts_with('C')
            && (parameter.contains('J') || parameter.contains("CAP"))
        {
            1.0e-18
        } else if matches!(parameter.as_str(), "L" | "IND" | "INDUCTANCE") {
            1.0e-15
        } else if matches!(parameter.as_str(), "DC" | "AC_MAG") {
            1.0e-9
        } else {
            1.0e-12
        };
        Self::relative_sensitivity_step(target.nominal_value, absolute_floor)
    }

    fn ac_sensitivity_sweep(
        &self,
        netlist: &Netlist,
        output: &AcSensitivityOutput,
        frequencies: &[Value],
        sweep: Option<DcSourceSweep<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<(String, Vec<Complex64>), SimulationError> {
        self.ac_probe_sweep(netlist, output, frequencies, sweep, abort, |element| {
            SimulationError::Circuit(format!(
                "Sensitivity branch-current output I({element}) is unavailable; the element must own an AC MNA branch"
            ))
        })
    }

    /// Read each voltage probe before discarding its branch equations.
    /// A current probe uses the public lead projection, just as in AC.
    pub(super) fn ac_probe_sweep(
        &self,
        netlist: &Netlist,
        output: &AcSensitivityOutput,
        frequencies: &[Value],
        sweep: Option<DcSourceSweep<'_>>,
        abort: &dyn AbortSignal,
        missing_current: impl Fn(&str) -> SimulationError + Sync,
    ) -> Result<(String, Vec<Complex64>), SimulationError> {
        let observation = super::ac::AcObservation::Probe(sweep);
        let results = self.run_ac_observing(netlist, frequencies, observation, abort, |point| {
            let value = match output {
                AcSensitivityOutput::Voltage { positive, negative } => {
                    let nodes = [*positive, negative.unwrap_or(0)];
                    for node in nodes {
                        Self::validate_sensitivity_node(
                            "output",
                            node,
                            point.result.voltages.len(),
                        )?;
                    }
                    point.voltage(nodes)
                }
                AcSensitivityOutput::BranchCurrent(element) => point
                    .result
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(element))
                    .and_then(|index| point.result.currents.get(index).copied())
                    .ok_or_else(|| missing_current(element))?,
            };
            Ok((point.result.frequency, point.result.node_names, value))
        })?;
        if results.len() != frequencies.len() {
            return Err(SimulationError::Circuit(format!(
                "AC sensitivity produced {} samples for a {}-point frequency grid",
                results.len(),
                frequencies.len()
            )));
        }
        let name = Self::sensitivity_output_name(output, |node| {
            results.first()?.1.get(node - 1).map(String::as_str)
        })?;
        let values = results
            .into_iter()
            .zip(frequencies)
            .map(|((frequency, _, value), expected)| {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let tolerance = expected.abs().max(1.0) * 1.0e-12;
                if (frequency - expected).abs() > tolerance {
                    return Err(SimulationError::Circuit(format!(
                        "AC sensitivity frequency mismatch: expected {expected}, got {frequency}"
                    )));
                }
                Ok(value)
            })
            .collect::<Result<_, _>>()?;
        Ok((name, values))
    }

    fn complete_ac_sensitivity_trace(
        target: &AcSensitivityTarget,
        nominal_output: &[Complex64],
        derivative: Vec<Complex64>,
        abort: &dyn AbortSignal,
    ) -> Result<AcSensitivity, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if nominal_output.len() != derivative.len() || !target.nominal_value.is_finite() {
            return Err(SimulationError::Circuit(
                "AC sensitivity trace shape or parameter is invalid".to_owned(),
            ));
        }
        let mut normalized = Vec::with_capacity(derivative.len());
        let mut magnitude = Vec::with_capacity(derivative.len());
        let mut phase = Vec::with_capacity(derivative.len());
        for (&output, &sensitivity) in nominal_output.iter().zip(&derivative) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let derived = AcSensitivityDerived::new(target.nominal_value, output, sensitivity)
                .map_err(|error| {
                    SimulationError::Circuit(match error {
                        ArithmeticError::NonFiniteTerm => format!(
                            "AC sensitivity '{}' contains a non-finite output or derivative",
                            target.vector_name
                        ),
                        error => format!(
                            "AC sensitivity '{}': arithmetic {error:?}",
                            target.vector_name
                        ),
                    })
                })?;
            normalized.push(derived.normalized);
            magnitude.push(derived.magnitude);
            phase.push(derived.phase);
        }
        Ok(AcSensitivity {
            vector_name: target.vector_name.clone(),
            element: target.element.clone(),
            element_type: target.element_type,
            parameter: target.parameter.clone(),
            nominal_value: target.nominal_value,
            absolute: derivative,
            normalized,
            magnitude,
            phase,
        })
    }

    // Solver indices select observations; retained identities use the circuit
    // namespace. The resolver is called only for non-ground nodes so DC's
    // ground-inclusive table and AC's zero-based table share this projection.
    fn sensitivity_output_name<'a>(
        output: &AcSensitivityOutput,
        node_name: impl Fn(usize) -> Option<&'a str>,
    ) -> Result<String, SimulationError> {
        let name = |node| {
            if node == 0 {
                Ok("0")
            } else {
                node_name(node).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity output node {node} has no retained circuit name"
                    ))
                })
            }
        };
        match output {
            AcSensitivityOutput::Voltage { positive, negative } => {
                let positive = name(*positive)?;
                Ok(match negative {
                    Some(negative) => format!("V({positive},{})", name(*negative)?),
                    None => format!("V({positive})"),
                })
            }
            AcSensitivityOutput::BranchCurrent(element) => Ok(format!("I({element})")),
        }
    }

    pub(in crate::engine) fn dc_sensitivity_output_value(
        result: &SimulationResult,
        output: &AcSensitivityOutput,
    ) -> Result<Value, SimulationError> {
        match output {
            AcSensitivityOutput::Voltage { positive, negative } => {
                let positive_value = result.try_voltage(*positive).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Sensitivity output node {positive} is outside circuit node range 0..={}",
                        result.node_voltages.len().saturating_sub(1)
                    ))
                })?;
                let negative_value = negative
                    .map(|node| {
                        result.try_voltage(node).ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "Sensitivity reference node {node} is outside circuit node range 0..={}",
                                result.node_voltages.len().saturating_sub(1)
                            ))
                        })
                    })
                    .transpose()?
                    .unwrap_or(0.0);
                Ok(positive_value - negative_value)
            }
            AcSensitivityOutput::BranchCurrent(element) => {
                let matches = result
                    .branch_names
                    .iter()
                    .enumerate()
                    .filter(|(_, name)| name.eq_ignore_ascii_case(element))
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>();
                match matches.as_slice() {
                    [] => Err(SimulationError::Circuit(format!(
                        "DC sensitivity branch-current output '{element}' was not found"
                    ))),
                    [index] => result.branch_currents.get(*index).copied().ok_or_else(|| {
                        SimulationError::Circuit(
                            "DC sensitivity branch-current result is malformed".to_string(),
                        )
                    }),
                    _ => Err(SimulationError::Circuit(format!(
                        "DC sensitivity branch-current output '{element}' is ambiguous"
                    ))),
                }
            }
        }
    }

    /// The perturbation of a residual-tangent row: a relative 1e-3 of the
    /// nominal value, or SPICE's absolute 1e-6 for a zero nominal.
    ///
    /// SPICE's relative 1e-6 is too small for a residual difference: the
    /// residual's companion currents round at `ε·|g·x|`, which on the C5 LDO
    /// reaches the output as about 5e-12 V, and against a 1e-6 step that is a
    /// percent of a BSIM4 model row (`A0`, `PCLM`). A central difference at
    /// 1e-3 has a truncation error of 1e-6 times the parameter's curvature
    /// scale and a thousandth of that noise.
    fn residual_sensitivity_step(nominal: Value) -> Value {
        if nominal == 0.0 {
            return 1.0e-6;
        }
        Self::relative_sensitivity_step(nominal, 1.0e-6)
    }

    /// The output's derivative along an operating-point tangent, read through
    /// the nominal result's public layout (node voltages, then public branch
    /// currents, as `populate_public_dc_solution` publishes the solution).
    fn dc_tangent_output_value(
        nominal: &SimulationResult,
        tangent: &[Value],
        output: &AcSensitivityOutput,
    ) -> Result<Value, SimulationError> {
        let node_count = nominal.node_voltages.len().saturating_sub(1);
        let branch_count = nominal.branch_currents.len();
        if tangent.len() < node_count + branch_count {
            return Err(SimulationError::Circuit(format!(
                "operating-point tangent has {} value(s), fewer than the {} public unknown(s)",
                tangent.len(),
                node_count + branch_count
            )));
        }
        let mut view = SimulationResult::new(node_count, branch_count);
        view.node_voltages[1..].copy_from_slice(&tangent[..node_count]);
        view.branch_currents
            .copy_from_slice(&tangent[node_count..node_count + branch_count]);
        view.branch_names.clone_from(&nominal.branch_names);
        Self::dc_sensitivity_output_value(&view, output)
    }

    fn dc_sensitivity_target_active(target: &AcSensitivityTarget) -> bool {
        !matches!(
            target.location,
            AcSensitivityLocation::SourceAcMagnitude { .. }
                | AcSensitivityLocation::SourceAcPhaseDegrees { .. }
        )
    }

    fn validate_complete_dc_sensitivity_coverage(netlist: &Netlist) -> Result<(), SimulationError> {
        let unsupported = netlist
            .elements
            .iter()
            .filter_map(|element| {
                matches!(&element.kind, ElementKind::XyceMemristor { .. })
                    .then_some(element.name.as_str())
            })
            .collect::<Vec<_>>();
        if unsupported.is_empty() {
            return Ok(());
        }

        Err(SimulationError::Circuit(format!(
            "Complete DC sensitivity does not yet support native Xyce memristor instance/model parameters (device{}: {}). The analysis was rejected to avoid returning an incomplete sensitivity result.",
            if unsupported.len() == 1 { "" } else { "s" },
            unsupported.join(", ")
        )))
    }

    /// Differentiate one DC probe with respect to the variables a filter list
    /// names, with cooperative cancellation.
    ///
    /// The variable universe is the union of two namespaces: the device
    /// variables of the flattened circuit (instance parameters, element and
    /// source values, model parameters) and the design parameters of the
    /// authored root scope. A filter addresses the design parameters if and
    /// only if it begins with `PARAM:`; an empty list means every device and
    /// model variable and no design parameter. `PARAM:a` is the TOTAL
    /// derivative — every parameter defined from `a` moves with it.
    /// Method: design parameters and eligible R/L/C value fields on a qualified
    /// linear deck use physical derivatives and a transpose solve; an
    /// independent source's DC value, for every waveform kind, is the exact
    /// tangent of the nominal operating point; every device-instance and
    /// model-parameter row is also a tangent of the nominal operating point,
    /// its excitation a central difference of the residual at the fixed
    /// converged solution, or the forward one-sided difference (named in
    /// [`SensitivityResult::one_sided`] and one warning) where the model is
    /// not differentiable at the nominal value. A row neither side of which
    /// can be assembled at the converged solution is a Richardson-extrapolated
    /// three-point stencil of re-solves accepted only on 1e-4 relative
    /// agreement of four independent fits, else refused by name.
    pub fn run_sensitivity_dc_complete_with_abort(
        &self,
        netlist: &Netlist,
        output: AcSensitivityOutput,
        filters: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<SensitivityResult, SimulationError> {
        self.dc_sensitivity_with_operating_point(netlist, output, filters, abort)
            .map(|(result, _)| result)
    }

    /// [`Self::run_sensitivity_dc_complete_with_abort`], also returning the
    /// operating point every row was taken at.
    pub(crate) fn dc_sensitivity_with_operating_point(
        &self,
        netlist: &Netlist,
        output: AcSensitivityOutput,
        filters: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<(SensitivityResult, SimulationResult), SimulationError> {
        let (mut results, nominal_result) =
            self.dc_sensitivity_operating_point(netlist, &[output], &[filters], abort)?;
        let result = results.pop().expect("one objective was differentiated");
        Ok((result, nominal_result))
    }

    /// Each objective's rows at the operating point of `netlist`, all of them
    /// read at the one solve.
    fn dc_sensitivity_operating_point(
        &self,
        netlist: &Netlist,
        outputs: &[AcSensitivityOutput],
        filters: &[&[String]],
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<SensitivityResult>, SimulationResult), SimulationError> {
        let progress = StudyProgress::new(abort)?;
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        let setup = progress.stage(0.0, 0.1);
        let deck = self.dc_sensitivity_deck(netlist, filters, &setup)?;
        progress.report(0.1)?;
        let nominal = progress.stage(0.1, 0.2);
        let abort: &dyn AbortSignal = &nominal;
        let mut cache = ResidualProbeCache::default();
        let mut tangents = Vec::new();
        let residual_progress = |count: usize| {
            progress.report(0.2 + 0.4 * count as f64 / deck.rows.len().max(1) as f64)
        };
        let DcOperatingPointState {
            result: nominal_result,
            drops,
            ..
        } = if deck.has_tangent_rows() {
            self.run_dc_op_with_linearization_and_abort(
                &deck.flat,
                &mut |engine, circuit, matrix, point| {
                    let solution = point.solution;
                    tangents = deck.point_tangents(
                        &mut cache,
                        engine,
                        circuit,
                        matrix,
                        solution,
                        outputs,
                        &residual_progress,
                        abort,
                    )?;
                    Ok(())
                },
                abort,
            )?
        } else {
            self.run_dc_op_state_with_startup_and_abort(
                &deck.flat,
                DcOpStartup::Automatic { use_hints: true },
                abort,
            )?
        };
        let mut point = DcSensitivityPointDeck::Solved {
            engine: self,
            netlist,
            flat: &deck.flat,
        };
        let results = outputs
            .iter()
            .enumerate()
            .map(|(objective, output)| {
                self.dc_sensitivity_objective(
                    &deck,
                    objective,
                    tangents.get(objective),
                    &mut point,
                    MovedNominals::default(),
                    &nominal_result,
                    output.resolved_dc_drop(&drops),
                    output,
                    Some(&progress),
                    abort,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        progress.complete((results, nominal_result))
    }

    /// The rows a DC sensitivity study differentiates at `netlist` for each
    /// objective's filter list, refused exactly as each objective alone
    /// would be.
    fn dc_sensitivity_deck(
        &self,
        netlist: &Netlist,
        filters: &[&[String]],
        abort: &dyn AbortSignal,
    ) -> Result<DcSensitivityDeck, SimulationError> {
        let flat = self.flattened_sensitivity_netlist(netlist, abort)?;
        self.ensure_sensitivity_capability(&flat, abort)?;
        Self::validate_complete_dc_sensitivity_coverage(&flat)?;
        let mut candidates = None;
        let mut selections = Vec::with_capacity(filters.len());
        for filters in filters {
            Self::validate_design_parameter_filters(&flat, filters, "DC")?;
            let candidates = match &candidates {
                Some(candidates) => candidates,
                None => candidates.insert(
                    Self::collect_ac_sensitivity_targets(
                        &flat,
                        self.config.spice_dialect,
                        self.config.resource_limits,
                    )?
                    .into_iter()
                    .filter(Self::dc_sensitivity_target_active)
                    .chain(Self::collect_design_parameter_targets(netlist))
                    .collect::<Vec<_>>(),
                ),
            };
            Self::refuse_dead_sensitivity_filters(candidates, filters, "DC", "DC parameter")?;
            let selection = Self::select_sensitivity_target_indices(candidates, filters);
            if selection.is_empty() {
                return Err(SimulationError::Circuit(
                    "DC sensitivity cannot run: the flattened circuit has no eligible real-valued DC parameters"
                        .to_string(),
                ));
            }
            self.ensure_batch_runs(1)?;
            self.ensure_result_values(selection.len().saturating_mul(3).saturating_add(1))?;
            selections.push(selection);
        }
        // The rows any objective selects, in candidate order, and each
        // objective's selection as indices into them.
        let mut row_of = vec![None; candidates.as_ref().map_or(0, Vec::len)];
        for &candidate in selections.iter().flatten() {
            row_of[candidate] = Some(0);
        }
        let mut rows = Vec::new();
        for (candidate, target) in candidates.into_iter().flatten().enumerate() {
            if let Some(row) = row_of[candidate].as_mut() {
                *row = rows.len();
                rows.push(target);
            }
        }
        let selections = selections
            .into_iter()
            .map(|selection| {
                selection
                    .into_iter()
                    .filter_map(|candidate| row_of[candidate])
                    .collect()
            })
            .collect();
        Ok(DcSensitivityDeck::new(flat, rows, selections))
    }

    /// One objective's result at one converged point: each row read from
    /// the point's tangents where one answers it, otherwise taken as
    /// [`Self::run_sensitivity_dc_complete_with_abort`] describes. `moved`
    /// holds the nominal values the point moved without moving the deck's.
    #[allow(clippy::too_many_arguments)]
    fn dc_sensitivity_objective(
        &self,
        deck: &DcSensitivityDeck,
        objective: usize,
        tangents: Option<&ObjectiveTangents>,
        point: &mut DcSensitivityPointDeck<'_>,
        moved: MovedNominals<'_>,
        nominal_result: &SimulationResult,
        resolved_drop: Option<Value>,
        output: &AcSensitivityOutput,
        progress: Option<&StudyProgress<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<SensitivityResult, SimulationError> {
        let nominal_output =
            resolved_drop.unwrap_or(Self::dc_sensitivity_output_value(nominal_result, output)?);
        let output_name = Self::sensitivity_output_name(output, |node| {
            nominal_result.node_names.get(node).map(String::as_str)
        })?;
        let mut result = SensitivityResult::new(&output_name, nominal_output, output.unit());
        let selection = &deck.selections[objective];
        result.sensitivities.reserve(selection.len());

        let mut runs = 1;
        let count = selection.len();
        let mut linear_rows = HashMap::new();
        if Self::linear_device_deck(&deck.flat, false)
            && selection
                .iter()
                .any(|&row| Self::linear_device_index(&deck.rows[row]).is_some())
        {
            let (engine, _, flat) = point.get(abort)?;
            if let Some(batch) = engine.linear_device_sensitivities(
                flat,
                output,
                selection.iter().map(|&row| (row, &deck.rows[row])),
                None,
                &mut runs,
                abort,
            )? {
                linear_rows = batch.derivatives;
            }
        }
        let mut one_sided = Vec::new();
        for (index, &row) in selection.iter().enumerate() {
            let start = 0.6 + 0.35 * index as f64 / count as f64;
            let end = 0.6 + 0.35 * (index + 1) as f64 / count as f64;
            let stage = progress
                .map(|progress| {
                    progress.report(start)?;
                    Ok::<_, SimulationError>(progress.stage(start, end))
                })
                .transpose()?;
            let abort: &dyn AbortSignal = match &stage {
                Some(stage) => stage,
                None => abort,
            };
            let mut target = deck.rows[row].clone();
            match &target.location {
                AcSensitivityLocation::SourceDc { element_index } => {
                    let element = &deck.flat.elements[*element_index];
                    if let Some((source, value)) = moved.swept_source
                        && element.name.eq_ignore_ascii_case(source)
                        && let ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) =
                            &element.kind
                    {
                        target.nominal_value = crate::engine::extract_dc_value_with_limits(
                            &spec.clone().with_dc_value(value),
                            self.config.spice_dialect,
                            self.config.resource_limits,
                        );
                    } else if let Some((_, value)) = moved
                        .sources
                        .iter()
                        .find(|(source, _)| element.name.eq_ignore_ascii_case(source))
                    {
                        target.nominal_value = *value;
                    }
                }
                AcSensitivityLocation::DesignParameter { name } => {
                    if let Some((parameter, value)) = moved.parameter
                        && name.eq_ignore_ascii_case(parameter)
                    {
                        target.nominal_value = value;
                    }
                }
                _ => {}
            }
            let linear = linear_rows.remove(&row);
            let residual = tangents
                .and_then(|tangents| tangents.residuals.get(&row))
                .and_then(|tangent| tangent.derivative(nominal_output));
            let derivative =
                if let AcSensitivityLocation::DesignParameter { name } = &target.location {
                    let (engine, netlist, _) = point.get(abort)?;
                    engine
                        .design_parameter_derivatives(
                            netlist,
                            output,
                            name,
                            target.nominal_value,
                            None,
                            None,
                            &mut runs,
                            abort,
                        )?
                        .derivative[0]
                        .re
                } else if let Some(derivative) =
                    tangents.and_then(|tangents| tangents.sources.get(&row))
                {
                    *derivative
                } else if let Some(derivative) = linear {
                    derivative[0].re
                } else if let Some((derivative, forward_only)) = residual {
                    if forward_only {
                        one_sided.push(target.vector_name.clone());
                    }
                    derivative
                } else {
                    // Neither side could be assembled at the converged
                    // solution (both refused, or the parameter changes the
                    // unknowns): the re-solved finite difference, which
                    // refuses the row by name if it cannot resolve it.
                    let (engine, _, flat) = point.get(abort)?;
                    let h = Self::complete_sensitivity_step(&target);
                    engine.refine_sensitivity(
                        &target.vector_name,
                        target.nominal_value,
                        h,
                        &[Complex64::new(nominal_output, 0.0)],
                        &mut runs,
                        abort,
                        |candidate| {
                            let mut perturbed = flat.clone();
                            Self::apply_ac_sensitivity_target(&mut perturbed, &target, candidate)?;
                            let point = engine.run_dc_op_state_with_startup_and_abort(
                                &perturbed,
                                DcOpStartup::Automatic { use_hints: true },
                                abort,
                            )?;
                            Ok(vec![Complex64::new(output.dc_observation(&point)?, 0.0)])
                        },
                    )?[0]
                        .re
                };
            if !derivative.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "DC sensitivity '{}' produced a non-finite derivative",
                    target.vector_name
                )));
            }
            result.add(Sensitivity::new_named(
                &target.vector_name,
                &target.element,
                target.element_type,
                &target.parameter,
                target.nominal_value,
                derivative,
                nominal_output,
            ));
            if let Some(progress) = progress {
                progress.report(end)?;
            }
        }
        if !one_sided.is_empty() {
            log::warn!(
                "[sens.one_sided] {output_name}: {} row(s) not differentiable at their nominal \
                 value report the forward one-sided derivative: {}",
                one_sided.len(),
                one_sided.join(", ")
            );
        }
        result.one_sided = one_sided;
        Ok(result)
    }

    /// Differentiate one AC probe, at every frequency, with respect to the
    /// variables a filter list names.
    ///
    /// The variable universe, the `PARAM:` rule, the empty-filter default and
    /// the total-derivative semantics are exactly those of
    /// [`Self::run_sensitivity_dc_complete_with_abort`], and so is the method of record:
    /// exact for a design parameter, eligible R/L/C field or AC source drive
    /// on a qualified linear deck, refined finite
    /// differences otherwise. The returned derivatives are complex and
    /// unnormalized, matching SPICE `.SENS AC` semantics; normalized,
    /// magnitude and phase derivatives are retained alongside them, every row
    /// taken against the one nominal output this study solved.
    pub fn run_sensitivity_ac_complete(
        &self,
        netlist: &Netlist,
        output: AcSensitivityOutput,
        frequencies: &[Value],
        filters: &[String],
    ) -> Result<AcSensitivityResult, SimulationError> {
        self.run_sensitivity_ac_complete_with_abort(netlist, output, frequencies, filters, &NoAbort)
    }

    /// Complete AC sensitivity with cooperative cancellation.
    pub fn run_sensitivity_ac_complete_with_abort(
        &self,
        netlist: &Netlist,
        output: AcSensitivityOutput,
        frequencies: &[Value],
        filters: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<AcSensitivityResult, SimulationError> {
        let progress = StudyProgress::new(abort)?;
        let setup = progress.stage(0.0, 0.1);
        let abort: &dyn AbortSignal = &setup;
        if frequencies.is_empty()
            || frequencies
                .iter()
                .any(|frequency| !frequency.is_finite() || *frequency < 0.0)
        {
            return Err(SimulationError::Circuit(
                "AC sensitivity frequencies must be a non-empty list of finite, non-negative values"
                    .to_string(),
            ));
        }
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        let flat = self.flattened_sensitivity_netlist(netlist, abort)?;
        self.ensure_sensitivity_capability(&flat, abort)?;
        Self::validate_design_parameter_filters(&flat, filters, "AC")?;
        let candidates = Self::collect_ac_sensitivity_targets(
            &flat,
            self.config.spice_dialect,
            self.config.resource_limits,
        )?
        .into_iter()
        .chain(Self::collect_design_parameter_targets(netlist))
        .collect::<Vec<_>>();
        Self::refuse_dead_sensitivity_filters(&candidates, filters, "AC", "parameter")?;
        let targets = Self::select_sensitivity_targets(candidates, filters);
        if targets.is_empty() {
            return Err(SimulationError::Circuit(
                "AC sensitivity cannot run: the flattened circuit has no eligible real-valued parameters"
                    .to_string(),
            ));
        }
        self.ensure_batch_runs(1)?;
        // Count numerical slots, including unavailable derived samples and
        // each retained nominal parameter; a complex sample occupies two.
        self.ensure_result_values(
            frequencies
                .len()
                .saturating_mul(targets.len().saturating_mul(6).saturating_add(3))
                .saturating_add(targets.len()),
        )?;

        progress.report(0.1)?;
        let nominal = progress.stage(0.1, 0.2);
        let abort: &dyn AbortSignal = &nominal;
        // The nominal sweep already passed admission above. Sharing its
        // solution with the grouped adjoint still charges both runs.
        let mut runs = 1;
        let mut levels;
        let mut sweep = None;
        let (output_name, nominal_output, mut linear_rows) = if let Some(batch) = self
            .linear_device_sensitivities(
                &flat,
                &output,
                targets.iter().enumerate(),
                Some(frequencies),
                &mut runs,
                abort,
            )? {
            (batch.output, batch.nominal, batch.derivatives)
        } else {
            // A zero bias can make a source disappear during resistor
            // conditioning. Reuse one layout for the nominal and every
            // trial so a change of coordinates cannot mimic a response.
            levels = HashMap::new();
            for (index, target) in targets.iter().enumerate() {
                if index.is_multiple_of(4096) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if target.nominal_value == 0.
                    && let AcSensitivityLocation::SourceDc { element_index } = target.location
                {
                    let step = Self::complete_sensitivity_step(target);
                    levels.insert(
                        flat.elements[element_index].name.as_str(),
                        refinement::zero_bias_levels(step),
                    );
                }
            }
            if !levels.is_empty() {
                sweep = Some(DcSourceSweep::Bias(&levels));
            }
            let (name, nominal) =
                self.ac_sensitivity_sweep(&flat, &output, frequencies, sweep, abort)?;
            (name, nominal, HashMap::new())
        };
        let mut sensitivities = Vec::with_capacity(targets.len());
        let count = targets.len();
        for (index, target) in targets.into_iter().enumerate() {
            let start = 0.2 + 0.75 * index as f64 / count as f64;
            let end = 0.2 + 0.75 * (index + 1) as f64 / count as f64;
            progress.report(start)?;
            let work = progress.stage(start, end);
            let abort: &dyn AbortSignal = &work;
            let derivative =
                if let AcSensitivityLocation::DesignParameter { name } = &target.location {
                    self.design_parameter_derivatives(
                        netlist,
                        &output,
                        name,
                        target.nominal_value,
                        Some(frequencies),
                        None,
                        &mut runs,
                        abort,
                    )?
                    .derivative
                } else if let Some(derivative) = linear_rows.remove(&index) {
                    derivative
                } else {
                    let h = Self::complete_sensitivity_step(&target);
                    self.refine_sensitivity(
                        &target.vector_name,
                        target.nominal_value,
                        h,
                        &nominal_output,
                        &mut runs,
                        abort,
                        |candidate| {
                            let mut trial = flat.clone();
                            Self::apply_ac_sensitivity_target(&mut trial, &target, candidate)?;
                            self.ac_sensitivity_sweep(&trial, &output, frequencies, sweep, abort)
                                .map(|(_, values)| values)
                        },
                    )?
                };
            sensitivities.push(Self::complete_ac_sensitivity_trace(
                &target,
                &nominal_output,
                derivative,
                abort,
            )?);
            progress.report(end)?;
        }

        progress.complete(AcSensitivityResult {
            output: output_name,
            output_unit: output.unit(),
            frequencies: frequencies.to_vec(),
            output_values: nominal_output,
            sensitivities,
        })
    }

    /// Run one authored `.SENS` card.
    ///
    /// The card names its output probe the way the deck does and may request
    /// an AC sweep. This resolves the probe against the elaborated circuit,
    /// builds the sweep grid from the card's own frequency specification, and
    /// selects the DC or AC driver accordingly. Which of the two a `.SENS AC`
    /// card selects is analysis semantics, so it is decided here rather than
    /// on each frontend.
    ///
    /// The card's device specifications are the one filter list: a glob
    /// selects a device, one owner's parameter (`M1:W`, `RMOD:*`) or a vector
    /// name; `PARAM:<glob>` — and only that spelling — selects the deck's
    /// design parameters; no specification at all means every device and model
    /// variable and no design parameter, so `.SENS V(out)` answers what it
    /// always answered.
    pub fn run_sensitivity_from_card_with_abort(
        &self,
        netlist: &Netlist,
        card: &crate::netlist::AnalysisCommand,
        abort: &dyn AbortSignal,
    ) -> Result<SensitivityCardResult, SimulationError> {
        use crate::netlist::AnalysisCommand;

        let progress = StudyProgress::new(abort)?;
        let setup = progress.stage(0.0, 0.05);
        let abort: &dyn AbortSignal = &setup;
        let AnalysisCommand::Sensitivity {
            output_node,
            reference_node,
            output_is_current,
            filters,
            ac_sweep,
        } = card
        else {
            return Err(SimulationError::Netlist(
                "run_sensitivity_from_card_with_abort was given a card that is not .SENS"
                    .to_owned(),
            ));
        };
        // Deck options can add or remove internal lead nodes. Resolve
        // authored probes in the same namespace as the sensitivity solve.
        let rebound = self.ambient_deck(netlist, abort)?;
        let netlist = rebound.as_deref().unwrap_or(netlist);
        let engine = self.resolved_for_netlist(netlist);
        let frequencies = ac_sweep
            .as_ref()
            .map(|sweep| {
                super::sp::card_frequency_grid(
                    sweep.variation,
                    sweep.points,
                    sweep.start_freq,
                    sweep.stop_freq,
                    engine.config.resource_limits.max_result_values,
                    abort,
                )
            })
            .transpose()?;
        let output = if *output_is_current {
            AcSensitivityOutput::BranchCurrent(output_node.clone())
        } else {
            let resolver = super::NodeResolver::build_with_abort(&engine, netlist, abort)?;
            AcSensitivityOutput::Voltage {
                positive: resolver.resolve(output_node, ".SENS output")?,
                negative: resolver
                    .resolve_reference(reference_node.as_deref(), ".SENS reference")?,
            }
        };
        progress.report(0.05)?;
        let work = progress.stage(0.05, 0.95);
        let abort: &dyn AbortSignal = &work;
        let result = match frequencies {
            None => engine
                .run_sensitivity_dc_complete_with_abort(netlist, output, filters, abort)
                .map(SensitivityCardResult::Dc),
            Some(frequencies) => engine
                .run_sensitivity_ac_complete_with_abort(
                    netlist,
                    output,
                    &frequencies,
                    filters,
                    abort,
                )
                .map(SensitivityCardResult::Ac),
        }?;
        progress.complete(result)
    }
}

/// What one authored `.SENS` card produced.
///
/// A bare `.SENS` is a DC study of the converged operating point; `.SENS ... AC`
/// is a frequency-domain study whose derivatives are complex. They are
/// different result shapes, not two encodings of one, so the card runner names
/// which it produced instead of flattening either into the other.
#[derive(Debug, Clone)]
pub enum SensitivityCardResult {
    /// A `.SENS` card with no `AC` clause.
    Dc(SensitivityResult),
    /// A `.SENS ... AC` card.
    Ac(AcSensitivityResult),
}

impl SensitivityCardResult {
    /// Numeric slots retained by the complete authored study.
    pub fn retained_value_count(&self) -> usize {
        match self {
            Self::Dc(result) => result.retained_value_count(),
            Self::Ac(result) => result.retained_value_count(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::Engine;
    use super::sensitivity_three_point;

    #[test]
    fn sensitivity_parameter_metadata_overrides_name_heuristics() {
        use crate::xspice::ParamSpec;
        let specs = [
            ParamSpec::real("mode", 1.0),
            ParamSpec::boolean("fraction", true),
            ParamSpec::integer("span", 3),
            ParamSpec::integer_vector("indices", vec![1]),
            ParamSpec::real_vector("values", vec![1.0]),
        ];
        assert!(Engine::is_continuous_sensitivity_parameter(
            "MODE",
            Some(&specs),
            false
        ));
        for name in ["fraction", "span", "indices"] {
            for vector in [false, true] {
                assert!(!Engine::is_continuous_sensitivity_parameter(
                    name,
                    Some(&specs),
                    vector
                ));
            }
        }
        assert!(Engine::is_continuous_sensitivity_parameter(
            "values",
            Some(&specs),
            true
        ));
        assert!(!Engine::is_continuous_sensitivity_parameter(
            "values",
            Some(&specs),
            false
        ));
    }

    #[test]
    fn sensitivity_xspice_target_collection_excludes_discrete_and_nonnumeric_channels() {
        for alias in [false, true] {
            let model = if alias { "demo" } else { "print_param_types" };
            let card = if alias {
                ".model demo print_param_types(integer=3 real=2 string=123 complex=4 integer_array=[1 2] real_array=[1 2])\n"
            } else {
                ""
            };
            let netlist = Netlist::parse(&format!(
                "Parameter types\nV1 in 0 1\nA1 [in] {model} integer=3 real=2 string=123 complex=4 integer_array=[1 2] real_array=[1 2]\n{card}.end\n"
            )).unwrap();
            let targets = Engine::collect_ac_sensitivity_targets(
                &netlist,
                crate::config::SpiceDialect::BestAvailable,
                crate::resource::ResourceLimits::default(),
            )
            .unwrap();
            let mut names = targets
                .iter()
                .map(|target| target.vector_name.to_ascii_uppercase())
                .collect::<Vec<_>>();
            names.sort();
            let mut expected = vec!["A1_REAL", "A1_REAL_ARRAY[0]", "A1_REAL_ARRAY[1]", "V1"];
            if alias {
                expected.extend(["DEMO:REAL", "DEMO:REAL_ARRAY[0]", "DEMO:REAL_ARRAY[1]"]);
            }
            expected.sort();
            assert_eq!(names, expected);
        }
    }
    use crate::analysis::AcSensitivityOutput;
    use crate::netlist::AnalysisCommand;
    use crate::netlist::{StepCommand, StepSweep, StepTarget};
    use crate::{Complex64, Netlist};

    #[test]
    fn parameter_replay_preserves_the_runtime_statistical_seed() {
        let source = "seeded sensitivity\n.options seed=7\n.param p=1k draw={aunif(0,1)}\nV1 in 0 1\nR1 in out {p}\nR2 out 0 {1k+draw}\n.end\n";
        let original = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                statistical_seed: Some(u64::MAX),
                ..Default::default()
            },
        )
        .unwrap();
        let (replayed, references) = Engine::create_perturbed_netlist_multi_with_abort(
            &original,
            &[("p".to_owned(), 2000.0)],
            &crate::abort_signal::NoAbort,
        )
        .unwrap();
        assert_eq!(references, 1);
        assert_eq!(replayed.params.get("p"), Some(2000.0));
        assert_eq!(replayed.params.get("draw"), original.params.get("draw"));
        assert_eq!(replayed.params.random().seed(), u64::MAX);
        assert_eq!(replayed.options.seed, Some(u64::MAX));
        assert!(original.source_text.as_deref().unwrap().contains("seed=7"));
    }

    #[test]
    fn complete_sensitivity_preserves_cancellation_during_perturbations() {
        use crate::abort_signal::CountingAbort;
        let netlist = Netlist::parse(
            "sensitivity cancellation\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nR2 out 0 1k\n.end\n",
        )
        .unwrap();
        let engine = Engine::default();
        for ac in [false, true] {
            let run = |abort: &CountingAbort| {
                let output = AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                };
                if ac {
                    engine
                        .run_sensitivity_ac_complete_with_abort(
                            &netlist,
                            output,
                            &[1e3],
                            &[],
                            abort,
                        )
                        .map(|_| ())
                } else {
                    engine
                        .run_sensitivity_dc_complete_with_abort(&netlist, output, &[], abort)
                        .map(|_| ())
                }
            };
            let baseline = CountingAbort::new(usize::MAX);
            run(&baseline).unwrap();
            for slice in 1..=16 {
                let abort = CountingAbort::new((baseline.count() - 1) * slice / 16);
                let error = run(&abort).expect_err("analysis must stop after cancellation");
                assert!(
                    matches!(error, crate::SimulationError::Aborted),
                    "AC={ac}, slice={slice}: {error}"
                );
            }
        }
    }

    #[test]
    fn default_ac_sensitivity_resolves_femtofarad_capacitances() {
        let capacitance = 100e-15;
        let resistance = 1e3;
        let frequency = 1.0 / (std::f64::consts::TAU * resistance * capacitance);
        let netlist = Netlist::parse(
            "small capacitance\n.param cv=100f\nV1 in 0 AC 1\nR1 in out 1k\nC1 out 0 {cv}\n.end\n",
        )
        .unwrap();
        let engine = Engine::default();
        let derivative = engine
            .run_sensitivity_ac(&netlist, 2, "cv", capacitance, &[frequency], None)
            .unwrap()[0];
        // |H| = 1 / sqrt(1 + (wRC)^2), evaluated at wRC = 1.
        let expected = -1.0 / (2.0_f64.sqrt().powi(3) * capacitance);
        assert!(
            (derivative / expected - 1.0).abs() < 2e-6,
            "{derivative} vs {expected}"
        );
    }

    #[test]
    fn sensitivity_postprocessing_preserves_cancellation_and_rejects_nonfinite_derivatives() {
        let netlist = Netlist::parse("Postprocessing\nR1 out 0 1\n.end\n").unwrap();
        let target = Engine::collect_ac_sensitivity_targets(
            &netlist,
            crate::config::SpiceDialect::BestAvailable,
            crate::resource::ResourceLimits::default(),
        )
        .unwrap()
        .remove(0);
        let one = Complex64::new(1.0, 0.0);
        let result = Engine::complete_ac_sensitivity_trace(
            &target,
            &[one],
            vec![Complex64::new(f64::NAN, 0.0)],
            &crate::abort_signal::NoAbort,
        );
        assert!(result.unwrap_err().to_string().contains("non-finite"));
        let abort = crate::abort_signal::CountingAbort::new(1);
        let result = Engine::complete_ac_sensitivity_trace(&target, &[one], vec![one], &abort);
        assert!(matches!(result, Err(crate::SimulationError::Aborted)));
        assert_eq!(abort.count(), 2);
    }

    #[test]
    fn sensitivity_stencils_preserve_nonuniform_coordinates_and_wide_cancellation() {
        for (points, values, expected) in [
            ([1.0, 2.0, 4.0], [1.0, 4.0, 16.0], 2.0),
            ([1.0, 0.0, -2.0], [1.0, 0.0, 4.0], 2.0),
            ([0.0, -1e308, 1e308], [0.0, -1e308, 1e308], 1.0),
            ([0.0, 1e-300, 2e-300], [1e308; 3], 0.0),
        ] {
            assert_eq!(sensitivity_three_point(points, values).unwrap(), expected);
        }
        assert_eq!(
            sensitivity_three_point([0.0, -1e308, 1e308], [0.0, -1e308, 1e308]).unwrap(),
            1.0
        );
        assert!(sensitivity_three_point([0.0, 1.0, 1.0], [0.0, 1.0, 1.0]).is_err());
        assert!(sensitivity_three_point([0.0, 5e307, 1e308], [0.0, 5e-309, 1e-308]).is_err());
    }

    #[test]
    fn sensitivity_scalar_accepts_finite_samples_with_an_overflowing_span() {
        let netlist =
            Netlist::parse("Wide scalar sensitivity\n.param p=0\nV1 out 0 {p}\n.end\n").unwrap();
        assert_eq!(
            Engine::default()
                .run_sensitivity(&netlist, 1, "p", 0.0, Some(1e308))
                .unwrap(),
            1.0
        );
    }

    #[test]
    fn sensitivity_availability_preserves_absolute_ac_derivatives() {
        use crate::analysis::{SensitivityUnavailability as Reason, SensitivityValue};
        let netlist =
            Netlist::parse("Zero output\nV1 out 0 DC 0 AC 0\nR1 out 0 1\n.end\n").unwrap();
        let result = Engine::default()
            .run_sensitivity_ac_complete(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 1,
                    negative: None,
                },
                &[1.0],
                &[],
            )
            .unwrap();
        assert_eq!(result.output_values[0], Complex64::new(0.0, 0.0));
        for trace in &result.sensitivities {
            assert_eq!(trace.normalized[0].reason(), Some(Reason::ZeroOutput));
            assert_eq!(trace.phase[0].reason(), Some(Reason::ZeroOutput));
            if trace.absolute[0] == Complex64::new(0.0, 0.0) {
                assert_eq!(trace.magnitude[0].value(), Some(0.0));
            } else {
                assert_eq!(
                    trace.magnitude[0].reason(),
                    Some(Reason::NondifferentiableMagnitude)
                );
            }
        }
        let amplitude = result
            .sensitivities
            .iter()
            .find(|trace| trace.absolute[0] == Complex64::new(1.0, 0.0))
            .unwrap();
        assert_eq!(amplitude.magnitude[0].value(), None);

        let mut target = Engine::collect_ac_sensitivity_targets(
            &netlist,
            crate::config::SpiceDialect::BestAvailable,
            crate::resource::ResourceLimits::default(),
        )
        .unwrap()
        .remove(0);
        target.nominal_value = 1e200;
        let trace = Engine::complete_ac_sensitivity_trace(
            &target,
            &[Complex64::new(1e-200, 0.0)],
            vec![Complex64::new(1e200, 1e200)],
            &crate::abort_signal::NoAbort,
        )
        .unwrap();
        assert_eq!(trace.absolute[0], Complex64::new(1e200, 1e200));
        assert_eq!(trace.normalized[0].reason(), Some(Reason::OutOfRange));
        assert_eq!(trace.magnitude[0].value(), Some(1e200));
        assert_eq!(trace.phase[0].reason(), Some(Reason::OutOfRange));
        assert_eq!(
            SensitivityValue::decibels(Complex64::new(0.0, 0.0), amplitude.absolute[0]).reason(),
            Some(Reason::ZeroOutput)
        );
        for scale in [1e-300, 1.0, 1e308] {
            let value = Complex64::new(scale, scale);
            assert!(
                (SensitivityValue::decibels(value, value).value().unwrap()
                    / (20.0 / std::f64::consts::LN_10)
                    - 1.0)
                    .abs()
                    < 1e-14
            );
        }
    }

    #[test]
    fn complete_ac_sensitivity_preserves_derived_traces_at_extreme_scales() {
        let engine = Engine::default();
        for current in [1e-200, 1e200] {
            for phase in [0, 60] {
                let netlist = Netlist::parse(&format!(
                    "AC sensitivity scale\nI1 0 out AC {current:e} {phase}\nR1 out 0 1\n.end\n"
                ))
                .unwrap();
                let result = engine
                    .run_sensitivity_ac_complete(
                        &netlist,
                        AcSensitivityOutput::Voltage {
                            positive: 1,
                            negative: None,
                        },
                        &[1.0],
                        &["R1".into()],
                    )
                    .unwrap();
                let trace = result.get("R1").unwrap();
                assert!(
                    (trace.normalized[0].value().unwrap() - Complex64::new(1.0, 0.0)).norm()
                        < 2e-10,
                    "{trace:?}"
                );
                assert!(
                    (trace.magnitude[0].value().unwrap() / current - 1.0).abs() < 2e-10,
                    "{trace:?}"
                );
                assert!(trace.phase[0].value().unwrap().abs() < 2e-10, "{trace:?}");
            }
        }
    }

    #[test]
    fn complete_ac_sensitivity_one_sided_capacitance_keeps_finite_large_output_derivatives() {
        let netlist = Netlist::parse(
            "Boundary capacitance\nI1 0 out AC 1e308\nR1 out 0 1\nC1 out 0 0\n.end\n",
        )
        .unwrap();
        let result = Engine::default()
            .run_sensitivity_ac_complete(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 1,
                    negative: None,
                },
                &[0.01],
                &["C1".into()],
            )
            .unwrap();
        let trace = result.get("C1").unwrap();
        let omega = std::f64::consts::TAU * 0.01;
        assert_eq!(trace.absolute[0].re, 0.0);
        assert!(
            (trace.absolute[0].im / (-omega * 1e308) - 1.0).abs() < 2e-12,
            "{trace:?}"
        );
        assert_eq!(
            trace.normalized[0].value().unwrap(),
            Complex64::new(0.0, 0.0)
        );
        assert_eq!(trace.magnitude[0].value().unwrap(), 0.0);
        assert!((trace.phase[0].value().unwrap() / -omega - 1.0).abs() < 2e-12);
    }

    #[test]
    fn sensitivity_refuses_unrepresentable_perturbations() {
        assert!(Engine::sensitivity_step(1.0, Some(f64::MIN_POSITIVE)).is_err());
        assert!(
            Engine::sensitivity_step(f64::MAX, None)
                .unwrap()
                .is_finite()
        );
        assert_eq!(
            Engine::sensitivity_step(0.0, Some(f64::MAX)).unwrap(),
            f64::MAX
        );
        assert!(Engine::sensitivity_step(f64::from_bits(2), None).unwrap() > 0.0);
    }

    #[test]
    fn parameter_replay_honors_mid_build_cancellation() {
        let netlist =
            Netlist::parse("override cancellation\n.param p=1\nR1 1 0 {p}\n.end\n").unwrap();
        let abort = crate::abort_signal::CountingAbort::new(1);
        let error = Engine::create_perturbed_netlist_multi_with_abort(
            &netlist,
            &[("P".to_string(), 2.0)],
            &abort,
        )
        .expect_err("parameter replay must poll while applying overrides");
        assert!(matches!(error, crate::SimulationError::Aborted));
        assert!(abort.count() >= 2);
    }

    #[test]
    fn parameter_replay_evaluates_dependencies_after_the_override() {
        use crate::netlist::expr::{
            ParameterRedefinitionDiagnosticPolicy, ParameterRedefinitionPolicy,
        };
        let source = "Parameter dependencies\n.param base=2 derived={3*base} factor=1\n\
            V1 in 0 1\nE1 out 0 in 0 {derived*factor}\n.end\n";
        for policy in [
            ParameterRedefinitionPolicy::UseFirst,
            ParameterRedefinitionPolicy::UseLast,
        ] {
            let netlist = Netlist::parse_with_options(
                source,
                crate::netlist::NetlistParseOptions {
                    parameter_redefinition_policy: policy,
                    parameter_redefinition_diagnostic_policy:
                        ParameterRedefinitionDiagnosticPolicy::Error,
                    ..Default::default()
                },
            )
            .unwrap();
            let (first, _) =
                Engine::create_perturbed_netlist_multi(&netlist, &[("base".into(), 3.0)]).unwrap();
            assert_eq!(first.params.get("derived"), Some(9.0));
            assert_eq!(first.source_text.as_deref(), Some(source));
            assert!(first.diagnostics.is_empty());
            let (second, _) =
                Engine::create_perturbed_netlist_multi(&first, &[("factor".into(), 2.0)]).unwrap();
            assert_eq!(second.params.get("derived"), Some(9.0));
            assert_eq!(second.params.get("factor"), Some(2.0));
            let result = Engine::default().run_dc_op(&second).unwrap();
            assert!((result.voltage(2) - 18.0).abs() < 1e-10);
        }
    }

    #[test]
    fn parameter_studies_use_defined_parameters_including_indirect_and_zero_influence() {
        let engine = Engine::default();
        for (source, expected) in [
            (
                "Aliases\n.param base=2 derived={3*base}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {derived}\n.end\n",
                3.0_f64,
            ),
            (
                "Deferred aliases\n.param base=2 derived={3*base}\nV1 in 0 DC 1 AC 1\nR1 in out {derived}\nR2 out 0 6\n.end\n",
                -0.125,
            ),
            (
                "Function dependency\n.param base=2 derived={3*base}\n.func gain(x) {derived*x}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {gain(2)}\n.end\n",
                6.0,
            ),
            (
                "Behavioral dependency\n.param base=2 derived={3*base}\nV1 in 0 DC 1 AC 1\nB1 out 0 V=derived*V(in)\n.end\n",
                3.0,
            ),
            (
                "Local shadow\n.param base=2 derived={3*base}\nV1 in 0 DC 1 AC 1\nX1 in out buffer\n.subckt buffer a b\n.param derived=7\nE1 b 0 a 0 {derived}\n.ends\n.end\n",
                0.0,
            ),
            (
                "Deferred replaced alias\n.param base=2 derived={3*base}\nV1 in 0 DC 1 AC 1\nB1 out 0 V={derived*V(in)}\n.param derived=7\n.end\n",
                0.0,
            ),
        ] {
            let netlist = Netlist::parse(source).unwrap();
            let dc = engine
                .run_sensitivity(&netlist, 2, "base", 2.0, None)
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            let ac = engine
                .run_sensitivity_ac(&netlist, 2, "base", 2.0, &[1.0], None)
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            let tolerance = expected.abs() * 1e-8;
            assert!((dc - expected).abs() <= tolerance, "{source}: {dc}");
            assert!((ac[0] - expected).abs() <= tolerance, "{source}: {ac:?}");
        }
    }

    #[test]
    fn parameter_studies_reject_undefined_node_and_function_argument_names() {
        let engine = Engine::default();
        for source in [
            "Node collision\nV1 base 0 DC 1 AC 1\nE1 out 0 base 0 7\n.end\n",
            "Formal collision\n.func gain(base) {3*base}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {gain(7)}\n.end\n",
        ] {
            for retain_source in [true, false] {
                let mut netlist = Netlist::parse(source).unwrap();
                if !retain_source {
                    netlist.source_text = None;
                }
                for error in [
                    engine
                        .run_sensitivity(&netlist, 2, "base", 2.0, None)
                        .unwrap_err(),
                    engine
                        .run_sensitivity_ac(&netlist, 2, "base", 2.0, &[1.0], None)
                        .unwrap_err(),
                ] {
                    assert!(error.to_string().contains("not bound"), "{source}: {error}");
                }
            }
        }
    }

    #[test]
    fn parameter_replay_enforces_retained_input_limits_and_finite_values() {
        use crate::resource::{ResourceKind, ResourceLimits};
        use crate::{NoAbort, Value};
        let source = "Replay limits\n.param p=1\nR1 1 0 {p}\n.end\n";
        for retain_source in [true, false] {
            let mut netlist = Netlist::parse(source).unwrap();
            // Cover retained source and programmatically materialized netlists.
            if !retain_source {
                netlist.source_text = None;
            }
            let bytes = netlist.retained_source_bytes() + "P".len() + std::mem::size_of::<Value>();
            let limits = ResourceLimits::default().with(|limits| limits.max_netlist_bytes = bytes);
            let (perturbed, _) = Engine::create_perturbed_netlist_multi_with_limits_and_abort(
                &netlist,
                &[("p".into(), 2.0)],
                limits,
                &NoAbort,
            )
            .unwrap();
            let mut engine = Engine::default();
            engine.config.resource_limits = limits;
            engine.build_circuit(&perturbed).unwrap();
            engine.config.resource_limits.max_netlist_bytes = bytes - 1;
            assert!(matches!(engine.build_circuit(&perturbed),
                Err(crate::SimulationError::ResourceLimit(error)) if error.resource == ResourceKind::NetlistBytes));
            assert!(
                matches!(Engine::create_perturbed_netlist_multi_with_limits_and_abort(
                &netlist, &[("p".into(), 2.0)], engine.config.resource_limits, &NoAbort,
            ), Err(crate::SimulationError::ResourceLimit(error)) if error.resource == ResourceKind::NetlistBytes)
            );
            for invalid in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                assert!(matches!(
                    Engine::create_perturbed_netlist_multi(&netlist, &[("p".into(), invalid)]),
                    Err(crate::SimulationError::Circuit(_))
                ));
            }
        }
    }

    #[test]
    fn parameter_replay_preserves_local_shadowing_and_global_namespace() {
        let source = "Local parameter\n.param gain=2\nV1 in 0 1\nX1 in out buffer\n\
            .subckt buffer a b\n.param gain=7\nE1 b 0 a 0 {gain}\n.ends\n.end\n";
        let netlist = Netlist::parse(source).unwrap();
        let (perturbed, _) =
            Engine::create_perturbed_netlist_multi(&netlist, &[("gain".into(), 3.0)]).unwrap();
        let result = Engine::default().run_dc_op(&perturbed).unwrap();
        assert!((result.voltage(2) - 7.0).abs() < 1e-10);
        let source =
            "Global parameter\n.GLOBAL_PARAM gain=2\nV1 in 0 1\nE1 out 0 in 0 {gain}\n.end\n";
        let netlist = Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .unwrap();
        let (perturbed, _) =
            Engine::create_perturbed_netlist_multi(&netlist, &[("gain".into(), 3.0)]).unwrap();
        assert!(!perturbed.params.has_parameter_binding("gain"));
        assert_eq!(perturbed.params.get("gain"), Some(3.0));
        let result = Engine::default().run_dc_op(&perturbed).unwrap();
        assert!((result.voltage(2) - 3.0).abs() < 1e-10);
    }

    #[test]
    fn parameter_replay_preserves_draws_from_overridden_defaults() {
        let netlist = Netlist::parse(
            "Overridden draw\n.options seed=7\n\
            .param chosen={aunif(0,1)} following={aunif(0,1)}\n\
            V1 out 0 {chosen+following}\n.end\n",
        )
        .unwrap();
        let (perturbed, _) =
            Engine::create_perturbed_netlist_multi(&netlist, &[("chosen".into(), 3.0)]).unwrap();
        assert_eq!(perturbed.params.get("chosen"), Some(3.0));
        assert_eq!(
            perturbed.params.get("following"),
            netlist.params.get("following")
        );
    }

    const PARAMETRIC_DIVIDER: &str = "\
Parametric divider
.param rval=1k
V1 1 0 10
R1 1 2 {rval}
R2 2 0 1k
.end
";

    const MODEL_STEP_DECK: &str = "\
Model step deck
V1 1 0 10
R1 1 2 RMOD L=10u W=1u
R2 2 0 1k
.model RMOD R RSH=100
.end
";

    /// Same divider but with `rval` referenced bare in the value position
    /// instead of inside a brace expression.
    const BARE_REFERENCE_DIVIDER: &str = "\
Parametric divider, bare reference
.param rval=1k
V1 1 0 10
R1 1 2 rval
R2 2 0 1k
.end
";

    const ORPHAN_PARAM_DIVIDER: &str = "\
Divider with an unreferenced parameter
.param rval=1k
.param orphan=42
V1 1 0 DC 10 AC 1
R1 1 2 {rval}
R2 2 0 1k
.end
";

    /// Analytic dV(2)/drval for the divider at rval=1k: -10*1k/(1k+1k)^2.
    const EXPECTED_DIVIDER_SENSITIVITY: f64 = -2.5e-3;

    /// `run` on [`PARAMETRIC_DIVIDER`] must fail with an error containing every needle.
    fn assert_divider_rejects<T: std::fmt::Debug>(
        run: impl FnOnce(&Engine, &Netlist) -> Result<T, super::SimulationError>,
        why: &str,
        needles: &[&str],
    ) {
        let netlist = Netlist::parse(PARAMETRIC_DIVIDER).expect("deck parses");
        let msg = run(&Engine::default(), &netlist)
            .expect_err(why)
            .to_string();
        assert!(
            needles.iter().all(|needle| msg.contains(needle)),
            "unexpected error: {msg}"
        );
    }

    const AC_DIVIDER: &str = "\
AC sensitivity divider
V1 in 0 DC 0 AC 1 0
R1 in out 1k
R2 out 0 1k
.end
";

    const DC_DIVIDER: &str = "\
DC sensitivity divider
V1 in 0 10
R1 in out 1k
R2 out 0 1k
.end
";

    /// `TLEVC` picks one of two temperature laws and nothing lies between
    /// them. Taken for a number, it was varied and refused, and one transistor
    /// carrying it left the whole circuit without a sensitivity.
    #[test]
    fn a_setting_that_picks_an_equation_is_not_differentiated() {
        let rows = |switches: &str| {
            let netlist = Netlist::parse(&format!(
                "switch\nVCC p 0 5\nRE p e 1k\nRB b 0 100k\nQ1 0 b e qp\n\
                 .model qp pnp(is=4.7f bf=212 vaf=30 cjc=9.9p {switches})\n.sens v(e)\n.end\n"
            ))
            .unwrap();
            let solved = Engine::default().run_sensitivity_from_card_with_abort(
                &netlist,
                &netlist.analyses[0],
                &crate::abort_signal::NoAbort,
            );
            match solved.unwrap() {
                super::SensitivityCardResult::Dc(result) => result
                    .sensitivities
                    .iter()
                    .map(|row| (row.parameter.clone(), row.absolute))
                    .collect::<Vec<_>>(),
                super::SensitivityCardResult::Ac(_) => panic!("the card asks for DC rows"),
            }
        };
        let (with, without) = (rows("tlev=0 tlevc=1 subs=1"), rows(""));
        assert_eq!(with.len(), without.len(), "{with:?}");
        for ((name, value), (expected_name, expected)) in with.iter().zip(&without) {
            assert_eq!(name, expected_name);
            assert!(
                (value - expected).abs() <= 1e-6 * expected.abs(),
                "{name}: {value:e} != {expected:e}"
            );
        }
    }

    #[test]
    fn complete_dc_sensitivity_reports_device_and_source_derivatives() {
        let netlist = Netlist::parse(DC_DIVIDER).expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                },
                &[],
                &crate::abort_signal::NoAbort,
            )
            .expect("complete DC sensitivity runs");
        assert!(
            (result.output_value - 5.0).abs() < 1e-9,
            "output={}",
            result.output_value
        );
        let r1 = result.get("R1").expect("R1 sensitivity");
        let r2 = result.get("R2").expect("R2 sensitivity");
        let v1 = result.get("V1").expect("source sensitivity");
        assert!((r1.absolute + 2.5e-3).abs() < 1e-8);
        assert!((r2.absolute - 2.5e-3).abs() < 1e-8);
        assert!((v1.absolute - 0.5).abs() < 1e-9);
        assert!((r1.normalized.value().unwrap() + 0.5).abs() < 2e-7);
    }

    #[test]
    fn complete_dc_sensitivity_supports_branch_current_and_filters() {
        let netlist = Netlist::parse(DC_DIVIDER).expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                AcSensitivityOutput::BranchCurrent("v1".to_string()),
                &["R1".to_string()],
                &crate::abort_signal::NoAbort,
            )
            .expect("branch-current DC sensitivity runs");
        assert_eq!(result.output, "I(v1)");
        assert_eq!(result.len(), 1);
        assert!((result.output_value + 5.0e-3).abs() < 1e-12);
        assert!((result.sensitivities[0].absolute - 2.5e-6).abs() < 1e-11);
    }

    #[test]
    fn complete_dc_sensitivity_flattens_hierarchy_and_filters_parameters() {
        let netlist = Netlist::parse(
            "Hierarchical DC sensitivity\n\
V1 in 0 10\n\
XDIV in out DIVIDER\n\
.subckt DIVIDER input output\n\
RTOP input output 1k\n\
RBOT output 0 1k\n\
.ends\n\
.end\n",
        )
        .expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                },
                &["*RTOP".to_string()],
                &crate::abort_signal::NoAbort,
            )
            .expect("hierarchical filtered DC sensitivity runs");
        assert_eq!(result.len(), 1);
        assert!(
            result.sensitivities[0]
                .vector_name
                .to_ascii_uppercase()
                .ends_with("RTOP")
        );
        assert!((result.sensitivities[0].absolute + 2.5e-3).abs() < 1e-8);
    }

    #[test]
    fn complete_dc_sensitivity_rejects_team_memristor_instead_of_omitting_it() {
        let netlist = Netlist::parse(
            "TEAM DC sensitivity coverage\n\
V1 out 0 0.1\n\
.model team_model memristor level=2 ron=50 roff=1k xon=0 xoff=1\n\
YMEMRISTOR mr1 out 0 team_model ivrelation=0\n\
.end\n",
        )
        .expect("TEAM sensitivity deck parses");

        let message = Engine::default()
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 1,
                    negative: None,
                },
                &[],
                &crate::abort_signal::NoAbort,
            )
            .expect_err("complete DC sensitivity must fail closed for TEAM")
            .to_string();

        assert!(message.contains("Complete DC sensitivity"), "{message}");
        assert!(message.contains("Xyce memristor"), "{message}");
        assert!(message.contains("YMEMRISTOR!MR1"), "{message}");
        assert!(
            message.contains("incomplete sensitivity result"),
            "{message}"
        );
    }

    #[test]
    fn complete_dc_sensitivity_detects_flattened_team_memristor_with_filters() {
        let netlist = Netlist::parse(
            "Hierarchical TEAM DC sensitivity coverage\n\
V1 in 0 0.1\n\
R1 in out 1k\n\
XMEM out 0 CELL\n\
.subckt CELL p n\n\
.model local_team memristor level=2 ron=50 roff=1k xon=0 xoff=1\n\
YMEMRISTOR state p n local_team ivrelation=0\n\
.ends\n\
.end\n",
        )
        .expect("hierarchical TEAM sensitivity deck parses");

        let message = Engine::default()
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                },
                &["R1".to_string()],
                &crate::abort_signal::NoAbort,
            )
            .expect_err("filters must not permit a partially covered TEAM analysis")
            .to_string();

        assert!(message.contains("XMEM.YMEMRISTOR!STATE"), "{message}");
        assert!(message.contains("rejected"), "{message}");
    }

    #[test]
    fn complete_ac_sensitivity_reports_complex_device_and_source_derivatives() {
        let netlist = Netlist::parse(AC_DIVIDER).expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_ac_complete(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                },
                &[1.0, 1.0e3],
                &[],
            )
            .expect("complete AC sensitivity runs");

        assert_eq!(result.frequencies, vec![1.0, 1.0e3]);
        assert!((result.output_values[0].re - 0.5).abs() < 1e-12);
        let r1 = result.get("R1").expect("R1 primary sensitivity");
        let r2 = result.get("R2").expect("R2 primary sensitivity");
        assert!((r1.absolute[0].re + 2.5e-4).abs() < 1e-9);
        assert!((r2.absolute[0].re - 2.5e-4).abs() < 1e-9);
        assert!(r1.absolute[0].im.abs() < 1e-12);

        let ac_magnitude = result
            .get("V1_AC_MAG")
            .expect("source AC magnitude sensitivity");
        assert!((ac_magnitude.absolute[0].re - 0.5).abs() < 1e-9);
        let ac_phase = result
            .get("V1_AC_PHASE")
            .expect("source AC phase sensitivity");
        assert!((ac_phase.absolute[0].im - 0.5_f64.to_radians()).abs() < 1e-9);
    }

    #[test]
    fn complete_ac_sensitivity_filters_and_flattens_hierarchy() {
        let netlist = Netlist::parse(
            "Hierarchical sensitivity\n\
V1 in 0 AC 1\n\
XDIV in out DIVIDER\n\
.subckt DIVIDER input output\n\
RTOP input output 1k\n\
RBOT output 0 1k\n\
.ends\n\
.end\n",
        )
        .expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_ac_complete(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                },
                &[1.0e3],
                &["*RTOP".to_string()],
            )
            .expect("hierarchical filtered sensitivity runs");
        assert_eq!(result.len(), 1);
        assert!(
            result.sensitivities[0]
                .vector_name
                .to_ascii_uppercase()
                .ends_with("RTOP")
        );
        assert!((result.sensitivities[0].absolute[0].re + 2.5e-4).abs() < 1e-9);
    }

    #[test]
    fn complete_ac_sensitivity_supports_branch_current_outputs() {
        let netlist = Netlist::parse(AC_DIVIDER).expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_ac_complete(
                &netlist,
                AcSensitivityOutput::BranchCurrent("v1".to_string()),
                &[1.0e3],
                &["R1".to_string()],
            )
            .expect("branch current sensitivity runs");
        assert_eq!(result.output, "I(v1)");
        assert_eq!(result.len(), 1);
        assert!((result.sensitivities[0].absolute[0].re - 2.5e-7).abs() < 1e-12);
    }

    #[test]
    fn complete_ac_sensitivity_varies_expression_valued_model_parameters() {
        let netlist = Netlist::parse(
            "Model sensitivity\n\
.param sheet=100\n\
V1 in 0 AC 1\n\
R1 in out RMOD L=10u W=1u\n\
R2 out 0 1k\n\
.model RMOD R RSH={sheet}\n\
.end\n",
        )
        .expect("deck parses");
        let result = Engine::default()
            .run_sensitivity_ac_complete(
                &netlist,
                AcSensitivityOutput::Voltage {
                    positive: 2,
                    negative: None,
                },
                &[1.0e3],
                &["RMOD:*".to_string()],
            )
            .expect("model sensitivity runs");
        let rsh = result.get("RMOD:RSH").expect("RSH model sensitivity");
        assert_eq!(rsh.nominal_value, 100.0);
        assert!((rsh.absolute[0].re + 2.5e-3).abs() < 1e-8);
    }

    #[test]
    fn sens_parser_retains_current_output_filters_and_ac_sweep() {
        let netlist = Netlist::parse(
            "Sensitivity syntax\nV1 1 0 AC 1\nR1 1 0 1k\n.sens I(V1) R* RMOD:* AC DEC 10 1 1k\n.end\n",
        )
        .expect("deck parses");
        let AnalysisCommand::Sensitivity {
            output_node,
            reference_node,
            output_is_current,
            filters,
            ac_sweep,
        } = &netlist.analyses[0]
        else {
            panic!("expected sensitivity command");
        };
        assert_eq!(output_node, "V1");
        assert!(reference_node.is_none());
        assert!(*output_is_current);
        assert_eq!(filters, &["R*", "RMOD:*"]);
        let sweep = ac_sweep.expect("AC sweep");
        assert_eq!(sweep.points, 10);
        assert_eq!(sweep.start_freq, 1.0);
        assert_eq!(sweep.stop_freq, 1.0e3);
    }

    /// An element name is not a parameter binding: before the fix, the
    /// `R1 1 2 {rval}` line itself made "R1" look referenced, and the run
    /// silently returned a sensitivity of 0.0 instead of erroring.
    #[test]
    fn sensitivity_rejects_element_name_lookalike() {
        assert_divider_rejects(
            |engine, netlist| engine.run_sensitivity(netlist, 2, "R1", 1000.0, None),
            "element name must not count as a parameter binding",
            &["'R1'", "is not bound to any netlist expression"],
        );
    }

    #[test]
    fn sensitivity_perturbs_brace_bound_parameter() {
        let netlist = Netlist::parse(PARAMETRIC_DIVIDER).expect("deck parses");
        let dv = Engine::default()
            .run_sensitivity(&netlist, 2, "rval", 1000.0, None)
            .expect("rval is bound through a brace expression");
        assert!(
            (dv - EXPECTED_DIVIDER_SENSITIVITY).abs() < 1e-6,
            "dV(2)/drval = {dv}, expected ~{EXPECTED_DIVIDER_SENSITIVITY}"
        );
    }

    /// Bare identifiers in value positions are parameter references too;
    /// excluding the leading element-name token must not break them.
    #[test]
    fn sensitivity_perturbs_bare_value_position_parameter() {
        let netlist = Netlist::parse(BARE_REFERENCE_DIVIDER).expect("deck parses");
        let dv = Engine::default()
            .run_sensitivity(&netlist, 2, "rval", 1000.0, None)
            .expect("rval is bound through a bare value reference");
        assert!(
            (dv - EXPECTED_DIVIDER_SENSITIVITY).abs() < 1e-6,
            "dV(2)/drval = {dv}, expected ~{EXPECTED_DIVIDER_SENSITIVITY}"
        );
    }

    #[test]
    fn sensitivity_accepts_defined_parameters_without_output_dependence() {
        let netlist = Netlist::parse(ORPHAN_PARAM_DIVIDER).expect("deck parses");
        let dc = Engine::default()
            .run_sensitivity(&netlist, 2, "orphan", 42.0, None)
            .expect("a defined but unused parameter has zero derivative");
        let ac = Engine::default()
            .run_sensitivity_ac(&netlist, 2, "orphan", 42.0, &[1.0], None)
            .expect("a defined but unused parameter has zero AC derivative");
        assert_eq!(dc, 0.0);
        assert_eq!(ac, vec![0.0]);
    }

    #[test]
    fn sensitivity_rejects_invalid_output_node_without_panicking() {
        assert_divider_rejects(
            |engine, netlist| engine.run_sensitivity(netlist, 999, "rval", 1000.0, None),
            "out-of-range sensitivity output node must raise",
            &["Sensitivity output node", "999"],
        );
    }

    #[test]
    fn linearized_sensitivity_rejects_invalid_output_node_without_panicking() {
        assert_divider_rejects(
            |engine, netlist| engine.run_sensitivity_linearized(netlist, 999, None),
            "out-of-range linearized sensitivity output node must raise",
            &["Sensitivity output node", "999"],
        );
    }

    #[test]
    fn sparse_linearized_sensitivity_matches_divider_closed_form() {
        let netlist = Netlist::parse(
            "Sparse adjoint divider\n\
             V1 in 0 10\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .END\n",
        )
        .expect("divider parses");
        let result = Engine::default()
            .run_sensitivity_linearized(&netlist, 2, None)
            .expect("sparse sensitivity succeeds");

        let close = |actual: f64, expected: f64| {
            assert!(
                (actual - expected).abs() <= 1.0e-12 * expected.abs().max(1.0),
                "actual={actual:.16e}, expected={expected:.16e}"
            );
        };
        close(result.output_value, 5.0);
        close(result.get("R1").expect("R1 sensitivity").absolute, -2.5e-3);
        close(result.get("R2").expect("R2 sensitivity").absolute, 2.5e-3);
        close(result.get("V1").expect("V1 sensitivity").absolute, 0.5);

        let differential = Engine::default()
            .run_sensitivity_linearized(&netlist, 2, Some(1))
            .expect("differential sparse sensitivity succeeds");
        close(differential.output_value, -5.0);
        close(
            differential
                .get("V1")
                .expect("differential V1 sensitivity")
                .absolute,
            -0.5,
        );
    }

    #[test]
    fn ac_sensitivity_rejects_invalid_output_node_without_silent_zero() {
        assert_divider_rejects(
            |engine, netlist| engine.run_sensitivity_ac(netlist, 999, "rval", 1000.0, &[1e3], None),
            "out-of-range AC sensitivity output node must raise",
            &["Sensitivity output node", "999"],
        );
    }

    #[test]
    fn sensitivity_rejects_invalid_numeric_inputs() {
        let netlist = Netlist::parse(PARAMETRIC_DIVIDER).expect("deck parses");
        let engine = Engine::default();

        let err = engine
            .run_sensitivity(&netlist, 2, "rval", f64::NAN, None)
            .expect_err("non-finite sensitivity parameter values must be rejected");
        assert!(
            err.to_string().contains("param_value must be finite"),
            "unexpected error: {err}"
        );

        let err = engine
            .run_sensitivity(&netlist, 2, "rval", 1000.0, Some(0.0))
            .expect_err("zero sensitivity delta must be rejected");
        assert!(
            err.to_string()
                .contains("delta must be a positive finite number"),
            "unexpected error: {err}"
        );

        let err = engine
            .run_sensitivity_ac(&netlist, 2, "rval", f64::INFINITY, &[1e3], None)
            .expect_err("non-finite AC sensitivity parameter values must be rejected");
        assert!(
            err.to_string().contains("param_value must be finite"),
            "unexpected error: {err}"
        );

        let err = engine
            .run_sensitivity_ac(&netlist, 2, "rval", 1000.0, &[1e3], Some(-1.0))
            .expect_err("negative AC sensitivity delta must be rejected");
        assert!(
            err.to_string()
                .contains("delta must be a positive finite number"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn ac_sensitivity_rejects_element_name_lookalike() {
        assert_divider_rejects(
            |engine, netlist| engine.run_sensitivity_ac(netlist, 2, "R1", 1000.0, &[1e3], None),
            "element name must not count as a parameter binding",
            &["is not bound to any netlist expression"],
        );
    }

    #[test]
    fn step_rejects_element_name_lookalike() {
        assert_divider_rejects(
            |engine, netlist| engine.run_step(netlist, "R1", &[500.0, 2000.0]),
            "element name must not count as a parameter binding",
            &["is not bound to any netlist expression"],
        );
    }

    #[test]
    fn step_rejects_empty_value_list() {
        assert_divider_rejects(
            |engine, netlist| engine.run_step(netlist, "rval", &[]),
            "empty step sweep must not report success",
            &["no sweep values"],
        );
    }

    #[test]
    fn step_rejects_non_finite_value_list() {
        assert_divider_rejects(
            |engine, netlist| engine.run_step(netlist, "rval", &[1000.0, f64::NAN]),
            "non-finite step sweep values must not enter the solver",
            &["finite"],
        );
    }

    #[test]
    fn model_step_rejects_empty_value_list() {
        let netlist = Netlist::parse(MODEL_STEP_DECK).expect("deck parses");
        let command = StepCommand {
            target: StepTarget::Model,
            name: "RMOD".to_string(),
            param_name: Some("RSH".to_string()),
            sweep: StepSweep::List(Vec::new()),
        };
        let err = Engine::default()
            .step_netlists_for_command(&netlist, &command, &[])
            .expect_err("empty model step sweep must not report success");
        assert!(
            err.to_string().contains("no sweep values"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn colon_qualified_device_step_target_resolves_to_model_when_no_device_matches() {
        let netlist = Netlist::parse(MODEL_STEP_DECK).expect("deck parses");
        let command = StepCommand {
            target: StepTarget::Device,
            name: "RMOD".to_string(),
            param_name: Some("RSH".to_string()),
            sweep: StepSweep::List(vec![100.0, 200.0]),
        };

        let engine = Engine::default();
        let results = engine
            .step_netlists_for_command(&netlist, &command, &[100.0, 200.0])
            .and_then(|runs| {
                runs.into_iter()
                    .map(|(value, run)| engine.run_dc_op(&run).map(|result| (value, result)))
                    .collect::<Result<Vec<_>, _>>()
            })
            .expect("device-style model:param step target should resolve to the model");

        assert_eq!(results.len(), 2);
        assert!((results[0].1.voltage(2) - 5.0).abs() < 1e-9);
        assert!((results[1].1.voltage(2) - (10.0 / 3.0)).abs() < 1e-9);
    }

    #[test]
    fn step_sweeps_a_genuinely_bound_parameter() {
        let netlist = Netlist::parse(PARAMETRIC_DIVIDER).expect("deck parses");
        let results = Engine::default()
            .run_step(&netlist, "rval", &[1000.0, 4000.0])
            .expect("rval is bound");
        assert_eq!(results.len(), 2);
        // V(2) = 10 * 1k / (rval + 1k): 5 V at 1k, 2 V at 4k.
        assert!((results[0].1.voltage(2) - 5.0).abs() < 1e-9);
        assert!((results[1].1.voltage(2) - 2.0).abs() < 1e-9);
    }
}
