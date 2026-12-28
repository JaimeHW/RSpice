//! Struct-of-Arrays storage for resistors and capacitors.
//!
//! [`Resistors`] and [`ResistorBranches`] cover the two ways a resistor can
//! enter the MNA system — folded into the conductance matrix, or given its
//! own branch unknown when a current probe or a zero-valued device requires
//! one. [`ThermalResistorState`] carries the temperature-dependent value.
//!
//! [`Capacitors`] holds companion-model state for transient integration,
//! including the [`SolutionDependentCapacitorState`] linearization used by
//! charge models whose capacitance depends on the solution.

use super::*;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::netlist::expr::{ModelEvaluationContext, ModelNominalTemperature};

mod capacitor_noise;

#[cfg(test)]
mod thermal_tests;

#[inline]
fn solution_partial(partials: &[(usize, Value)], column: usize) -> Value {
    partials
        .iter()
        .filter_map(|(index, value)| (*index == column).then_some(*value))
        .sum()
}

/// Cancellation must remain distinct from invalid material data at the
/// engine boundary, including while a candidate is still uncommitted.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ThermalUpdateError {
    #[error("thermal material evaluation aborted")]
    Aborted,
    #[error("{0}")]
    Invalid(String),
}

impl From<String> for ThermalUpdateError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

fn check_thermal_abort(abort: &dyn AbortSignal) -> Result<(), ThermalUpdateError> {
    if abort.is_aborted() {
        Err(ThermalUpdateError::Aborted)
    } else {
        Ok(())
    }
}

/// Runtime state for an Xyce LEVEL=2 self-consistent thermal resistor.
///
/// Xyce keeps this electrothermal state outside the electrical MNA unknowns:
/// accepted electrical dissipation advances the temperature explicitly, and
/// the next electrical load evaluates dependent material expressions at that
/// temperature.
#[derive(Debug, Clone)]
pub struct ThermalResistorState {
    pub length: Value,
    pub area: Value,
    pub thermal_length: Value,
    pub thermal_area: Value,
    pub multiplicity: Value,
    pub scale: Value,
    pub temperature_celsius: Value,
    pub resistivity: Value,
    pub heat_capacity: Value,
    pub thermal_heat_capacity: Value,
    /// Nominal, unmultiplied resistance exposed by the `R` probe.
    pub reported_resistance: Value,
    /// Resistance/current values from the just-completed electrical load.
    /// Xyce advances temperature after that load, but its output lead current
    /// and `R` parameter still describe the load that produced the sample.
    pub output_resistance: Value,
    pub output_conductance: Value,
    /// Retained expression scope for temperature-dependent material values.
    pub base_context: crate::netlist::ParamContext,
    /// Engine fallback kept separate from authored enclosing bindings.
    pub gmin: Value,
    pub tnom_celsius: Value,
    pub model_params: Vec<(String, Value)>,
    pub model_expr_params: Vec<(String, String)>,
    pub instance_resistivity: Option<Value>,
    pub instance_heat_capacity: Option<Value>,
    pub instance_thermal_heat_capacity: Option<Value>,
}

/// Only evaluated material values cross the acceptance barrier; expression
/// definitions and parameter scopes remain in the resistor's immutable setup.
#[derive(Clone, Copy)]
struct ThermalMaterialCandidate {
    temperature_celsius: Value,
    resistivity: Value,
    heat_capacity: Value,
    thermal_heat_capacity: Value,
    reported_resistance: Value,
}

struct ThermalStepCandidate {
    material: ThermalMaterialCandidate,
    output_resistance: Value,
    output_conductance: Value,
}

/// Prepared values for one unchanged resistor topology. Discarding the token
/// leaves both material state and reported electrical-load values unchanged.
#[must_use]
pub(crate) struct PreparedThermalResistorStep {
    entries: Vec<(usize, ThermalStepCandidate, Value)>,
}

impl ThermalResistorState {
    fn material_context<'a>(
        &self,
        temperature_celsius: Value,
        abort: &'a dyn AbortSignal,
    ) -> Result<ModelEvaluationContext<'a>, ThermalUpdateError> {
        let mut context = self.base_context.clone();
        context.set("GMIN", self.gmin);
        ModelEvaluationContext::resolve(
            &self.base_context,
            context,
            &self.model_params,
            &self.model_expr_params,
            temperature_celsius,
            ModelNominalTemperature::Resolved(self.tnom_celsius),
            abort,
        )
        .map_err(|error| match error {
            crate::netlist::expr::ParameterResolutionError::Aborted => ThermalUpdateError::Aborted,
            error => ThermalUpdateError::Invalid(format!(
                "thermal resistor material expressions could not be resolved: {error}"
            )),
        })
    }

    fn model_value(
        &self,
        context: &ModelEvaluationContext<'_>,
        names: &[&str],
    ) -> Result<Option<Value>, ThermalUpdateError> {
        for candidate in names {
            if let Some((_, value)) = self
                .model_params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(candidate))
            {
                return Ok(Some(*value));
            }
            if let Some((name, expression)) = self
                .model_expr_params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(candidate))
            {
                return context
                    .real_model_expression(name, expression)
                    .map(Some)
                    .map_err(|error| match error {
                        crate::netlist::expr::ExpressionEvaluationError::Aborted => {
                            ThermalUpdateError::Aborted
                        }
                        crate::netlist::expr::ExpressionEvaluationError::Expression(error) => {
                            ThermalUpdateError::Invalid(format!(
                                "thermal resistor material {name} could not be resolved: {error}"
                            ))
                        }
                    });
            }
        }
        Ok(None)
    }

    /// Initialize from the instance's already-resolved model without another
    /// statistical evaluation or an uncancellable construction-time retry.
    pub(crate) fn initialize_material(
        &mut self,
        context: &ModelEvaluationContext<'_>,
    ) -> Result<(), ThermalUpdateError> {
        let material = self.prepare_material_with_context(self.temperature_celsius, context)?;
        self.apply_material(material);
        Ok(())
    }

    /// Re-evaluate dependent material values and the nominal resistance at a
    /// new Celsius temperature.
    pub fn update_material_at_temperature(
        &mut self,
        temperature_celsius: Value,
    ) -> Result<(), String> {
        let material = self
            .prepare_material_at_temperature(temperature_celsius, &NoAbort)
            .map_err(|error| error.to_string())?;
        self.apply_material(material);
        Ok(())
    }

    fn prepare_material_at_temperature(
        &self,
        temperature_celsius: Value,
        abort: &dyn AbortSignal,
    ) -> Result<ThermalMaterialCandidate, ThermalUpdateError> {
        check_thermal_abort(abort)?;
        if !temperature_celsius.is_finite() {
            return Err(ThermalUpdateError::Invalid(format!(
                "thermal resistor temperature became non-finite: {temperature_celsius}"
            )));
        }
        let context = self.material_context(temperature_celsius, abort)?;
        self.prepare_material_with_context(temperature_celsius, &context)
    }

    fn prepare_material_with_context(
        &self,
        temperature_celsius: Value,
        context: &ModelEvaluationContext<'_>,
    ) -> Result<ThermalMaterialCandidate, ThermalUpdateError> {
        let material =
            |instance: Option<Value>, name: &str| -> Result<Option<Value>, ThermalUpdateError> {
                match instance {
                    Some(value) => Ok(Some(value)),
                    None => self.model_value(context, &[name]),
                }
            };
        let resistivity = material(self.instance_resistivity, "RESISTIVITY")?
            .ok_or_else(|| "thermal resistor requires RESISTIVITY".to_string())?;
        let heat_capacity = material(self.instance_heat_capacity, "HEATCAPACITY")?
            .ok_or_else(|| "thermal resistor requires HEATCAPACITY".to_string())?;
        let thermal_heat_capacity =
            material(self.instance_thermal_heat_capacity, "THERMAL_HEATCAPACITY")?
                .unwrap_or(heat_capacity);
        if !resistivity.is_finite()
            || resistivity <= 0.0
            || !heat_capacity.is_finite()
            || heat_capacity <= 0.0
            || !thermal_heat_capacity.is_finite()
            || thermal_heat_capacity <= 0.0
        {
            return Err(ThermalUpdateError::Invalid(format!(
                "thermal resistor material values must be finite and positive (RESISTIVITY={resistivity}, HEATCAPACITY={heat_capacity}, THERMAL_HEATCAPACITY={thermal_heat_capacity})"
            )));
        }
        let resistance = resistivity * self.length / self.area;
        if !resistance.is_finite() || resistance <= 0.0 {
            return Err(ThermalUpdateError::Invalid(format!(
                "thermal resistor material resistance is invalid: {resistance}"
            )));
        }
        Ok(ThermalMaterialCandidate {
            temperature_celsius,
            resistivity,
            heat_capacity,
            thermal_heat_capacity,
            reported_resistance: resistance,
        })
    }

    fn apply_material(&mut self, material: ThermalMaterialCandidate) {
        self.temperature_celsius = material.temperature_celsius;
        self.resistivity = material.resistivity;
        self.heat_capacity = material.heat_capacity;
        self.thermal_heat_capacity = material.thermal_heat_capacity;
        self.reported_resistance = material.reported_resistance;
    }

    #[inline]
    pub fn electrical_resistance(&self) -> Value {
        self.reported_resistance * self.scale / self.multiplicity
    }

    fn prepare_accepted_step(
        &self,
        voltage: Value,
        conductance: Value,
        step_size: Value,
        abort: &dyn AbortSignal,
    ) -> Result<ThermalStepCandidate, ThermalUpdateError> {
        check_thermal_abort(abort)?;
        if !step_size.is_finite() || step_size < 0.0 {
            return Err(ThermalUpdateError::Invalid(format!(
                "thermal resistor accepted step size is invalid: {step_size}"
            )));
        }
        let current = voltage * conductance;
        let dissipation = current * current * self.reported_resistance;
        let denominator = self.area * self.length * self.heat_capacity
            + self.thermal_area * self.thermal_length * self.thermal_heat_capacity;
        if !denominator.is_finite() || denominator <= 0.0 {
            return Err(ThermalUpdateError::Invalid(format!(
                "thermal resistor heat-capacity denominator is invalid: {denominator}"
            )));
        }
        let temperature = self.temperature_celsius + dissipation * step_size / denominator;
        Ok(ThermalStepCandidate {
            material: self.prepare_material_at_temperature(temperature, abort)?,
            output_resistance: self.reported_resistance,
            output_conductance: conductance,
        })
    }

    fn apply_accepted_step(&mut self, candidate: ThermalStepCandidate) {
        self.apply_material(candidate.material);
        self.output_resistance = candidate.output_resistance;
        self.output_conductance = candidate.output_conductance;
    }
}

/// Resolved resistor flicker law `coefficient * 2^binary_scale * |I|^af / f^ef`
/// for total instance current, including geometry and parallel multiplicity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResistorFlickerNoise {
    pub coefficient: Value,
    pub binary_scale: i32,
    pub af: Value,
    pub ef: Value,
}

/// Resistor storage (SoA layout for cache efficiency)
#[derive(Debug, Default, Clone)]
pub struct Resistors {
    /// Compact-device owner of a builder-lowered series resistor, if any.
    /// Aligned with `names`; ordinary authored resistors have no owner.
    pub(crate) device_owners: Vec<Option<String>>,
    /// Device names
    pub names: Vec<String>,
    /// Pre-computed stamp locations
    pub stamps: Vec<TwoTerminalStamp>,
    /// Conductance values (1/R)
    pub conductances: Vec<Value>,
    /// Raw/base instance resistance exposed by the device-parameter `R`
    /// probe. This remains distinct from the electrically effective
    /// resistance after model multipliers, temperature correction, `SCALE`,
    /// and multiplicity have been applied to the branch conductance.
    pub reported_resistances: Vec<Value>,
    /// Small-signal conductances used by AC/PZ/noise analyses.
    pub small_signal_conductances: Vec<Value>,
    /// First AC short that cannot use a scalar branch (thermal state
    /// or an open DC circuit). Bias and transient runs remain valid.
    pub(crate) unsupported_ac_short: Option<Box<str>>,
    /// Per-instance thermal-noise temperature offsets in kelvin (ngspice
    /// `dtemp` semantics: noise runs at the analysis temperature plus this).
    pub noise_temperature_offsets: Vec<Value>,
    /// Per-instance noise enable (ngspice `noisy`, default on): a quiet
    /// resistor produces neither thermal nor flicker noise.
    pub noisy: Vec<bool>,
    /// Per-instance flicker noise with a retained coefficient scale.
    pub flicker: Vec<Option<ResistorFlickerNoise>>,
    /// Optional Xyce LEVEL=2 thermal state aligned with the resistor arrays.
    /// Boxed: the state carries a whole parameter scope, about a kilobyte,
    /// and almost every resistor has none.
    pub thermal: Vec<Option<Box<ThermalResistorState>>>,
}

/// The three resistances a resistor carries: the value the DC/transient stamp
/// uses, the value small-signal analyses linearize around, and the value
/// `.op`/`.print` reports. They diverge for thermal and behavioural resistors,
/// so passing them as three bare `Value`s invites a silent transposition.
#[derive(Clone, Copy)]
pub(crate) struct ResistorValues {
    pub resistance: Value,
    pub small_signal_resistance: Value,
    pub reported_resistance: Value,
}

impl Resistors {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: String, node_pos: NodeId, node_neg: NodeId, resistance: Value) {
        self.add_with_small_signal(name, node_pos, node_neg, resistance, resistance);
    }

    pub(crate) fn add_device_series(
        &mut self,
        owner: &str,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        resistance: Value,
    ) {
        self.add(name, node_pos, node_neg, resistance);
        *self.device_owners.last_mut().expect("just-added resistor") = Some(owner.to_owned());
    }

    pub fn add_with_small_signal(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        resistance: Value,
        small_signal_resistance: Value,
    ) {
        self.add_with_small_signal_and_reported(
            name,
            node_pos,
            node_neg,
            ResistorValues {
                resistance,
                small_signal_resistance,
                reported_resistance: resistance,
            },
        );
    }

    /// Make room for `additional` more resistors in every column at once.
    pub(crate) fn reserve(&mut self, additional: usize) {
        self.device_owners.reserve(additional);
        self.names.reserve(additional);
        self.stamps.reserve(additional);
        self.conductances.reserve(additional);
        self.reported_resistances.reserve(additional);
        self.small_signal_conductances.reserve(additional);
        self.noise_temperature_offsets.reserve(additional);
        self.noisy.reserve(additional);
        self.flicker.reserve(additional);
        self.thermal.reserve(additional);
    }

    /// Add a resistor whose electrical and reportable resistance values are
    /// intentionally distinct. Native resistor construction uses this path
    /// so parameter observation never has to reconstruct `R` from `1/G`.
    pub(crate) fn add_with_small_signal_and_reported(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        values: ResistorValues,
    ) {
        let ResistorValues {
            resistance,
            small_signal_resistance,
            reported_resistance,
        } = values;
        self.device_owners.push(None);
        self.names.push(name);
        self.stamps.push(TwoTerminalStamp::new(node_pos, node_neg));
        let conductance = 1.0 / resistance;
        self.conductances.push(conductance);
        self.reported_resistances.push(reported_resistance);
        // Ordinary zero-ohm AC overrides already have a branch. A
        // self-heating resistor or a DC open needs its nodal stamp.
        // Keep the DC derivative for large-signal consumers, and refuse
        // its frequency-domain override before any AC matrix is stamped.
        let ac_conductance = if small_signal_resistance.abs() <= 1.0 / Value::MAX {
            self.unsupported_ac_short
                .get_or_insert_with(|| self.names.last().expect("just added").as_str().into());
            conductance
        } else {
            1.0 / small_signal_resistance
        };
        self.small_signal_conductances.push(ac_conductance);
        self.noise_temperature_offsets.push(0.0);
        self.noisy.push(true);
        self.flicker.push(None);
        self.thermal.push(None);
    }

    /// Attach thermal state to the most recently added resistor.
    pub fn set_last_thermal(&mut self, state: ThermalResistorState) {
        let mut state = state;
        state.output_resistance = state.reported_resistance;
        state.output_conductance = 1.0 / state.electrical_resistance();
        if let Some(slot) = self.thermal.last_mut() {
            *slot = Some(Box::new(state));
        }
    }

    #[inline]
    pub fn output_conductance(&self, index: usize) -> Value {
        self.thermal
            .get(index)
            .and_then(Option::as_ref)
            .map(|state| state.output_conductance)
            .unwrap_or_else(|| self.conductances.get(index).copied().unwrap_or(0.0))
    }

    /// Advance every self-consistent thermal resistor after an accepted
    /// transient solution and refresh the next-step conductances.
    #[cfg(test)]
    pub fn advance_thermal_states(
        &mut self,
        solution: &[Value],
        step_size: Value,
    ) -> Result<(), String> {
        let prepared = self
            .prepare_thermal_step(solution, step_size, &NoAbort)
            .map_err(|error| error.to_string())?;
        self.commit_thermal_step(prepared);
        Ok(())
    }

    /// Evaluate every material law before changing any accepted resistor state.
    pub(crate) fn prepare_thermal_step(
        &self,
        solution: &[Value],
        step_size: Value,
        abort: &dyn AbortSignal,
    ) -> Result<PreparedThermalResistorStep, ThermalUpdateError> {
        let mut entries = Vec::new();
        for (index, state) in self.thermal.iter().enumerate() {
            if index.is_multiple_of(16) {
                check_thermal_abort(abort)?;
            }
            let Some(state) = state else {
                continue;
            };
            let stamp = self.stamps[index];
            let node_voltage = |node: usize| {
                if node == 0 {
                    0.0
                } else {
                    solution.get(node - 1).copied().unwrap_or(0.0)
                }
            };
            let voltage = node_voltage(stamp.pp.row) - node_voltage(stamp.nn.row);
            let candidate = state
                .prepare_accepted_step(voltage, self.conductances[index], step_size, abort)
                .map_err(|error| match error {
                    ThermalUpdateError::Aborted => ThermalUpdateError::Aborted,
                    ThermalUpdateError::Invalid(message) => ThermalUpdateError::Invalid(format!(
                        "thermal resistor '{}': {message}",
                        self.names[index]
                    )),
                })?;
            let resistance =
                candidate.material.reported_resistance * state.scale / state.multiplicity;
            let conductance = 1.0 / resistance;
            if !resistance.is_finite()
                || resistance <= 0.0
                || !conductance.is_finite()
                || conductance <= 0.0
            {
                return Err(ThermalUpdateError::Invalid(format!(
                    "thermal resistor '{}' resolved to invalid electrical resistance/conductance {resistance}/{conductance}",
                    self.names[index]
                )));
            }
            entries.push((index, candidate, conductance));
        }
        check_thermal_abort(abort)?;
        Ok(PreparedThermalResistorStep { entries })
    }

    /// Promote a token prepared for this unchanged topology; no material law
    /// or other fallible model call runs after the acceptance barrier.
    pub(crate) fn commit_thermal_step(&mut self, prepared: PreparedThermalResistorStep) {
        for (index, candidate, conductance) in prepared.entries {
            self.thermal[index]
                .as_mut()
                .expect("prepared thermal topology is unchanged")
                .apply_accepted_step(candidate);
            self.conductances[index] = conductance;
        }
    }

    /// Set the noise enable of the most recently added resistor.
    pub fn set_last_noisy(&mut self, noisy: bool) {
        if let Some(slot) = self.noisy.last_mut() {
            *slot = noisy;
        }
    }

    /// Set the flicker-noise terms of the most recently added resistor.
    pub fn set_last_flicker_noise(&mut self, noise: ResistorFlickerNoise) {
        if let Some(slot) = self.flicker.last_mut() {
            *slot = Some(noise);
        }
    }

    /// Set the thermal-noise temperature offset of the most recently added
    /// resistor (the builder applies instance TEMP/DTEMP right after `add`).
    pub fn set_last_noise_temperature_offset(&mut self, offset_kelvin: Value) {
        if let Some(slot) = self.noise_temperature_offsets.last_mut() {
            *slot = offset_kelvin;
        }
    }

    /// Thermal-noise temperature offset (kelvin) for a resistor index.
    #[inline]
    pub fn noise_temperature_offset(&self, index: usize) -> Value {
        self.noise_temperature_offsets
            .get(index)
            .copied()
            .unwrap_or(0.0)
    }

    pub(crate) fn validate_ac_overrides(&self) -> Result<(), crate::SimulationError> {
        if let Some(name) = &self.unsupported_ac_short {
            return Err(crate::SimulationError::Circuit(format!(
                "Resistor '{name}' cannot represent an AC short with self-heating or an open DC resistance"
            )));
        }
        Ok(())
    }

    #[inline]
    pub fn small_signal_conductance(&self, index: usize) -> Value {
        self.small_signal_conductances
            .get(index)
            .copied()
            .unwrap_or_else(|| self.conductances.get(index).copied().unwrap_or(0.0))
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Link all stamps to a StaticMatrix for O(1) access
    pub fn link_indices(&mut self, matrix: &StaticMatrix) {
        for stamp in &mut self.stamps {
            stamp.link(matrix);
        }
    }

    /// Stamp all resistors using pre-baked CSC indices (O(1) per stamp)
    #[inline]
    pub fn stamp_all_direct(&self, matrix: &mut StaticMatrix) {
        for (stamp, &g) in self.stamps.iter().zip(self.conductances.iter()) {
            stamp.stamp_direct(matrix, g);
        }
    }

    /// Stamp all resistors into the matrix (hot path - optimized)
    #[inline]
    pub fn stamp_all(&self, matrix: &mut TripletMatrix) {
        for (stamp, &g) in self.stamps.iter().zip(self.conductances.iter()) {
            stamp.stamp_conductance(matrix, g);
        }
    }
}

/// Resistors stored in MNA branch form:
/// `V(node_pos)-V(node_neg)-R*I(branch)=0`.
///
/// This form is used for zero and Xyce-near-zero resistances where nodal
/// conductance stamping would either be singular (`R=0`) or numerically
/// explosive while the branch current is still an observable.
#[derive(Debug, Default, Clone)]
pub struct ResistorBranches {
    pub names: Vec<String>,
    /// Self-sensing G and equivalent B sources promoted during link conditioning.
    /// Their branch ordinals increase in storage order.
    pub(crate) conditioned_vccs: std::ops::Range<usize>,
    pub node_pos: Vec<NodeId>,
    pub node_neg: Vec<NodeId>,
    pub branch_indices: Vec<NodeId>,
    /// Electrically effective DC resistance stamped into the branch row.
    pub resistances: Vec<Value>,
    pub small_signal_resistances: Vec<Value>,
    /// Raw/base instance resistance exposed by the device-parameter `R`
    /// probe, aligned with `names` and retained without a reciprocal
    /// round-trip through the electrical branch value.
    pub reported_resistances: Vec<Value>,
    /// Per-instance thermal-noise temperature offsets in kelvin. These are
    /// aligned exactly with `names`; authored `TEMP` is retained separately
    /// in `absolute_noise_temperatures` so extreme ambient temperatures do
    /// not destroy the authored value through subtract-then-add rounding.
    pub(crate) noise_temperature_offsets: Vec<Value>,
    /// Authored absolute thermal-noise temperatures, or `None` for ambient
    /// plus `noise_temperature_offsets`.
    pub(crate) absolute_noise_temperatures: Vec<Option<Value>>,
    /// Per-instance `NOISY`/`NOISE` switch. The deterministic default is on.
    pub(crate) noisy: Vec<bool>,
    /// Resolved resistor flicker metadata with a retained coefficient scale.
    pub(crate) flicker: Vec<Option<ResistorFlickerNoise>>,
    /// Pre-baked CSC indices: [br->np, np->br, br->nn, nn->br, br->br].
    csc_indices: Vec<[Option<CscIndex>; 5]>,
}

impl ResistorBranches {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        resistance: Value,
        small_signal_resistance: Value,
    ) {
        self.add_with_reported(
            name,
            node_pos,
            node_neg,
            branch_idx,
            ResistorValues {
                resistance,
                small_signal_resistance,
                reported_resistance: resistance,
            },
        );
    }

    pub(crate) fn add_with_reported(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        values: ResistorValues,
    ) {
        let ResistorValues {
            resistance,
            small_signal_resistance,
            reported_resistance,
        } = values;
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.branch_indices.push(branch_idx);
        self.resistances.push(resistance);
        self.small_signal_resistances.push(small_signal_resistance);
        self.reported_resistances.push(reported_resistance);
        self.noise_temperature_offsets.push(0.0);
        self.absolute_noise_temperatures.push(None);
        self.noisy.push(true);
        self.flicker.push(None);
        self.csc_indices.push([None; 5]);
    }

    /// Set ambient-relative `DTEMP` for the newest branch-form resistor.
    pub(crate) fn set_last_noise_temperature_offset(&mut self, offset_kelvin: Value) {
        if let Some(slot) = self.noise_temperature_offsets.last_mut() {
            *slot = offset_kelvin;
        }
        if let Some(slot) = self.absolute_noise_temperatures.last_mut() {
            *slot = None;
        }
    }

    /// Retain authored absolute `TEMP` for the newest branch-form resistor.
    pub(crate) fn set_last_absolute_noise_temperature(&mut self, temperature: Value) {
        if let Some(slot) = self.noise_temperature_offsets.last_mut() {
            *slot = 0.0;
        }
        if let Some(slot) = self.absolute_noise_temperatures.last_mut() {
            *slot = Some(temperature);
        }
    }

    /// Set the noise enable for the newest branch-form resistor.
    pub(crate) fn set_last_noisy(&mut self, noisy: bool) {
        if let Some(slot) = self.noisy.last_mut() {
            *slot = noisy;
        }
    }

    /// Set resolved flicker metadata for the newest branch-form resistor.
    pub(crate) fn set_last_flicker_noise(&mut self, noise: ResistorFlickerNoise) {
        if let Some(slot) = self.flicker.last_mut() {
            *slot = Some(noise);
        }
    }

    /// Resolve the physical source temperature without a lossy round trip.
    #[inline]
    pub(crate) fn noise_temperature(&self, index: usize, ambient: Value) -> Value {
        self.absolute_noise_temperatures
            .get(index)
            .copied()
            .flatten()
            .unwrap_or_else(|| {
                ambient
                    + self
                        .noise_temperature_offsets
                        .get(index)
                        .copied()
                        .unwrap_or(0.0)
            })
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn link_indices(&mut self, matrix: &StaticMatrix, get_branch_idx: impl Fn(usize) -> usize) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br = get_branch_idx(self.branch_indices[i]);
            self.csc_indices[i] = [None; 5];
            if np > 0 && np != nn {
                self.csc_indices[i][0] = matrix.get_index(br - 1, np - 1);
                self.csc_indices[i][1] = matrix.get_index(np - 1, br - 1);
            }
            if nn > 0 && np != nn {
                self.csc_indices[i][2] = matrix.get_index(br - 1, nn - 1);
                self.csc_indices[i][3] = matrix.get_index(nn - 1, br - 1);
            }
            self.csc_indices[i][4] = matrix.get_index(br - 1, br - 1);
        }
    }

    #[inline]
    pub fn stamp_all_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        get_branch_idx: impl Fn(usize) -> usize,
    ) {
        for i in 0..self.names.len() {
            let br = get_branch_idx(self.branch_indices[i]);
            if let Some(idx) = self.csc_indices[i][0] {
                matrix.stamp_direct(idx, 1.0);
            }
            if let Some(idx) = self.csc_indices[i][1] {
                matrix.stamp_direct(idx, 1.0);
            }
            if let Some(idx) = self.csc_indices[i][2] {
                matrix.stamp_direct(idx, -1.0);
            }
            if let Some(idx) = self.csc_indices[i][3] {
                matrix.stamp_direct(idx, -1.0);
            }
            if let Some(idx) = self.csc_indices[i][4] {
                matrix.stamp_direct(idx, -self.resistances[i]);
            }
            rhs[br - 1] = 0.0;
        }
    }

    #[inline]
    pub fn stamp_all(&self, matrix: &mut TripletMatrix, rhs: &mut [Value], num_nodes: usize) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br = num_nodes + self.branch_indices[i];
            if np > 0 && np != nn {
                matrix.push(br - 1, np - 1, 1.0);
                matrix.push(np - 1, br - 1, 1.0);
            }
            if nn > 0 && np != nn {
                matrix.push(br - 1, nn - 1, -1.0);
                matrix.push(nn - 1, br - 1, -1.0);
            }
            matrix.push(br - 1, br - 1, -self.resistances[i]);
            rhs[br - 1] = 0.0;
        }
    }

    pub fn enforce_voltage_constraints(&self, solution: &mut [Value], num_nodes: usize) -> bool {
        let mut changed = false;
        for i in 0..self.names.len() {
            let branch_idx = num_nodes + self.branch_indices[i] - 1;
            let target_voltage = solution
                .get(branch_idx)
                .copied()
                .filter(|current| current.is_finite())
                .map(|current| self.resistances[i] * current)
                .filter(|voltage| voltage.is_finite())
                .unwrap_or(0.0);
            changed |= project_two_terminal_voltage(
                solution,
                self.node_pos[i],
                self.node_neg[i],
                target_voltage,
            );
        }
        changed
    }
}

/// Accepted charge/incremental-derivative history for one
/// solution-dependent capacitor.
#[derive(Debug, Clone, PartialEq)]
pub struct SolutionDependentCapacitorState {
    /// Effective capacitance at the previous accepted solution.
    pub c_prev: Value,
    /// Charge at the previous accepted solution.
    pub q_prev: Value,
    /// Charge at the accepted solution before `q_prev`.
    pub q_prev_prev: Value,
    /// Last accepted charge increment, retained before adding it to Q.
    /// Gear history must not recover this by subtracting rounded Q samples.
    pub charge_increment_prev: Value,
    /// `dC/dX` at the previous accepted solution.
    pub dcdx_prev: Vec<(usize, Value)>,
    /// `dQ/dX` at the previous accepted solution.
    pub dqdx_prev: Vec<(usize, Value)>,
}

/// Integrate a capacitance or its control derivative over a voltage change.
/// If the endpoints span more than a finite voltage, integrate to and from
/// zero separately. Both changes have the same sign in that case.
#[inline]
fn add_scaled_voltage_change(
    origin: Value,
    slope: Value,
    voltage: Value,
    previous: Value,
) -> Value {
    let delta = voltage - previous;
    if delta.is_finite() {
        slope.mul_add(delta, origin)
    } else {
        slope.mul_add(voltage, (-slope).mul_add(previous, origin))
    }
}

impl SolutionDependentCapacitorState {
    /// Preserve small changes before adding a charge origin. Xyce integrates
    /// C(x,t)*dV for solution-controlled C, but uses Q=C(t)*V for prescribed C.
    fn charge_increment(
        &self,
        capacitance: Value,
        voltage: Value,
        previous_voltage: Value,
        solution_dependent: bool,
    ) -> Value {
        if solution_dependent || self.c_prev == capacitance {
            let slope = self.c_prev.midpoint(capacitance);
            add_scaled_voltage_change(0.0, slope, voltage, previous_voltage)
        } else {
            // C*dV and V*dC can nearly cancel, or both overflow even with
            // finite endpoint charges. Subtract the rounded old product in
            // the fused operation, then correct for its discarded low bits.
            let previous = self.c_prev * previous_voltage;
            let error = (-self.c_prev).mul_add(previous_voltage, previous);
            capacitance.mul_add(voltage, -previous) + error
        }
    }
}

impl Default for SolutionDependentCapacitorState {
    fn default() -> Self {
        Self {
            c_prev: Value::NAN,
            q_prev: Value::NAN,
            q_prev_prev: Value::NAN,
            charge_increment_prev: 0.0,
            dcdx_prev: Vec::new(),
            dqdx_prev: Vec::new(),
        }
    }
}

/// Capacitor storage (SoA)
#[derive(Debug, Default, Clone)]
pub struct Capacitors {
    pub names: Vec<String>,
    /// Construction provenance aligned with `names` and the other SoA fields.
    ///
    /// `true` identifies a simulator-generated integration companion rather
    /// than a capacitor authored in the input netlist. Internal capacitors
    /// still participate in matrix stamping and state history, but callers
    /// can exclude them from authored-device introspection and public output.
    pub internal: Vec<bool>,
    /// Pre-computed stamps for the capacitor matrix entries
    pub stamps: Vec<TwoTerminalStamp>,
    /// Capacitance values in Farads
    pub capacitances: Vec<Value>,
    /// Optional compiled solution-dependent capacitance expressions aligned
    /// with `names` and the other capacitor storage fields.
    ///
    /// Static capacitors carry `None`; expression-valued capacitors retain
    /// their compiled evaluator here until a later circuit phase binds and
    /// evaluates it. Keeping this separate from the numeric capacitance
    /// preserves the existing companion-model storage layout.
    pub value_expressions: Vec<Option<SolutionDependentCapacitor>>,
    /// The capacitors that have a value expression. A step asks several times
    /// whether there is one, and visits only these.
    expression_valued: Vec<usize>,
    /// Accepted state aligned with `value_expressions`; static capacitors
    /// carry `None`.
    pub value_expression_states: Vec<Option<SolutionDependentCapacitorState>>,
    /// Last accepted effective capacitance for device operating-point output.
    pub effective_capacitances: Vec<Value>,
    /// Incremental `dQ/dx` coefficients at the active small-signal operating
    /// point, aligned with the capacitor storage. Static capacitors use an
    /// empty row and retain the compact ordinary `C*dV` stamp.
    pub small_signal_charge_partials: Vec<Vec<(usize, Value)>>,
    /// Xyce AC and pole-zero analysis couple nonterminal capacitance controls
    /// to biased plates through the derivative of C(x) times the plate voltage.
    pub(crate) xyce_external_ac_charge: bool,
    /// Previous timestep voltage (t - dt)
    pub v_prev: Vec<Value>,
    /// Voltage from 2 steps ago (t - 2*dt) for Gear2/BDF2
    pub v_prev_prev: Vec<Value>,
    /// Voltage from 3 steps ago for ngspice-style charge truncation.
    pub v_prev_prev_prev: Vec<Value>,
    /// Previous timestep capacitor current (for trapezoidal companion model)
    /// Required for accurate trapezoidal integration: ieq = geq * v_n + i_n
    pub i_prev: Vec<Value>,
    /// Norton history current committed with the last accepted step.
    ///
    /// The stamping path recomputes `i_eq` from the companion coefficients it
    /// is handed, so nothing reads this while solving. It is the carried
    /// state: HB seeds it when it hands periodic state to transient, and the
    /// transient checkpoint saves and restores it with the voltage history.
    pub i_eq: Vec<Value>,
    /// Initial condition voltage (IC=)
    pub ic: Vec<Option<Value>>,
    /// Xyce-only MNA branch ordinal allocated for an `IC=` voltage
    /// constraint. Other dialects retain the IC for UIC history seeding but
    /// do not allocate or stamp this operating-point branch.
    pub ic_branch_indices: Vec<Option<NodeId>>,
    /// Zero-based matrix rows and equation scales of physical small-signal
    /// currents for ill-conditioned links. Empty on ordinary circuits.
    pub(crate) ac_current_rows: Vec<Option<(usize, Value)>>,
    /// The capacitors, in rising order, whose voltage is the value of an
    /// integral. Every DC solution keeps it, in every dialect, through the
    /// capacitor's IC branch.
    pub(crate) held_states: Vec<usize>,
    /// Whether the small-signal matrix keeps those values at zero frequency
    /// too, as the operating point it is the slope of does.
    pub(crate) holds_states_at_dc: bool,
    /// The voltages independent sources prescribe across capacitors, whose
    /// companions then difference only the rest: set on an event-shooting
    /// traversal's circuit alone.
    pub(crate) prescribed: Option<Box<PrescribedParts>>,
    /// Pre-linked entries for the IC branch stamp:
    /// `[branch,pos; pos,branch; branch,neg; neg,branch; branch,branch]`.
    ic_branch_csc_indices: Vec<[Option<CscIndex>; 5]>,
}

/// A solution-controlled capacitor at an instant of a periodic orbit: its
/// terminals' solution rows, its capacitance and `dC/dx` there, and the
/// voltage across it, from which the orbit's rates are read.
#[derive(Clone, Debug)]
pub(crate) struct CapacitanceAtInstant {
    pub(crate) terminals: [Option<usize>; 2],
    pub(crate) capacitance: Value,
    pub(crate) partials: Vec<(usize, Value)>,
    pub(crate) voltage: Value,
}

/// A solution-dependent capacitor as the netlist declares it: the constant
/// term, the expression evaluated against the solution each iteration, and the
/// initial condition.
pub(crate) struct SolutionDependentCapacitorSpec {
    pub capacitance: Value,
    pub value_expression: SolutionDependentCapacitor,
    pub ic: Value,
}

/// The step a solution-dependent companion stamp is written for.
pub(crate) struct SolutionDependentCompanionStep<'a> {
    pub time: Value,
    pub dt: Value,
    pub coeff: &'a CompanionCoefficients,
    pub num_nodes: usize,
}

impl Capacitors {
    pub(crate) fn collect_transient_breakpoints(
        &self,
        tstop: Value,
        breakpoints: &mut crate::numerics::integration::BreakpointManager,
        abort: &dyn crate::abort_signal::AbortSignal,
        max_points: usize,
        physical_corners: bool,
    ) -> Result<(), crate::device::behavioral::BehavioralBreakpointError> {
        crate::device::behavioral::breakpoints::collect_expression_breakpoints(
            self.value_expressions.iter().flatten().map(|expression| {
                (
                    expression.periodic_expression(),
                    expression.periodicity_context(),
                )
            }),
            tstop,
            breakpoints,
            abort,
            max_points,
            physical_corners,
        )
    }

    pub(crate) fn integral_count(&self) -> usize {
        self.value_expressions
            .iter()
            .flatten()
            .map(|expression| expression.program.sdt_count)
            .sum()
    }

    pub(crate) fn accepted_integrals(&self) -> impl Iterator<Item = Value> + '_ {
        self.value_expressions
            .iter()
            .flatten()
            .flat_map(|expression| expression.accepted_integrals())
    }

    pub(crate) fn integral_names(&self) -> impl Iterator<Item = String> + '_ {
        self.value_expressions
            .iter()
            .flatten()
            .flat_map(|expression| expression.integral_names())
    }

    /// Each periodic expression owns its SDTs and one voltage-rate coordinate.
    pub(crate) fn periodic_auxiliary_count(&self) -> usize {
        self.value_expressions
            .iter()
            .flatten()
            .fold(0usize, |count, expression| {
                count
                    .saturating_add(expression.program.sdt_count)
                    .saturating_add(1)
            })
    }

    pub(crate) fn reset_integrals(&mut self, values: &[Value]) -> Result<(), String> {
        if values.len() != self.integral_count() || values.iter().any(|v| !v.is_finite()) {
            return Err("capacitor SDT shooting state has invalid dimensions or values".into());
        }
        let mut offset = 0;
        for expression in self.value_expressions.iter_mut().flatten() {
            let end = offset + expression.program.sdt_count;
            expression.reset_integrals(&values[offset..end])?;
            offset = end;
        }
        Ok(())
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: String, node_pos: NodeId, node_neg: NodeId, capacitance: Value) {
        self.names.push(name);
        self.internal.push(false);
        self.stamps.push(TwoTerminalStamp::new(node_pos, node_neg));
        self.capacitances.push(capacitance);
        self.value_expressions.push(None);
        self.value_expression_states.push(None);
        self.effective_capacitances.push(capacitance);
        self.small_signal_charge_partials.push(Vec::new());
        self.v_prev.push(0.0);
        self.v_prev_prev.push(0.0);
        self.v_prev_prev_prev.push(0.0);
        self.i_prev.push(0.0); // Initial capacitor current is zero
        self.i_eq.push(0.0);
        self.ic.push(None);
        self.ic_branch_indices.push(None);
        self.ic_branch_csc_indices.push([None; 5]);
    }

    pub fn add_with_ic(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        capacitance: Value,
        ic: Value,
    ) {
        self.names.push(name);
        self.internal.push(false);
        self.stamps.push(TwoTerminalStamp::new(node_pos, node_neg));
        self.capacitances.push(capacitance);
        self.value_expressions.push(None);
        self.value_expression_states.push(None);
        self.effective_capacitances.push(capacitance);
        self.small_signal_charge_partials.push(Vec::new());
        self.v_prev.push(ic); // Initialize v_prev to IC
        self.v_prev_prev.push(ic); // Initialize v_prev_prev to IC as well
        self.v_prev_prev_prev.push(ic);
        self.i_prev.push(0.0); // Initial capacitor current is zero (DC steady state)
        self.i_eq.push(0.0);
        self.ic.push(Some(ic));
        self.ic_branch_indices.push(None);
        self.ic_branch_csc_indices.push([None; 5]);
    }

    /// Add a capacitor with a compiled solution-dependent capacitance
    /// expression. The numeric value is retained as the parse-time fallback
    /// until a circuit phase evaluates and validates the expression.
    pub fn add_with_value_expression(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        capacitance: Value,
        value_expression: SolutionDependentCapacitor,
    ) {
        self.add(name, node_pos, node_neg, capacitance);
        self.give_last_a_value_expression(value_expression);
    }

    /// Add a solution-dependent capacitor with a device-line `IC=` seed.
    ///
    /// `branch_ordinal` is present only for Xyce, where the initial voltage is
    /// an enforced operating-point constraint and the same branch becomes the
    /// capacitor's physical lead-current observable after startup. Native and
    /// ngspice-compatible circuits retain only the transient seed.
    pub(crate) fn add_with_value_expression_and_ic(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        spec: SolutionDependentCapacitorSpec,
        branch_ordinal: Option<NodeId>,
    ) {
        let SolutionDependentCapacitorSpec {
            capacitance,
            value_expression,
            ic,
        } = spec;
        match branch_ordinal {
            Some(branch_ordinal) => {
                self.add_with_ic_branch(name, node_pos, node_neg, capacitance, ic, branch_ordinal)
            }
            None => self.add_with_ic(name, node_pos, node_neg, capacitance, ic),
        }
        self.give_last_a_value_expression(value_expression);
    }

    fn give_last_a_value_expression(&mut self, value_expression: SolutionDependentCapacitor) {
        let index = self
            .value_expressions
            .len()
            .checked_sub(1)
            .expect("capacitor expression storage follows capacitor storage");
        self.value_expressions[index] = Some(value_expression);
        self.value_expression_states[index] = Some(SolutionDependentCapacitorState::default());
        self.expression_valued.push(index);
    }

    /// Bind all retained solution-dependent capacitance expressions to the
    /// circuit's node and branch maps.
    pub fn bind_value_expression_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), String>
    where
        FN: Fn(&str) -> Option<usize> + Copy,
        FB: Fn(&str) -> Option<usize> + Copy,
    {
        for expression in self.value_expressions.iter_mut().flatten() {
            expression.bind_references(resolve_node, resolve_branch)?;
        }
        Ok(())
    }

    /// What capacitor `index`'s companion current gains from the voltage
    /// sources prescribe across it: its capacitance times their exact
    /// outgoing rate, in place of the companion's difference of that voltage.
    pub(crate) fn prescribed_current(
        &self,
        index: usize,
        dt: Value,
        coeff: &CompanionCoefficients,
    ) -> Value {
        self.prescribed.as_deref().map_or(0.0, |prescribed| {
            prescribed.current(index, self.capacitances[index], dt, coeff)
        })
    }

    /// Shift every capacitor's history back one accepted step and store the
    /// newest voltage and current of each.
    pub(crate) fn accept_history(&mut self, states: impl Iterator<Item = (Value, Value)>) {
        std::mem::swap(&mut self.v_prev_prev_prev, &mut self.v_prev_prev);
        std::mem::swap(&mut self.v_prev_prev, &mut self.v_prev);
        for ((v_prev, i_prev), state) in self.v_prev.iter_mut().zip(&mut self.i_prev).zip(states) {
            (*v_prev, *i_prev) = state;
        }
    }

    /// Access a retained solution-dependent capacitance evaluator by storage
    /// index.
    pub fn value_expression(&self, index: usize) -> Option<&SolutionDependentCapacitor> {
        self.value_expressions.get(index).and_then(Option::as_ref)
    }

    /// Mutably access a retained solution-dependent capacitance evaluator by
    /// storage index for analysis-time evaluation and state updates.
    pub fn value_expression_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut SolutionDependentCapacitor> {
        self.value_expressions
            .get_mut(index)
            .and_then(Option::as_mut)
    }

    /// Linearize an effective solution-dependent capacitance, including the
    /// static instance/model scale. Returns `None` for a static capacitor.
    pub fn linearize_effective_capacitance(
        &mut self,
        index: usize,
        solution: &[Value],
        time: Value,
    ) -> Option<SolutionDependentCapacitorLinearization> {
        let scale = *self.capacitances.get(index)?;
        let expression = self.value_expression_mut(index)?;
        let mut linearization = expression.linearize(solution, time);
        linearization.value *= scale;
        for (_, partial) in &mut linearization.partials {
            *partial *= scale;
        }
        Some(linearization)
    }

    /// Evaluate every expression capacitor at an instant of a periodic orbit
    /// whose operator differences charges as charges. Each keeps `±C` there
    /// on its terminals, which is all of a prescribed `q = C(t)·v`. A
    /// solution-controlled one integrates `i = C(x)·dv/dt`, Xyce's law, whose
    /// response to the rest of the solution no charge of the state carries:
    /// it is returned for the caller to add as conductance once it has the
    /// orbit's rates.
    pub(crate) fn prepare_small_signal_at_instant(
        &mut self,
        solution: &[Value],
        time: Value,
        frequency: Value,
    ) -> Result<Vec<CapacitanceAtInstant>, String> {
        let mut laws = Vec::new();
        for index in 0..self.len() {
            let Some(expression) = self.value_expression_mut(index) else {
                continue;
            };
            expression.set_frequency(frequency);
            let solution_dependent = expression.is_solution_dependent();
            let linearization = self
                .linearize_effective_capacitance(index, solution, time)
                .ok_or_else(|| {
                    format!(
                        "solution-dependent capacitor '{}' has no evaluator",
                        self.names[index]
                    )
                })?;
            let capacitance = linearization.value;
            if !capacitance.is_finite() || capacitance < 0.0 {
                return Err(format!(
                    "solution-dependent capacitor '{}' evaluated to invalid small-signal capacitance {capacitance} at t={time:.17e} s",
                    self.names[index]
                ));
            }
            self.effective_capacitances[index] = capacitance;
            let stamp = self.stamps[index];
            let terminals = [stamp.pp.row.checked_sub(1), stamp.nn.row.checked_sub(1)];
            let partials = &mut self.small_signal_charge_partials[index];
            partials.clear();
            for (terminal, sign) in terminals.into_iter().zip([1.0, -1.0]) {
                if let Some(column) = terminal {
                    partials.push((column, sign * capacitance));
                }
            }
            if solution_dependent {
                let at = |terminal: Option<usize>| {
                    terminal
                        .and_then(|row| solution.get(row))
                        .copied()
                        .unwrap_or(0.0)
                };
                laws.push(CapacitanceAtInstant {
                    terminals,
                    capacitance,
                    voltage: at(terminals[0]) - at(terminals[1]),
                    partials: linearization.partials,
                });
            }
        }
        Ok(laws)
    }

    /// Evaluate and cache every solution-dependent capacitance at a
    /// small-signal operating state. In the transient law i = C(x) dv/dt,
    /// the control derivative multiplies the bias rate, zero at a DC point.
    /// An explicit Q= expression instead goes through a behavioral ddt.
    pub(crate) fn prepare_solution_dependent_small_signal(
        &mut self,
        solution: &[Value],
        time: Value,
        frequency: Value,
    ) -> Result<(), String> {
        for index in 0..self.len() {
            if self.value_expression(index).is_none() {
                continue;
            }
            self.value_expression_mut(index)
                .expect("checked above")
                .set_frequency(frequency);
            let linearization = self
                .linearize_effective_capacitance(index, solution, time)
                .ok_or_else(|| {
                    format!(
                        "solution-dependent capacitor '{}' has no evaluator",
                        self.names[index]
                    )
                })?;
            let capacitance = linearization.value;
            if !capacitance.is_finite() || capacitance < 0.0 {
                return Err(format!(
                    "solution-dependent capacitor '{}' evaluated to invalid small-signal capacitance {capacitance} at {frequency:.17e} Hz",
                    self.names[index]
                ));
            }
            self.effective_capacitances[index] = capacitance;
            let stamp = self.stamps[index];
            let pos_col = stamp.pp.row.checked_sub(1);
            let neg_col = stamp.nn.row.checked_sub(1);
            let partials = &mut self.small_signal_charge_partials[index];
            partials.clear();
            if let Some(column) = pos_col {
                partials.push((column, capacitance));
            }
            if let Some(column) = neg_col {
                partials.push((column, -capacitance));
            }
            if !self.xyce_external_ac_charge {
                continue;
            }
            let voltage = |column: Option<usize>| {
                column.and_then(|i| solution.get(i)).copied().unwrap_or(0.0)
            };
            let v_op = voltage(pos_col) - voltage(neg_col);
            for (column, dcdx) in linearization.partials {
                if Some(column) == pos_col || Some(column) == neg_col {
                    continue;
                }
                let derivative = v_op * dcdx;
                if !derivative.is_finite() {
                    return Err(format!(
                        "solution-dependent capacitor '{}' produced invalid small-signal dQ/dX {derivative} at {frequency:.17e} Hz",
                        self.names[index]
                    ));
                }
                partials.push((column, derivative));
            }
        }
        Ok(())
    }

    /// Initialize solution-dependent charge history from an accepted DC
    /// solution. Xyce's DC charge remains `C(V)*V`; transient steps then
    /// integrate the effective capacitance between accepted points.
    pub fn initialize_solution_dependent_from_dc(&mut self, solution: &[Value], time: Value) {
        for index in 0..self.stamps.len() {
            if self
                .value_expressions
                .get(index)
                .and_then(Option::as_ref)
                .is_none()
            {
                continue;
            }
            let Some(linearization) = self.linearize_effective_capacitance(index, solution, time)
            else {
                continue;
            };
            let c = linearization.value;
            if !c.is_finite() || c < 0.0 {
                continue;
            }
            let stamp = self.stamps[index];
            let v_dc = if stamp.pp.row > 0 {
                solution.get(stamp.pp.row - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            } - if stamp.nn.row > 0 {
                solution.get(stamp.nn.row - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            let dqdx = linearization
                .partials
                .iter()
                .map(|(column, partial)| (*column, *partial * v_dc))
                .collect();
            if let Some(state) = self
                .value_expression_states
                .get_mut(index)
                .and_then(Option::as_mut)
            {
                state.c_prev = c;
                state.q_prev = c * v_dc;
                state.q_prev_prev = state.q_prev;
                state.charge_increment_prev = 0.0;
                state.dcdx_prev = linearization.partials;
                state.dqdx_prev = dqdx;
                self.effective_capacitances[index] = c;
            }
            // Seed each integral's input from the accepted origin solution.
            // Derivative probes above are trial values, never accepted history.
            if let Some(expression) = self.value_expression_mut(index) {
                expression.accept_transient_step(solution, time);
            }
        }
    }

    /// Start a new integration epoch from an authenticated periodic solution.
    /// Call after restoring SDT constants and the physical terminal currents.
    /// Solution-controlled C uses an arbitrary charge origin; prescribed C
    /// retains its physical Q=C(t)*V. Both start a fresh increment history.
    /// The first resumed interval must be order one, so no fictitious earlier
    /// charge samples enter Gear2/Trap. Subsequent accepts build real history.
    pub(crate) fn initialize_solution_dependent_periodic_origin(
        &mut self,
        solution: &[Value],
        history_step: Value,
        coeff: &CompanionCoefficients,
    ) -> Result<(), String> {
        for index in 0..self.len() {
            let Some(linearization) = self.linearize_effective_capacitance(index, solution, 0.0)
            else {
                continue;
            };
            let capacitance = linearization.value;
            if !capacitance.is_finite()
                || capacitance < 0.0
                || linearization
                    .partials
                    .iter()
                    .any(|(_, value)| !value.is_finite())
                || !self.i_prev[index].is_finite()
            {
                return Err(format!(
                    "capacitor '{}' has invalid periodic origin state",
                    self.names[index]
                ));
            }
            let stamp = self.stamps[index];
            let voltage = |node: usize| node.checked_sub(1).map_or(0.0, |column| solution[column]);
            let voltage = voltage(stamp.pp.row) - voltage(stamp.nn.row);
            let charge = if self
                .value_expression(index)
                .unwrap()
                .is_solution_dependent()
            {
                0.0
            } else {
                capacitance * voltage
            };
            self.value_expression_states[index] = Some(SolutionDependentCapacitorState {
                c_prev: capacitance,
                q_prev: charge,
                q_prev_prev: charge,
                charge_increment_prev: 0.0,
                dcdx_prev: linearization.partials,
                dqdx_prev: Vec::new(),
            });
            self.effective_capacitances[index] = capacitance;
            self.v_prev[index] = voltage;
            self.v_prev_prev[index] = voltage;
            self.v_prev_prev_prev[index] = voltage;
            self.i_eq[index] = coeff.capacitor_ieq(
                capacitance,
                history_step,
                voltage,
                voltage,
                self.i_prev[index],
            );
            self.value_expression_mut(index)
                .expect("linearized expression")
                .accept_transient_step(solution, 0.0);
        }
        Ok(())
    }

    /// Stamp the DAE companion for every solution-dependent capacitor.
    ///
    /// Trial Newton points use the trapezoidal charge increment
    /// `q = q_old + 0.5*(C_old+C_new)*dV`. Its Jacobian holds all accepted
    /// history fixed: the terminal coefficient is the average capacitance,
    /// and every control contributes `0.5*dV*dC/dX`. An accumulated historical
    /// derivative is not the Jacobian of this discrete step. A prescribed
    /// time-only capacitance instead uses Q=C(t)*V and terminal coefficient C.
    pub(crate) fn stamp_solution_dependent_transient_companion(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        step: SolutionDependentCompanionStep<'_>,
    ) -> Result<(), String> {
        self.stamp_solution_dependent_companion(matrix, rhs, solution, step, None, false)
    }

    /// The shared discrete-step Jacobian plus optional physical-current
    /// residuals for shooting's differentiated step map.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stamp_solution_dependent_shooting_companion(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        step: SolutionDependentCompanionStep<'_>,
        currents: &mut [Value],
        physical_probe: bool,
    ) -> Result<(), String> {
        self.stamp_solution_dependent_companion(
            matrix,
            rhs,
            solution,
            step,
            Some(currents),
            physical_probe,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stamp_solution_dependent_companion(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        step: SolutionDependentCompanionStep<'_>,
        mut currents: Option<&mut [Value]>,
        physical_probe: bool,
    ) -> Result<(), String> {
        let SolutionDependentCompanionStep {
            time,
            dt,
            coeff,
            num_nodes,
        } = step;
        if !dt.is_finite() || dt <= 0.0 {
            return Err(format!(
                "solution-dependent capacitor companion requires a finite positive dt, got {dt}"
            ));
        }
        if !self.has_solution_dependent_values() {
            return Ok(());
        }
        let charge_factor = coeff.coeff_g / dt;
        if !charge_factor.is_finite() {
            return Err(format!(
                "solution-dependent capacitor companion produced invalid charge coefficient {charge_factor}"
            ));
        }

        for position in 0..self.expression_valued.len() {
            let index = self.expression_valued[position];
            let Some(expression) = self.value_expression(index) else {
                continue;
            };
            let solution_dependent = expression.is_solution_dependent();
            let linearization = self
                .linearize_effective_capacitance(index, solution, time)
                .ok_or_else(|| {
                    format!(
                        "solution-dependent capacitor '{}' has no evaluator",
                        self.names[index]
                    )
                })?;
            let capacitance = linearization.value;
            if !capacitance.is_finite() || capacitance < 0.0 {
                return Err(format!(
                    "solution-dependent capacitor '{}' evaluated to invalid capacitance {capacitance}",
                    self.names[index]
                ));
            }

            let stamp = self.stamps[index];
            let v_new = if stamp.pp.row > 0 {
                solution.get(stamp.pp.row - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            } - if stamp.nn.row > 0 {
                solution.get(stamp.nn.row - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            let state = self
                .value_expression_states
                .get_mut(index)
                .and_then(Option::as_mut)
                .ok_or_else(|| {
                    format!(
                        "solution-dependent capacitor '{}' has no history state",
                        self.names[index]
                    )
                })?;

            // Be robust for direct CircuitData users that stamp without the
            // transient startup helper: seed a physically consistent state at
            // the first trial point rather than treating zero charge as real.
            if !state.c_prev.is_finite()
                || !state.q_prev.is_finite()
                || !state.q_prev_prev.is_finite()
            {
                state.c_prev = capacitance;
                state.q_prev = capacitance * self.v_prev[index];
                state.q_prev_prev = state.q_prev;
                state.charge_increment_prev = 0.0;
                state.dcdx_prev = linearization.partials.clone();
                state.dqdx_prev = linearization
                    .partials
                    .iter()
                    .map(|(column, partial)| (*column, *partial * self.v_prev[index]))
                    .collect();
            }

            let half_delta_v = v_new.midpoint(-self.v_prev[index]);
            let terminal_derivative = if solution_dependent {
                state.c_prev.midpoint(capacitance)
            } else {
                capacitance
            };
            let charge_increment =
                state.charge_increment(capacitance, v_new, self.v_prev[index], solution_dependent);
            let dqd_x = linearization
                .partials
                .iter()
                .map(|&(column, dcdx)| (column, half_delta_v * dcdx));

            // Differentiate charge increments before adding the arbitrary
            // charge origin. Retain the preceding increment independently for
            // Gear; subtracting two accumulated Q samples loses the same bits.
            let current = coeff.capacitor_current(
                1.0,
                dt,
                charge_increment,
                0.0,
                -state.charge_increment_prev,
                self.i_prev[index],
            );
            if let Some(currents) = currents.as_deref_mut() {
                currents[index] = current;
            }
            if physical_probe {
                // Certify the real current, without a large Jacobian*x term
                // inflating the residual's relative tolerance.
                if let Some(ordinal) = self.ic_branch_indices[index] {
                    let branch = num_nodes + ordinal - 1;
                    if stamp.pp.row != stamp.nn.row {
                        if stamp.pp.row > 0 {
                            matrix.add(stamp.pp.row - 1, branch, 1.0);
                        }
                        if stamp.nn.row > 0 {
                            matrix.add(stamp.nn.row - 1, branch, -1.0);
                        }
                    }
                    matrix.add(branch, branch, 1.0);
                    rhs[branch] += current;
                } else if stamp.pp.row != stamp.nn.row {
                    if stamp.pp.row > 0 {
                        rhs[stamp.pp.row - 1] -= current;
                    }
                    if stamp.nn.row > 0 {
                        rhs[stamp.nn.row - 1] += current;
                    }
                }
                self.effective_capacitances[index] = capacitance;
                continue;
            }

            let pos_col = (stamp.pp.row > 0).then(|| stamp.pp.row - 1);
            let neg_col = (stamp.nn.row > 0).then(|| stamp.nn.row - 1);
            let mut derivative_terms = Vec::with_capacity(dqd_x.len() + 2);
            if let Some(column) = pos_col {
                derivative_terms.push((column, terminal_derivative));
            }
            if let Some(column) = neg_col {
                derivative_terms.push((column, -terminal_derivative));
            }
            for (column, derivative) in dqd_x {
                derivative_terms.push((column, derivative));
            }

            let mut affine = current;
            let mut current_derivatives = Vec::with_capacity(derivative_terms.len());
            for (column, derivative) in derivative_terms {
                let d_current = charge_factor * derivative;
                if !d_current.is_finite() {
                    return Err(format!(
                        "solution-dependent capacitor '{}' produced invalid dI/dX {d_current}",
                        self.names[index]
                    ));
                }
                affine -= d_current * solution.get(column).copied().unwrap_or(0.0);
                current_derivatives.push((column, d_current));
            }

            if let Some(branch_ordinal) = self.ic_branch_indices[index] {
                let branch = num_nodes + branch_ordinal - 1;
                if stamp.pp.row > 0 && stamp.pp.row != stamp.nn.row {
                    matrix.add(stamp.pp.row - 1, branch, 1.0);
                }
                if stamp.nn.row > 0 && stamp.pp.row != stamp.nn.row {
                    matrix.add(stamp.nn.row - 1, branch, -1.0);
                }

                // Ibranch is the physical lead current. Scale a stiff
                // companion row by its terminal conductance without changing
                // the exact nonlinear affine equation:
                //
                //     Ibranch - sum(dI/dx * x) = affine.
                let terminal_conductance = charge_factor * capacitance;
                let use_scaled_row = terminal_conductance.is_finite()
                    && terminal_conductance.abs() > 1.0
                    && coeff.coeff_g != 0.0;
                if use_scaled_row {
                    for (column, derivative) in current_derivatives {
                        matrix.add(branch, column, derivative / terminal_conductance);
                    }
                    matrix.add(branch, branch, -1.0 / terminal_conductance);
                    rhs[branch] -= affine / terminal_conductance;
                } else {
                    for (column, derivative) in current_derivatives {
                        matrix.add(branch, column, -derivative);
                    }
                    matrix.add(branch, branch, 1.0);
                    rhs[branch] += affine;
                }
            } else if stamp.pp.row != stamp.nn.row {
                for (column, derivative) in current_derivatives {
                    if stamp.pp.row > 0 {
                        matrix.add(stamp.pp.row - 1, column, derivative);
                    }
                    if stamp.nn.row > 0 {
                        matrix.add(stamp.nn.row - 1, column, -derivative);
                    }
                }
                if stamp.pp.row > 0 {
                    rhs[stamp.pp.row - 1] -= affine;
                }
                if stamp.nn.row > 0 {
                    rhs[stamp.nn.row - 1] += affine;
                }
            }
            self.effective_capacitances[index] = capacitance;
        }
        Ok(())
    }

    /// Commit solution-dependent charge and derivative history after an
    /// accepted transient step. The ordinary capacitor voltage/current
    /// histories are rotated here as well, so callers can skip these devices
    /// in the static companion updater.
    pub fn update_solution_dependent_state_with_coefficients(
        &mut self,
        solution: &[Value],
        accepted_time: Value,
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
    ) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        for position in 0..self.expression_valued.len() {
            let index = self.expression_valued[position];
            let Some(expression) = self.value_expression(index) else {
                continue;
            };
            let solution_dependent = expression.is_solution_dependent();
            let Some(linearization) =
                self.linearize_effective_capacitance(index, solution, accepted_time)
            else {
                continue;
            };
            let capacitance = linearization.value;
            if !capacitance.is_finite() || capacitance < 0.0 {
                continue;
            }
            let stamp = self.stamps[index];
            let v_new = if stamp.pp.row > 0 {
                solution.get(stamp.pp.row - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            } - if stamp.nn.row > 0 {
                solution.get(stamp.nn.row - 1).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            let state = self
                .value_expression_states
                .get_mut(index)
                .and_then(Option::as_mut)
                .expect("solution-dependent capacitor history follows storage");
            if !state.c_prev.is_finite()
                || !state.q_prev.is_finite()
                || !state.q_prev_prev.is_finite()
            {
                state.c_prev = capacitance;
                state.q_prev = capacitance * self.v_prev[index];
                state.q_prev_prev = state.q_prev;
                state.charge_increment_prev = 0.0;
                state.dcdx_prev = linearization.partials.clone();
                state.dqdx_prev = linearization
                    .partials
                    .iter()
                    .map(|(column, partial)| (*column, *partial * self.v_prev[index]))
                    .collect();
            }
            let charge_increment =
                state.charge_increment(capacitance, v_new, self.v_prev[index], solution_dependent);
            let charge = if solution_dependent {
                state.q_prev + charge_increment
            } else {
                capacitance * v_new
            };
            let integrate =
                |origin, slope| add_scaled_voltage_change(origin, slope, v_new, self.v_prev[index]);
            let mut dqd_x = Vec::with_capacity(linearization.partials.len());
            for (column, dcdx) in &linearization.partials {
                let old_dcdx = solution_partial(&state.dcdx_prev, *column);
                let old_dqdx = solution_partial(&state.dqdx_prev, *column);
                dqd_x.push((*column, integrate(old_dqdx, old_dcdx.midpoint(*dcdx))));
            }
            for (column, old_dqdx) in &state.dqdx_prev {
                if !linearization
                    .partials
                    .iter()
                    .any(|(current_column, _)| current_column == column)
                {
                    let old_dcdx = solution_partial(&state.dcdx_prev, *column);
                    dqd_x.push((*column, integrate(*old_dqdx, 0.5 * old_dcdx)));
                }
            }
            let current = coeff.capacitor_current(
                1.0,
                dt,
                charge_increment,
                0.0,
                -state.charge_increment_prev,
                self.i_prev[index],
            );

            state.q_prev_prev = state.q_prev;
            state.q_prev = charge;
            state.charge_increment_prev = charge_increment;
            state.c_prev = capacitance;
            state.dcdx_prev = linearization.partials;
            state.dqdx_prev = dqd_x;
            self.v_prev_prev_prev[index] = self.v_prev_prev[index];
            self.v_prev_prev[index] = self.v_prev[index];
            self.v_prev[index] = v_new;
            self.i_prev[index] = self.ic_branch_indices[index]
                .and_then(|branch_ordinal| solution.get(num_nodes + branch_ordinal - 1))
                .copied()
                .unwrap_or(current);
            self.effective_capacitances[index] = capacitance;
            if let Some(expression) = self.value_expression_mut(index) {
                expression.accept_transient_step(solution, accepted_time);
            }
        }
    }

    /// Add a simulator-generated capacitor that owns private integration
    /// state. It remains in the canonical capacitor pipeline while carrying
    /// explicit provenance for public introspection and output filtering.
    pub fn add_internal(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        capacitance: Value,
    ) {
        self.add(name, node_pos, node_neg, capacitance);
        *self
            .internal
            .last_mut()
            .expect("capacitor provenance follows capacitor storage") = true;
    }

    /// Add a capacitor whose `IC=` is enforced as an ideal voltage source
    /// during Xyce operating-point solves.
    pub fn add_with_ic_branch(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        capacitance: Value,
        ic: Value,
        branch_ordinal: NodeId,
    ) {
        self.add_with_ic(name, node_pos, node_neg, capacitance, ic);
        *self
            .ic_branch_indices
            .last_mut()
            .expect("capacitor IC branch storage follows capacitor storage") = Some(branch_ordinal);
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Number of capacitors authored by the input netlist.
    pub fn authored_len(&self) -> usize {
        self.names
            .len()
            .saturating_sub(self.internal.iter().filter(|&&internal| internal).count())
    }

    /// Whether the capacitor at `index` is a simulator-generated companion.
    pub fn is_internal(&self, index: usize) -> bool {
        self.internal.get(index).copied().unwrap_or(false)
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Whether any retained capacitor value must be evaluated from the trial
    /// circuit solution rather than treated as a fixed numeric value.
    pub fn has_solution_dependent_values(&self) -> bool {
        !self.expression_valued.is_empty()
    }

    /// Whether any capacitance reads the solution, so that its step
    /// integrates `i = C(x)·dv/dt` rather than differencing a charge.
    pub(crate) fn has_solution_controlled_values(&self) -> bool {
        self.value_expressions
            .iter()
            .flatten()
            .any(SolutionDependentCapacitor::is_solution_dependent)
    }

    /// Link all stamps to a StaticMatrix for O(1) access
    pub fn link_indices(
        &mut self,
        matrix: &StaticMatrix,
        get_branch_idx: impl Fn(NodeId) -> usize,
    ) {
        for (index, stamp) in self.stamps.iter_mut().enumerate() {
            stamp.link(matrix);

            let Some(branch_ordinal) = self.ic_branch_indices[index] else {
                self.ic_branch_csc_indices[index] = [None; 5];
                continue;
            };
            let branch = get_branch_idx(branch_ordinal);
            let pos = stamp.pp.row;
            let neg = stamp.nn.row;
            self.ic_branch_csc_indices[index] = [
                (pos != neg && pos > 0)
                    .then(|| matrix.get_index(branch - 1, pos - 1))
                    .flatten(),
                (pos != neg && pos > 0)
                    .then(|| matrix.get_index(pos - 1, branch - 1))
                    .flatten(),
                (pos != neg && neg > 0)
                    .then(|| matrix.get_index(branch - 1, neg - 1))
                    .flatten(),
                (pos != neg && neg > 0)
                    .then(|| matrix.get_index(neg - 1, branch - 1))
                    .flatten(),
                matrix.get_index(branch - 1, branch - 1),
            ];
        }
    }

    /// Stamp Xyce capacitor `IC=` constraints for an operating-point solve.
    /// The branch current participates in terminal KCL and the branch row
    /// enforces `V(pos) - V(neg) = IC`.
    #[inline]
    pub fn stamp_ic_operating_point_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
    ) {
        for index in 0..self.len() {
            let Some(branch_ordinal) = self.ic_branch_indices[index] else {
                continue;
            };
            let branch = num_nodes + branch_ordinal;
            let entries = self.ic_branch_csc_indices[index];
            if let Some(entry) = entries[0] {
                matrix.stamp_direct(entry, 1.0);
            }
            if let Some(entry) = entries[1] {
                matrix.stamp_direct(entry, 1.0);
            }
            if let Some(entry) = entries[2] {
                matrix.stamp_direct(entry, -1.0);
            }
            if let Some(entry) = entries[3] {
                matrix.stamp_direct(entry, -1.0);
            }
            rhs[branch - 1] = self.ic[index].unwrap_or(0.0);
        }
    }

    /// Triplet-matrix form of the Xyce operating-point IC constraint.
    #[inline]
    pub fn stamp_ic_operating_point(
        &self,
        matrix: &mut TripletMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
    ) {
        for index in 0..self.len() {
            let Some(branch_ordinal) = self.ic_branch_indices[index] else {
                continue;
            };
            let branch = num_nodes + branch_ordinal;
            let pos = self.stamps[index].pp.row;
            let neg = self.stamps[index].nn.row;
            if pos != neg && pos > 0 {
                matrix.push(branch - 1, pos - 1, 1.0);
                matrix.push(pos - 1, branch - 1, 1.0);
            }
            if pos != neg && neg > 0 {
                matrix.push(branch - 1, neg - 1, -1.0);
                matrix.push(neg - 1, branch - 1, -1.0);
            }
            rhs[branch - 1] = self.ic[index].unwrap_or(0.0);
        }
    }

    /// Project the physical small-signal lead current of every IC capacitor
    /// into its public branch-current slot. The OP-only branch equation is
    /// intentionally reused as the stable observable identity across AC,
    /// noise, and distortion results.
    pub fn project_complex_ic_branch_currents(
        &self,
        solution: &[Complex64],
        currents: &mut [Complex64],
        omega: Value,
    ) {
        let voltage = |node: usize| {
            node.checked_sub(1)
                .and_then(|slot| solution.get(slot))
                .copied()
                .unwrap_or_default()
        };
        self.project_complex_ic_branch_currents_with_voltage(
            solution,
            currents,
            omega,
            |[p, n]| voltage(p) - voltage(n),
        );
    }

    pub(crate) fn project_complex_ic_branch_currents_with_voltage(
        &self,
        solution: &[Complex64],
        currents: &mut [Complex64],
        omega: Value,
        drop: impl Fn([usize; 2]) -> Complex64 + Copy,
    ) {
        for (index, branch_ordinal) in self.ic_branch_indices.iter().copied().enumerate() {
            let Some(branch_ordinal) = branch_ordinal else {
                continue;
            };
            if let Some(current) = branch_ordinal
                .checked_sub(1)
                .and_then(|slot| currents.get_mut(slot))
            {
                *current = self.ac_lead_current(index, solution, omega, drop);
            }
        }
    }

    /// Whether the small-signal matrix at `omega` keeps the voltage of the
    /// capacitor at `index` in place of its admittance.
    pub(crate) fn is_held_at(&self, index: usize, omega: Value) -> bool {
        omega == 0.0 && self.holds_states_at_dc && self.held_states.binary_search(&index).is_ok()
    }

    pub(crate) fn ac_current_row(&self, index: usize) -> Option<(usize, Value)> {
        self.ac_current_rows.get(index).copied().flatten()
    }

    pub(crate) fn ac_lead_current(
        &self,
        index: usize,
        solution: &[Complex64],
        omega: Value,
        drop: impl Fn([usize; 2]) -> Complex64,
    ) -> Complex64 {
        if let Some((row, _)) = self.ac_current_row(index) {
            return solution[row];
        }
        let stamp = self.stamps[index];
        let terminals = [stamp.pp.row, stamp.nn.row];
        let incremental_charge = if self.value_expression(index).is_some() {
            // The terminal pair contributes C times its voltage drop.
            // External control derivatives remain independent terms.
            let mut partials = self.small_signal_charge_partials[index].as_slice();
            let mut charge = Complex64::default();
            if let [(p, c), (n, minus_c), other @ ..] = partials
                && terminals.map(|i| i.checked_sub(1)) == [Some(*p), Some(*n)]
                && *c == -*minus_c
            {
                charge = *c * drop(terminals);
                partials = other;
            }
            for &(column, derivative) in partials {
                charge += solution.get(column).copied().unwrap_or_default() * derivative;
            }
            charge
        } else {
            self.effective_capacitances[index] * drop(terminals)
        };
        Complex64::new(0.0, omega) * incremental_charge
    }

    /// Stamp all capacitors for transient analysis using optimized direct stamping
    ///
    /// This is the unified stamping method for both StaticMatrix (direct) and TripletMatrix
    #[inline]
    pub fn stamp_transient_companion(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
    ) {
        self.stamp_transient_companions::<true, true>(matrix, rhs, dt, coeff, num_nodes);
    }

    /// Stamp only capacitors with an explicit physical-current unknown.
    pub(crate) fn stamp_transient_branch_companions(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
    ) {
        self.stamp_transient_companions::<false, true>(matrix, rhs, dt, coeff, num_nodes);
    }

    pub(crate) fn stamp_transient_norton_companions(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
    ) {
        self.stamp_transient_companions::<true, false>(matrix, rhs, dt, coeff, 0);
    }

    fn stamp_transient_companions<const NORTON: bool, const BRANCH: bool>(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
    ) {
        for (i, stamp) in self.stamps.iter().enumerate() {
            if self
                .value_expressions
                .get(i)
                .and_then(Option::as_ref)
                .is_some()
            {
                continue;
            }
            // geq = coeff_g * C / dt
            let geq = coeff.capacitor_geq(self.capacitances[i], dt);

            if let Some(branch_ordinal) = self.ic_branch_indices[i] {
                if !BRANCH {
                    continue;
                }
                // The Xyce IC branch is the capacitor's physical lead current,
                // so make it the terminal-KCL current instead of recovering an
                // observer from `geq*V - i_eq`.  The latter subtracts two very
                // large, nearly equal values at small timesteps and can lose
                // every useful digit of a modest lead current.
                //
                // For finite nonzero geq, scale the companion equation
                //
                //     I = geq*V - i_eq
                //
                // into `V - I/geq = i_eq/geq`.  This is algebraically
                // identical to the Norton companion but keeps both its matrix
                // coefficients and RHS well conditioned.  If reciprocal
                // scaling would overflow, retain the unscaled equation while
                // still using the branch current directly in KCL.
                let entries = self.ic_branch_csc_indices[i];
                if let Some(entry) = entries[1] {
                    matrix.stamp_direct(entry, 1.0);
                }
                if let Some(entry) = entries[3] {
                    matrix.stamp_direct(entry, -1.0);
                }

                // Scale only when the Norton conductance exceeds unity. For a
                // small conductance, `I - geq*V = -i_eq` is already the
                // better-conditioned row and avoids manufacturing a huge
                // `1/geq` coefficient.
                let use_scaled_row = geq.is_finite() && geq.abs() > 1.0 && coeff.coeff_g != 0.0;
                let scaled_rhs = if use_scaled_row {
                    // Form i_eq/geq directly. Cancelling C/dt analytically
                    // prevents an overflowing intermediate i_eq even when the
                    // normalized history is perfectly representable.
                    // Gear's voltage weights sum to coeff_g. Apply the
                    // second weight to the change in voltage so a constant
                    // bias stays exact even on unequal steps. An ulp in this
                    // row becomes geq times that error in the lead current.
                    let mut history = self.v_prev[i];
                    if coeff.needs_two_history {
                        let delta = self.v_prev_prev[i] - self.v_prev[i];
                        let weight = coeff.coeff_v_n_minus_1 / coeff.coeff_g;
                        if delta.is_finite() {
                            history += weight * delta;
                        } else {
                            // Opposite finite extremes can overflow the
                            // difference even when the weighted sum fits.
                            history = (coeff.coeff_v_n / coeff.coeff_g) * self.v_prev[i]
                                + weight * self.v_prev_prev[i];
                        }
                    }
                    if coeff.coeff_i_n != 0.0 {
                        history += coeff.coeff_i_n * self.i_prev[i] / geq;
                    }
                    history
                } else {
                    Value::NAN
                };
                if use_scaled_row && scaled_rhs.is_finite() {
                    let reciprocal_geq = 1.0 / geq;
                    if let Some(entry) = entries[0] {
                        matrix.stamp_direct(entry, 1.0);
                    }
                    if let Some(entry) = entries[2] {
                        matrix.stamp_direct(entry, -1.0);
                    }
                    if let Some(entry) = entries[4] {
                        matrix.stamp_direct(entry, -reciprocal_geq);
                    }
                    rhs[num_nodes + branch_ordinal - 1] = scaled_rhs;
                } else {
                    let i_eq = coeff.capacitor_ieq(
                        self.capacitances[i],
                        dt,
                        self.v_prev[i],
                        self.v_prev_prev[i],
                        self.i_prev[i],
                    );
                    // This also gives a zero-capacitance device the exact
                    // `I = -i_eq` identity without dividing by zero. Invalid
                    // non-finite device data remains non-finite here and is
                    // rejected by the normal matrix-solve validation.
                    if let Some(entry) = entries[0] {
                        matrix.stamp_direct(entry, -geq);
                    }
                    if let Some(entry) = entries[2] {
                        matrix.stamp_direct(entry, geq);
                    }
                    if let Some(entry) = entries[4] {
                        matrix.stamp_direct(entry, 1.0);
                    }
                    rhs[num_nodes + branch_ordinal - 1] = -i_eq;
                }
            } else if NORTON && stamp.pp.row != stamp.nn.row {
                // Compute the Norton history source only when this capacitor
                // actually uses the Norton terminal stamp.
                let i_eq = coeff.capacitor_ieq(
                    self.capacitances[i],
                    dt,
                    self.v_prev[i],
                    self.v_prev_prev[i],
                    self.i_prev[i],
                ) - self.prescribed_current(i, dt, coeff);
                stamp.stamp_direct(matrix, geq);
                if stamp.pp.row != 0 {
                    rhs[stamp.pp.row - 1] += i_eq;
                }
                if stamp.nn.row != 0 {
                    rhs[stamp.nn.row - 1] -= i_eq;
                }
            }
        }
    }

    /// Share the Norton incidence and Jacobian with traversals that remove
    /// analytically prescribed charge before forming numerical differences.
    pub(crate) fn stamp_norton_correction_with_current(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        current: impl Fn(usize) -> Value,
    ) {
        for (index, stamp) in self.stamps.iter().enumerate() {
            if self.ic_branch_indices[index].is_some()
                || self.value_expression(index).is_some()
                || stamp.pp.row == stamp.nn.row
            {
                continue;
            }
            let current = current(index);
            stamp.stamp_direct(matrix, coeff.capacitor_geq(self.capacitances[index], dt));
            if stamp.pp.row != 0 {
                rhs[stamp.pp.row - 1] -= current;
            }
            if stamp.nn.row != 0 {
                rhs[stamp.nn.row - 1] += current;
            }
        }
    }

    /// Form the physical Norton residual before adding large affine companions.
    pub(crate) fn stamp_transient_norton_residual(
        &self,
        rhs: &mut [Value],
        solution: &[Value],
        dt: Value,
        coeff: &CompanionCoefficients,
    ) {
        self.stamp_norton_current_rhs(rhs, |index| {
            let stamp = &self.stamps[index];
            let voltage = |node| if node == 0 { 0.0 } else { solution[node - 1] };
            coeff.capacitor_current(
                self.capacitances[index],
                dt,
                voltage(stamp.pp.row) - voltage(stamp.nn.row),
                self.v_prev[index],
                self.v_prev_prev[index],
                self.i_prev[index],
            ) + self.prescribed_current(index, dt, coeff)
        });
    }

    /// Use independently retained physical currents for a residual probe.
    pub(crate) fn stamp_norton_currents(&self, rhs: &mut [Value], currents: &[Value]) {
        self.stamp_norton_current_rhs(rhs, |index| currents[index]);
    }

    fn stamp_norton_current_rhs(&self, rhs: &mut [Value], current: impl Fn(usize) -> Value) {
        for (index, stamp) in self.stamps.iter().enumerate() {
            if self.ic_branch_indices[index].is_some()
                || self.value_expression(index).is_some()
                || stamp.pp.row == stamp.nn.row
            {
                continue;
            }
            let current = current(index);
            if stamp.pp.row != 0 {
                rhs[stamp.pp.row - 1] -= current;
            }
            if stamp.nn.row != 0 {
                rhs[stamp.nn.row - 1] += current;
            }
        }
    }
}

#[cfg(test)]
mod capacitor_state_tests {
    use super::*;
    use crate::numerics::integration::IntegrationMethod;

    #[test]
    fn tied_conductance_stamps_preserve_existing_entries_and_relink_clears_slots() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 1.0), (0, 1, 0.25), (1, 0, -0.5), (1, 1, 2.0)],
        )
        .unwrap();
        let original = matrix.values_mut().to_vec();
        let mut stamp = TwoTerminalStamp::new(1, 2);
        stamp.link(&matrix);
        assert!(stamp.csc_pn.is_some());
        for node in [1, 0, 2] {
            // Mutate terminal metadata while retaining the old linked slots.
            let topology = TwoTerminalStamp::new(node, node);
            stamp.pp = topology.pp;
            stamp.pn = topology.pn;
            stamp.np = topology.np;
            stamp.nn = topology.nn;
            stamp.link(&matrix);
            stamp.stamp_direct(&mut matrix, 1e100);
            assert_eq!(matrix.values_mut(), original);
            assert!(
                [stamp.csc_pp, stamp.csc_pn, stamp.csc_np, stamp.csc_nn]
                    .iter()
                    .all(Option::is_none)
            );
            let mut triplets = TripletMatrix::new(2);
            triplets.push(0, 0, 1.0);
            stamp.stamp_conductance(&mut triplets, 1e100);
            assert_eq!(triplets.entries().collect::<Vec<_>>(), [(0, 0, 1.0)]);
        }
        let topology = TwoTerminalStamp::new(1, 0);
        stamp.pp = topology.pp;
        stamp.pn = topology.pn;
        stamp.np = topology.np;
        stamp.nn = topology.nn;
        stamp.link(&matrix);
        stamp.stamp_direct(&mut matrix, 3.0);
        assert_eq!(matrix.values_mut(), &[4.0, -0.5, 0.25, 2.0]);
    }

    #[test]
    fn projecting_a_finite_common_mode_does_not_overflow() {
        let mut resistors = ResistorBranches::new();
        resistors.add("R1".into(), 1, 2, 1, 1.0, 1.0);
        for bias in [1e308, -1e308] {
            let mut solution = [bias, bias, 0.0];
            assert!(!resistors.enforce_voltage_constraints(&mut solution, 2));
            assert_eq!(solution, [bias, bias, 0.0]);
        }
    }

    #[test]
    fn tied_branch_passives_keep_their_current_equations() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 1.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .unwrap();
        let mut resistors = ResistorBranches::new();
        resistors.add("R1".into(), 1, 1, 1, 2.0, 2.0);
        resistors.link_indices(&matrix, |ordinal| 1 + ordinal);
        let mut rhs = [1.0, 0.0];
        resistors.stamp_all_direct(&mut matrix, &mut rhs, |ordinal| 1 + ordinal);
        assert_eq!(matrix.solve(&rhs).unwrap(), [1.0, 0.0]);
        let mut triplets = TripletMatrix::new(2);
        resistors.stamp_all(&mut triplets, &mut rhs, 1);
        assert_eq!(triplets.entries().collect::<Vec<_>>(), [(1, 1, -2.0)]);

        let mut capacitors = Capacitors::new();
        capacitors.add_with_ic_branch("C1".into(), 1, 1, 1.0, 0.0, 1);
        capacitors.link_indices(&matrix, |ordinal| 1 + ordinal);
        matrix.values_mut().copy_from_slice(&[1.0, 0.0, 0.0, 0.0]);
        capacitors.stamp_transient_companion(
            &mut matrix,
            &mut rhs,
            1e-10,
            &CompanionCoefficients::backward_euler(),
            1,
        );
        assert_eq!(matrix.solve(&rhs).unwrap(), [1.0, 0.0]);
        assert_eq!(matrix.values_mut(), &[1.0, 0.0, 0.0, -1e-10]);
    }

    fn assert_close(actual: Value, expected: Value) {
        let tolerance = 32.0 * Value::EPSILON * expected.abs().max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected:.17e}, got {actual:.17e}"
        );
    }

    #[test]
    fn ic_branch_gear_history_preserves_constant_bias_on_unequal_steps() {
        // At a step ratio of two, summing the normalized Gear weights
        // separately rounds a 250 mV bias down by one ulp. The resulting
        // error in a clamped 2 pF branch would be about a microamp.
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .unwrap();
        let mut caps = Capacitors::new();
        caps.add_with_ic_branch("C1".into(), 1, 0, 2e-12, 0.25, 1);
        caps.link_indices(&matrix, |ordinal| 1 + ordinal);
        let mut rhs = [0.0; 2];
        let dt = 1e-22;
        let coeff = CompanionCoefficients::gear2_variable_step(dt, dt / 2.0);
        caps.stamp_transient_companion(&mut matrix, &mut rhs, dt, &coeff, 1);
        assert_eq!(rhs[1], 0.25);

        // A real voltage change still contributes its full Gear history.
        caps.v_prev_prev[0] = 0.125;
        matrix.values_mut().fill(0.0);
        caps.stamp_transient_companion(&mut matrix, &mut rhs, dt, &coeff, 1);
        // (9 * V[n] - 4 * V[n-1]) / 5 for this step ratio.
        assert_close(rhs[1], 0.35);
    }

    #[test]
    fn ic_branch_companion_uses_physical_current_in_terminal_kcl() {
        let mut capacitors = Capacitors::new();
        capacitors.add_with_ic_branch("C1".to_string(), 1, 0, 1.0, 1.0, 1);

        // One node plus one capacitor-current branch, with every location
        // reserved just as Engine::build_matrix does for an IC capacitor.
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .expect("test matrix builds");
        capacitors.link_indices(&matrix, |branch_ordinal| 1 + branch_ordinal);

        // A one-ohm shunt makes KCL V + I(C1) = 0.  The tiny timestep
        // deliberately makes geq and i_eq about 1e10, the regime where an
        // observer equation would lose current precision by cancellation.
        matrix.add(0, 0, 1.0);
        let mut rhs = vec![0.0; 2];
        capacitors.stamp_transient_companion(
            &mut matrix,
            &mut rhs,
            1.0e-10,
            &CompanionCoefficients::backward_euler(),
            1,
        );
        let solution = matrix.solve(&rhs).expect("companion system solves");

        assert_close(solution[0] + solution[1], 0.0);
        assert!((solution[0] - 1.0).abs() < 2.0e-10);
        assert!((solution[1] + 1.0).abs() < 2.0e-10);
    }

    #[test]
    fn solution_dependent_initialization_seeds_sdt_from_accepted_inputs() {
        let mut capacitors = Capacitors::new();
        let expression = SolutionDependentCapacitor::new("C1".into(), "1+sdt(V(ctrl))").unwrap();
        capacitors.add_with_value_expression("C1".into(), 2, 0, 1.0, expression);
        capacitors
            .bind_value_expression_references(
                |name| (name.eq_ignore_ascii_case("ctrl")).then_some(1),
                |_| None,
            )
            .unwrap();
        capacitors.initialize_solution_dependent_from_dc(&[2.0, 0.5], 0.0);
        // The next interval integrates an input changing from 2 to 4. The
        // initial accepted input must not be zero or the last derivative probe.
        let value = capacitors
            .value_expression_mut(0)
            .unwrap()
            .evaluate(&[4.0, 0.5], 1.0);
        assert_close(value, 4.0);
    }

    #[test]
    fn absent_capacitor_expressions_do_not_require_a_representable_charge_rate() {
        let mut caps = Capacitors::new();
        let mut matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 7.0)]).unwrap();
        let mut rhs = [3.0];
        let coeff = CompanionCoefficients::backward_euler();
        let step = || SolutionDependentCompanionStep {
            time: Value::from_bits(1),
            dt: Value::from_bits(1),
            coeff: &coeff,
            num_nodes: 1,
        };
        for with_static_capacitor in [false, true] {
            if with_static_capacitor {
                caps.add("Cstatic".into(), 1, 0, 1e-12);
            }
            caps.stamp_solution_dependent_transient_companion(
                &mut matrix,
                &mut rhs,
                &[1.0],
                step(),
            )
            .unwrap();
            caps.stamp_solution_dependent_shooting_companion(
                &mut matrix,
                &mut rhs,
                &[1.0],
                step(),
                &mut [0.0],
                false,
            )
            .unwrap();
            assert_eq!(rhs, [3.0]);
            assert_eq!(matrix.values_mut(), &[7.0]);
        }
        caps.add_with_value_expression(
            "Cdynamic".into(),
            1,
            0,
            1e-12,
            SolutionDependentCapacitor::new("Cdynamic".into(), "1e-12").unwrap(),
        );
        assert!(
            caps.stamp_solution_dependent_shooting_companion(
                &mut matrix,
                &mut rhs,
                &[1.0],
                step(),
                &mut [0.0; 2],
                false,
            )
            .unwrap_err()
            .contains("invalid charge coefficient")
        );
        assert_eq!(rhs, [3.0]);
        assert_eq!(matrix.values_mut(), &[7.0]);
    }

    #[test]
    fn capacitor_periodic_origin_distinguishes_prescribed_and_differential_charge() {
        for differential in [false, true] {
            let law = if differential {
                "1+.2*cos(2*pi*1k*time)+0*V(out)"
            } else {
                "1+.2*cos(2*pi*1k*time)"
            };
            let mut expression = SolutionDependentCapacitor::new("C1".into(), law).unwrap();
            expression.bind_references(|_| Some(1), |_| None).unwrap();
            assert_eq!(expression.is_solution_dependent(), differential);
            let mut capacitors = Capacitors::default();
            capacitors.add_with_value_expression("C1".into(), 1, 0, 1e-12, expression);
            capacitors
                .initialize_solution_dependent_periodic_origin(
                    &[2.0],
                    1e-9,
                    &CompanionCoefficients::backward_euler(),
                )
                .unwrap();
            let state = capacitors.value_expression_states[0].as_ref().unwrap();
            assert_eq!(state.q_prev, if differential { 0.0 } else { 2.4e-12 });
            assert_eq!(state.q_prev_prev, state.q_prev);
            assert_eq!(state.charge_increment_prev, 0.0);
        }
    }

    #[test]
    fn prescribed_charge_survives_opposing_changes_of_capacitance_and_voltage() {
        let increment = |c0, v0, c1, v1| {
            SolutionDependentCapacitorState {
                c_prev: c0,
                ..Default::default()
            }
            .charge_increment(c1, v1, v0, false)
        };
        let tiny = 2.0_f64.powi(-60);
        assert_eq!(increment(tiny, 1.0, 1.0, 2.0 * tiny), tiny);
        let eps = Value::EPSILON;
        assert_eq!(increment(1.0, 1.0, 1.0 + eps, 1.0 - eps), -eps * eps);
        assert_close(increment(1e-300, 1e100, 1e300, 1e-300), 1.0);
        assert_eq!(increment(0.25, -1e308, 0.25, 1e308), 5e307);
    }

    #[test]
    fn a_finite_capacitance_and_control_derivative_survive_averaging() {
        let expression = SolutionDependentCapacitor::new("C1".into(), "1e308*(1+V(p))").unwrap();
        let mut caps = Capacitors::new();
        caps.add_with_value_expression("C1".into(), 1, 0, 1.0, expression);
        caps.bind_value_expression_references(|_| Some(1), |_| None)
            .unwrap();
        let solution = [0.0];
        caps.initialize_solution_dependent_from_dc(&solution, 0.0);
        let coeff = CompanionCoefficients::backward_euler();
        let mut matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        let mut rhs = [0.0];
        caps.stamp_solution_dependent_transient_companion(
            &mut matrix,
            &mut rhs,
            &solution,
            SolutionDependentCompanionStep {
                time: 2.0,
                dt: 2.0,
                coeff: &coeff,
                num_nodes: 1,
            },
        )
        .unwrap();
        assert_eq!(matrix.values_mut(), &[5e307]);
        assert_eq!(rhs, [0.0]);
        caps.update_solution_dependent_state_with_coefficients(&solution, 2.0, 2.0, &coeff, 1);
        let state = caps.value_expression_states[0].as_ref().unwrap();
        assert_eq!(state.charge_increment_prev, 0.0);
        assert_eq!(state.dqdx_prev, [(0, 0.0)]);
    }

    #[test]
    fn capacitor_step_jacobian_holds_history_and_certifies_physical_current() {
        for branch in [None, Some(1)] {
            for method in [
                IntegrationMethod::BackwardEuler,
                IntegrationMethod::Trapezoidal,
                IntegrationMethod::Gear2,
                IntegrationMethod::TrapGear,
            ] {
                let expression = SolutionDependentCapacitor::new(
                    "C1".into(),
                    "1+V(p)*V(p)+2*V(ctrl)+sdt(V(ctrl))",
                )
                .unwrap();
                let mut caps = Capacitors::new();
                caps.add_with_value_expression("C1".into(), 1, 0, 1.0, expression);
                caps.ic_branch_indices[0] = branch;
                caps.bind_value_expression_references(
                    |name| Some(if name.eq_ignore_ascii_case("p") { 1 } else { 2 }),
                    |_| None,
                )
                .unwrap();
                caps.v_prev[0] = 0.5;
                caps.i_prev[0] = 0.2;
                caps.initialize_solution_dependent_from_dc(&[0.5, 0.3, 0.0], 0.0);
                let history = caps.value_expression_states[0].as_mut().unwrap();
                // The new charge increment is smaller than an ulp here. An
                // arbitrary charge origin and its old trajectory derivatives
                // must not alter this timestep's current or Newton Jacobian.
                history.q_prev = 1e20;
                history.q_prev_prev = 1e20;
                history.charge_increment_prev = 0.03;
                history.dqdx_prev = vec![(0, 1e30), (1, -1e30)];
                let entries: Vec<_> = (0..3)
                    .flat_map(|row| (0..3).map(move |col| (row, col, 0.0)))
                    .collect();
                let mut matrix = StaticMatrix::from_triplets(3, 3, &entries).unwrap();
                let solution = [0.6, 0.4, 0.0];
                let coeff = CompanionCoefficients::for_method(method);
                let step = || SolutionDependentCompanionStep {
                    time: 0.2,
                    dt: 0.2,
                    coeff: &coeff,
                    num_nodes: 2,
                };
                let mut rhs = [0.0; 3];
                let mut currents = [0.0];
                caps.stamp_solution_dependent_shooting_companion(
                    &mut matrix,
                    &mut rhs,
                    &solution,
                    step(),
                    &mut currents,
                    false,
                )
                .unwrap();
                // Cprev=1.85, Cnew=2.23 (SDT=.07), dC/dctrl=2+.1.
                let rate = coeff.coeff_g / 0.2;
                let expected =
                    rate * 0.204 + coeff.coeff_v_n_minus_1 / 0.2 * 0.03 - coeff.coeff_i_n * 0.2;
                assert_close(currents[0], expected);
                let row = if branch.is_some() { 2 } else { 0 };
                let scale = if branch.is_some() {
                    1.0 / (rate * 2.23)
                } else {
                    1.0
                };
                for (col, derivative) in [(0, rate * 2.1), (1, rate * 0.105)] {
                    let entry = matrix.get_index(row, col).unwrap();
                    assert_close(matrix.values_mut()[entry.offset()], scale * derivative);
                }
                let expected_matrix = matrix.values_mut().to_vec();
                let expected_rhs = rhs;
                matrix.clear_values();
                rhs.fill(0.0);
                caps.stamp_solution_dependent_transient_companion(
                    &mut matrix,
                    &mut rhs,
                    &solution,
                    step(),
                )
                .unwrap();
                // Ordinary transient uses the same fixed-history step
                // derivative, even when old trajectory derivatives are huge.
                assert_eq!(matrix.values_mut(), expected_matrix);
                assert_eq!(rhs, expected_rhs);
                matrix.clear_values();
                rhs.fill(0.0);
                caps.stamp_solution_dependent_shooting_companion(
                    &mut matrix,
                    &mut rhs,
                    &solution,
                    step(),
                    &mut currents,
                    true,
                )
                .unwrap();
                assert_close(
                    rhs[row],
                    if branch.is_some() {
                        expected
                    } else {
                        -expected
                    },
                );
                for col in [0, 1] {
                    let entry = matrix.get_index(row, col).unwrap();
                    assert_eq!(matrix.values_mut()[entry.offset()], 0.0);
                }
                assert_eq!(
                    caps.value_expression_states[0].as_ref().unwrap().q_prev,
                    1e20
                );
                assert_eq!(caps.accepted_integrals().collect::<Vec<_>>(), [0.0]);
                let mut accepted = solution;
                accepted[2] = expected;
                caps.update_solution_dependent_state_with_coefficients(
                    &accepted, 0.2, 0.2, &coeff, 2,
                );
                let history = caps.value_expression_states[0].as_ref().unwrap();
                assert_eq!(history.q_prev, 1e20);
                assert_eq!(history.q_prev_prev, 1e20);
                assert_close(history.charge_increment_prev, 0.204);
                assert_close(caps.i_prev[0], expected);
                matrix.clear_values();
                rhs.fill(0.0);
                caps.stamp_solution_dependent_shooting_companion(
                    &mut matrix,
                    &mut rhs,
                    &[0.7, 0.5, 0.0],
                    SolutionDependentCompanionStep {
                        time: 0.4,
                        dt: 0.2,
                        coeff: &coeff,
                        num_nodes: 2,
                    },
                    &mut currents,
                    true,
                )
                .unwrap();
                // SDT=.16, Cnew=2.65; the retained preceding increment is .204
                // even though both absolute charge samples still equal 1e20.
                let next = rate * 0.244 + coeff.coeff_v_n_minus_1 / 0.2 * 0.204
                    - coeff.coeff_i_n * expected;
                assert_close(currents[0], next);
            }
        }
    }

    #[test]
    fn solution_dependent_value_expression_stays_aligned_with_capacitor_state() {
        let mut capacitors = Capacitors::new();
        capacitors.add("Cstatic".to_string(), 1, 0, 1.0e-12);
        let expression = SolutionDependentCapacitor::new("Cdynamic".to_string(), "V(ctrl)")
            .expect("solution-dependent capacitor expression parses");
        capacitors.add_with_value_expression("Cdynamic".to_string(), 2, 0, 2.0, expression);

        assert!(capacitors.value_expression(0).is_none());
        assert_eq!(
            capacitors
                .value_expression(1)
                .map(|expression| expression.name.as_str()),
            Some("Cdynamic")
        );

        capacitors
            .bind_value_expression_references(
                |name| (name.eq_ignore_ascii_case("ctrl")).then_some(1),
                |_| None,
            )
            .expect("capacitor expression references bind");
        assert_eq!(
            capacitors
                .value_expression_mut(1)
                .map(|expression| expression.evaluate(&[2.5], 0.0)),
            Some(2.5)
        );
        let linearization = capacitors
            .linearize_effective_capacitance(1, &[2.5], 0.0)
            .expect("dynamic capacitor linearization exists");
        assert_eq!(linearization.value, 5.0);
        assert_eq!(linearization.partials, vec![(0, 2.0)]);
    }
}
