//! Bias-dependent device state across the Newton and timestep loops.
//!
//! Two jobs. First, per-family capability queries (`has_*_devices`,
//! self-heating and event-driven presence) that let the engine skip work for
//! circuits that do not contain a given device class. Second, the state
//! lifecycle: snapshotting nonlinear device state so a rejected Newton
//! iteration or timestep can be rolled back, and committing it once a step is
//! accepted. Solver-controlled quantities such as GMIN continuation are
//! deliberately excluded from rollback.

use super::*;
use crate::device::{CurrentSwitch, StampError, SwitchNonlinearState, VoltageSwitch};
use crate::xspice::{SharedXspiceEventQueue, SharedXspiceEventValues};

/// Classify a behavioral source's stamping failure.
///
/// `B`-source expressions leave their domain at an overshooting iterate for
/// exactly the reason a Verilog-A module does — `ln(v(a)+0.1)` is a legal
/// expression with a legal operating point — so a non-finite value at a trial
/// point is a rejectable iterate, and every other failure is structural. The
/// error already names the source and the analysis coordinate it failed at.
fn behavioral_stamp_error(error: crate::device::BehavioralEvaluationError) -> StampError {
    match &error {
        crate::device::BehavioralEvaluationError::NonFinite { source_name, .. } => {
            StampError::nonfinite_trial(source_name.clone(), error.to_string())
        }
        crate::device::BehavioralEvaluationError::Stamp { .. } => {
            StampError::Structural(error.to_string())
        }
    }
}

/// Whether a generated evaluation failed because the module's arithmetic
/// left the reals at the point the solver offered: a property of that point,
/// which a Newton trial or a time step can step back from.
#[cfg(feature = "veriloga-builtins-base")]
pub(crate) fn generated_evaluation_is_nonfinite(
    error: &rspice_veriloga_runtime::GeneratedEvaluationError,
) -> bool {
    use rspice_veriloga_runtime::{
        GeneratedDdtCandidateError, GeneratedEvaluationError, GeneratedEventControlError,
        GeneratedIdtCandidateError, GeneratedIdtModCandidateError,
    };

    fn idt_is_nonfinite(error: &GeneratedIdtCandidateError) -> bool {
        matches!(
            error,
            GeneratedIdtCandidateError::NonFiniteInput { .. }
                | GeneratedIdtCandidateError::NonFiniteResult { .. }
        )
    }

    match error {
        // `checked_derivative_value` fails only for a non-finite operand or a
        // non-finite derivative.
        GeneratedEvaluationError::Derivative { .. } => true,
        GeneratedEvaluationError::Operator {
            iterate_dependent, ..
        } => *iterate_dependent,
        GeneratedEvaluationError::DdtCandidate { source, .. } => matches!(
            source,
            GeneratedDdtCandidateError::NonFiniteInput { .. }
                | GeneratedDdtCandidateError::NonFiniteResult
        ),
        GeneratedEvaluationError::IdtCandidate { source, .. } => idt_is_nonfinite(source),
        GeneratedEvaluationError::IdtModCandidate { source, .. } => match source {
            GeneratedIdtModCandidateError::Integral(source) => idt_is_nonfinite(source),
            GeneratedIdtModCandidateError::NonFiniteHistory => true,
            GeneratedIdtModCandidateError::Wrapping(_) => false,
        },
        GeneratedEvaluationError::EventControl { source, .. } => {
            matches!(source, GeneratedEventControlError::NonFiniteExpression)
        }
        // The stamper's own audit: the module's arithmetic left the reals at
        // the point the solver offered, exactly as `ln(V(p,n)+0.1)` does on
        // the runtime route.
        GeneratedEvaluationError::NonFiniteContribution { .. } => true,
        // The producer already split this: only a non-finite operand is a
        // property of the iterate. See `IntegerRuntimeError::is_non_finite_operand`.
        GeneratedEvaluationError::Integer { non_finite, .. }
        | GeneratedEvaluationError::ArrayIndex { non_finite, .. } => *non_finite,
        _ => false,
    }
}

/// Classify a generated/builtin Verilog-A device's evaluation failure.
///
/// The generated runtime raises typed non-finite refusals from its analog
/// operators (`ddt`, `idt`, `idtmod`, event control) and from `ddx`; each of
/// those is a property of the point the solver handed the device. A missing
/// simulator parameter, an initialization slot, a loop ceiling or an unwrapped
/// `idtmod` bound is not, and stays structural.
#[cfg(feature = "veriloga-builtins-base")]
fn generated_veriloga_stamp_error(
    error: rspice_veriloga_runtime::GeneratedVerilogAEvaluationError,
) -> StampError {
    let rejectable = generated_evaluation_is_nonfinite(&error.source);
    if rejectable {
        StampError::nonfinite_trial(
            error.instance_name.clone(),
            format!("{error} at a trial iterate"),
        )
    } else {
        StampError::Structural(error.to_string())
    }
}

/// A circuit's mutable nonlinear evaluation state, boxed: the transient
/// driver takes and hands one on at every attempted step and merit
/// checkpoint, and held inline each of those places gave its stack frame a
/// copy a kilobyte and a half long.
#[derive(Debug, Clone)]
pub(crate) struct NonlinearDeviceStateSnapshot(Box<NonlinearDeviceStateImage>);

#[derive(Debug, Clone)]
struct NonlinearDeviceStateImage {
    // Fixed-value reactive devices are immutable during Newton/residual
    // probes.  Keeping them out of the rollback image avoids copying their
    // topology and accepted history once per attempted timestep.  The full
    // containers remain necessary for solution-dependent capacitances and
    // nonlinear magnetic devices because their evaluators/linearizations are
    // mutated while a trial point is assembled.
    capacitors: Option<Capacitors>,
    inductors: Option<Inductors>,
    jiles_atherton_inductors: Vec<JilesAthertonBinding>,
    xyce_core_groups: Vec<XyceCoreGroupBinding>,
    diodes: Vec<crate::device::semiconductor::DiodeNonlinearState>,
    bjts: Vec<crate::device::semiconductor::BjtNonlinearState>,
    mosfets: Vec<crate::device::mosfet::MosfetNonlinearState>,
    b3soi: B3SoiDds,
    b3soi_fd: B3SoiFds,
    b3soi_pd: B3SoiPds,
    bsim3v3: Bsim3v3s,
    bsim4v8: Bsim4v8s,
    vdmoses: Vdmoses,
    jfets: Vec<crate::device::Jfet>,
    xyce_memristors: Vec<XyceMemristorBinding>,
    xyce_memristor_operating_point_mode: bool,
    vswitches: Vec<crate::device::VoltageSwitch>,
    iswitches: Vec<crate::device::CurrentSwitch>,
    generic_switches: Vec<crate::device::GenericSwitch>,
    behavioral_sources: BehavioralSources,
    // Shared with the circuit until something writes through it. Capture is a
    // reference-count bump per instance; the copy is deferred to whatever the
    // step attempt actually touches. See `SharedXspiceInstance`.
    //
    // `None` is an instance the image does not hold: a transient trial image
    // of a circuit whose code models are evaluated only by Newton probes
    // leaves out the instances whose probes run on the live instance, since
    // nothing such a probe writes outlives the next evaluation. See
    // `CircuitData::transient_trial_images_hold_live_probes`.
    xspice_instances: super::external_models::XspiceInstanceImage,
    // The event world, on the same terms: capture is two reference-count
    // bumps, and the copy is deferred to the first event the attempt drains
    // or schedules. D5 clause 1 asks that a rejected step roll the event
    // world back completely, and it still does — `Arc::make_mut` copies
    // before any write a snapshot could otherwise observe. See
    // `SharedXspiceEventValues` and `SharedXspiceEventQueue`.
    xspice_event_values: SharedXspiceEventValues,
    xspice_event_queue: SharedXspiceEventQueue,
    // Where the rate-limited outputs of the code models stood in the Newton
    // solve. A line search goes back to it before each point it tries.
    xspice_rate_limits: crate::xspice::RateLimitRecords,
    #[cfg(feature = "veriloga")]
    veriloga_devices: crate::device::veriloga::VerilogADevices,
    #[cfg(feature = "veriloga-builtins-base")]
    generated_veriloga_devices: crate::device::veriloga_builtins::BuiltinVerilogADevicesRollback,
}

/// Accepted native diode/BJT/JFET state plus any runtime families that deliberately
/// block resume. Capture is infallible so checkpoint producers can persist a
/// diagnostic image even when a circuit contains an unsupported VBIC runtime;
/// validation/restore fail closed on a non-empty blocker list.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct AcceptedNativeNonlinearCheckpointStates {
    pub(crate) jfets: Vec<crate::device::mosfet::AcceptedJfetNonlinearCheckpoint>,
    pub(crate) diodes: Vec<crate::device::semiconductor::AcceptedDiodeNonlinearCheckpoint>,
    pub(crate) bjts: Vec<crate::device::semiconductor::AcceptedBjtNonlinearCheckpoint>,
    pub(crate) resume_blockers: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NonlinearStampMode {
    LimitedNewton,
    StaticProbe,
    StaticDaeProbe,
}

/// The nonlinear family a transient load over an ordinary RC network holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrdinaryRcLoadFamily {
    Bsim4,
    Diode,
    DiodeAndClassicMos,
    GummelPoon,
    GeneratedVeriloga,
}
impl CircuitData {
    pub(crate) fn initialize_xyce_team_resistance_noise(
        &mut self,
        accepted_time: Value,
    ) -> Result<(), String> {
        for binding in &mut self.xyce_memristors {
            if let Some(noise) = binding.resistance_noise.as_mut() {
                noise
                    .initialize_accepted_boundary(accepted_time)
                    .map_err(|error| {
                        format!(
                            "TEAM memristor '{}' resistance-noise initialization failed: {error}",
                            binding.name
                        )
                    })?;
            }
        }
        Ok(())
    }

    pub(crate) fn prepare_xyce_team_resistance_noise_trial(
        &mut self,
        trial_time: Value,
    ) -> Result<(), String> {
        for binding in &mut self.xyce_memristors {
            if let Some(noise) = binding.resistance_noise.as_mut() {
                noise.prepare_trial(trial_time).map_err(|error| {
                    format!(
                        "TEAM memristor '{}' resistance-noise trial failed: {error}",
                        binding.name
                    )
                })?;
            }
        }
        Ok(())
    }

    pub(crate) fn capture_xyce_team_resistance_noise_checkpoints(
        &self,
    ) -> Vec<crate::device::XyceTeamResistanceNoiseCheckpoint> {
        self.xyce_memristors
            .iter()
            .filter_map(|binding| {
                binding
                    .resistance_noise
                    .as_ref()
                    .filter(|noise| noise.enabled())
                    .map(|noise| noise.checkpoint(&binding.name))
            })
            .collect()
    }

    pub(crate) fn validate_xyce_team_resistance_noise_checkpoints(
        &self,
        checkpoints: &[crate::device::XyceTeamResistanceNoiseCheckpoint],
        accepted_time: Value,
    ) -> Result<(), String> {
        let targets = self
            .xyce_memristors
            .iter()
            .filter_map(|binding| {
                binding
                    .resistance_noise
                    .as_ref()
                    .filter(|noise| noise.enabled())
                    .map(|noise| (binding, noise))
            })
            .collect::<Vec<_>>();
        if checkpoints.len() != targets.len() {
            return Err(format!(
                "TEAM resistance-noise checkpoint count {} does not match target count {}",
                checkpoints.len(),
                targets.len()
            ));
        }
        for ((binding, noise), checkpoint) in targets.into_iter().zip(checkpoints) {
            noise.validate_checkpoint(&binding.name, checkpoint, accepted_time)?;
        }
        Ok(())
    }

    pub(crate) fn restore_xyce_team_resistance_noise_checkpoints(
        &mut self,
        checkpoints: &[crate::device::XyceTeamResistanceNoiseCheckpoint],
        accepted_time: Value,
    ) -> Result<(), String> {
        self.validate_xyce_team_resistance_noise_checkpoints(checkpoints, accepted_time)?;
        let mut checkpoints = checkpoints.iter();
        for binding in &mut self.xyce_memristors {
            if let Some(noise) = binding
                .resistance_noise
                .as_mut()
                .filter(|noise| noise.enabled())
            {
                let checkpoint = checkpoints
                    .next()
                    .expect("checkpoint count was validated before TEAM state injection");
                noise.restore_checkpoint(&binding.name, checkpoint, accepted_time)?;
            }
        }
        Ok(())
    }

    /// Capture every supported accepted native nonlinear runtime without
    /// changing the infallible checkpoint-capture contract. Unsupported or
    /// invalid device state is represented by an explicit, named blocker.
    pub(crate) fn capture_accepted_native_nonlinear_checkpoint_states(
        &self,
    ) -> AcceptedNativeNonlinearCheckpointStates {
        let mut captured = AcceptedNativeNonlinearCheckpointStates {
            jfets: Vec::with_capacity(self.jfets.len()),
            diodes: Vec::with_capacity(self.diodes.devices.len()),
            bjts: Vec::with_capacity(self.bjts.devices.len()),
            resume_blockers: Vec::new(),
        };
        for diode in &self.diodes.devices {
            match diode.accepted_nonlinear_checkpoint() {
                Ok(state) => captured.diodes.push(state),
                Err(blocker) => captured.resume_blockers.push(blocker),
            }
        }
        for jfet in &self.jfets {
            match jfet.accepted_nonlinear_checkpoint() {
                Ok(state) => captured.jfets.push(state),
                Err(blocker) => captured.resume_blockers.push(blocker),
            }
        }
        for bjt in &self.bjts.devices {
            match bjt.accepted_nonlinear_checkpoint() {
                Ok(state) => captured.bjts.push(state),
                Err(blocker) => captured.resume_blockers.push(blocker),
            }
        }
        captured
    }

    /// Validate all names, runtime tags, fixed payload shapes and finite values
    /// before any live device is mutated.
    pub(crate) fn validate_accepted_native_nonlinear_checkpoint_states(
        &self,
        captured: &AcceptedNativeNonlinearCheckpointStates,
    ) -> Result<(), String> {
        if !captured.resume_blockers.is_empty() {
            return Err(format!(
                "transient checkpoint does not contain restorable native nonlinear state: {}",
                captured.resume_blockers.join("; ")
            ));
        }
        if captured.diodes.len() != self.diodes.devices.len() {
            return Err(format!(
                "checkpoint diode accepted nonlinear state shape mismatch: captured {}, circuit has {}",
                captured.diodes.len(),
                self.diodes.devices.len()
            ));
        }
        if captured.jfets.len() != self.jfets.len() {
            return Err(format!(
                "checkpoint JFET accepted nonlinear state shape mismatch: captured {}, circuit has {}",
                captured.jfets.len(),
                self.jfets.len()
            ));
        }
        for (jfet, state) in self.jfets.iter().zip(&captured.jfets) {
            jfet.validate_accepted_nonlinear_checkpoint(state)?;
        }
        if captured.bjts.len() != self.bjts.devices.len() {
            return Err(format!(
                "checkpoint BJT accepted nonlinear state shape mismatch: captured {}, circuit has {}",
                captured.bjts.len(),
                self.bjts.devices.len()
            ));
        }
        for (index, (diode, state)) in self.diodes.devices.iter().zip(&captured.diodes).enumerate()
        {
            diode
                .validate_accepted_nonlinear_checkpoint(state)
                .map_err(|error| format!("checkpoint diode instance {index}: {error}"))?;
        }
        for (index, (bjt, state)) in self.bjts.devices.iter().zip(&captured.bjts).enumerate() {
            bjt.validate_accepted_nonlinear_checkpoint(state)
                .map_err(|error| format!("checkpoint BJT instance {index}: {error}"))?;
        }
        Ok(())
    }

    /// Restore compact accepted state into the current elaboration. Validation
    /// is deliberately completed for every device before the first write.
    pub(crate) fn restore_accepted_native_nonlinear_checkpoint_states(
        &mut self,
        captured: &AcceptedNativeNonlinearCheckpointStates,
    ) -> Result<(), String> {
        self.validate_accepted_native_nonlinear_checkpoint_states(captured)?;
        for (jfet, state) in self.jfets.iter_mut().zip(&captured.jfets) {
            jfet.restore_accepted_nonlinear_checkpoint(state)?;
        }
        for (diode, state) in self.diodes.devices.iter_mut().zip(&captured.diodes) {
            diode.restore_accepted_nonlinear_checkpoint(state)?;
        }
        for (bjt, state) in self.bjts.devices.iter_mut().zip(&captured.bjts) {
            bjt.restore_accepted_nonlinear_checkpoint(state)?;
        }
        Ok(())
    }

    /// Whether transient nonlinear trial state consists solely of classic
    /// MOS devices. Their physical residual stamp and charge companions are
    /// pure functions of the candidate solution, so a proof restamp can
    /// reuse the candidate update instead of evaluating the family twice.
    /// Legacy BSIM's coupled charge matrix uses the general assembly path;
    /// these caches represent only reciprocal gate branches.
    pub(crate) fn has_classic_mos_only_transient_nonlinearity(&self) -> bool {
        #[cfg(feature = "veriloga-builtins-base")]
        let has_generated_veriloga = self.has_generated_veriloga_devices();
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let has_generated_veriloga = false;
        #[cfg(feature = "veriloga")]
        let has_dynamic_veriloga = self.has_veriloga_devices() || self.has_mixed_signal_hosts();
        #[cfg(not(feature = "veriloga"))]
        let has_dynamic_veriloga = false;

        !self.mosfets.is_empty()
            && self
                .mosfets
                .devices
                .iter()
                .all(|mos| !mos.uses_legacy_bsim())
            && !self.capacitors.has_solution_dependent_values()
            && self.diodes.is_empty()
            && self.bjts.is_empty()
            && self.b3soi.is_empty()
            && self.b3soi_fd.is_empty()
            && self.b3soi_pd.is_empty()
            && self.bsim3v3.is_empty()
            && self.bsim4v8.is_empty()
            && self.vdmoses.is_empty()
            && self.jfets.is_empty()
            && self.xyce_memristors.is_empty()
            && self.vswitches.is_empty()
            && self.iswitches.is_empty()
            && self.generic_switches.is_empty()
            && self.jiles_atherton_inductors.is_empty()
            && self.xyce_core_groups.is_empty()
            && self.behavioral_sources.is_empty()
            && !self.has_xspice_devices()
            && !has_generated_veriloga
            && !has_dynamic_veriloga
    }

    /// Whether the transient residual proof's stamp at a candidate is the
    /// stamp the next Newton iteration builds there. The families the proof
    /// and Newton stamp alike are the JFET-family devices and behavioral
    /// sources; every other nonlinear family stamps a physical, unlimited
    /// linearization into the proof or carries state its own stamp advances.
    pub(crate) fn transient_proof_stamp_is_newton_stamp(&self) -> bool {
        #[cfg(feature = "veriloga-builtins-base")]
        let has_generated_veriloga = self.has_generated_veriloga_devices();
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let has_generated_veriloga = false;
        #[cfg(feature = "veriloga")]
        let has_dynamic_veriloga = self.has_veriloga_devices() || self.has_mixed_signal_hosts();
        #[cfg(not(feature = "veriloga"))]
        let has_dynamic_veriloga = false;

        (!self.jfets.is_empty() || !self.behavioral_sources.is_empty())
            && !self.capacitors.has_solution_dependent_values()
            && self.mosfets.is_empty()
            && self.diodes.is_empty()
            && self.bjts.is_empty()
            && self.b3soi.is_empty()
            && self.b3soi_fd.is_empty()
            && self.b3soi_pd.is_empty()
            && self.bsim3v3.is_empty()
            && self.bsim4v8.is_empty()
            && self.vdmoses.is_empty()
            && self.xyce_memristors.is_empty()
            && self.vswitches.is_empty()
            && self.iswitches.is_empty()
            && self.generic_switches.is_empty()
            && self.jiles_atherton_inductors.is_empty()
            && self.xyce_core_groups.is_empty()
            && !self.has_xspice_devices()
            && !has_generated_veriloga
            && !has_dynamic_veriloga
    }

    /// Whether the transient's nonlinear devices are all classic MOS
    /// transistors, over an ordinary RC network. A second Newton load at a
    /// candidate then assembles exactly the first.
    ///
    /// The capability is intentionally fail-closed around every stateful
    /// linear companion other than an ordinary capacitor: some refresh trial
    /// state from the candidate or carry analysis-specific stamping rules.
    pub(crate) fn has_repeatable_classic_mos_transient_load(&self) -> bool {
        self.has_classic_mos_only_transient_nonlinearity()
            && self.resistors.thermal.iter().all(Option::is_none)
            && self.inductors.is_empty()
            && self.tlines.is_empty()
            && self.coupled_tlines.is_empty()
            && self.nports.is_empty()
            && self.couplings.is_empty()
            && self.coupled_inductor_pairs.is_empty()
            && self.multi_winding_transformers.is_empty()
    }

    /// Whether the transient's nonlinear devices are all diodes, over an
    /// ordinary RC network. A diode's load stamps the state its last update
    /// left, junction limiting included, so a second Newton load at a
    /// candidate assembles exactly the first.
    ///
    /// The capability is intentionally fail-closed around every other
    /// nonlinear, behavioral, event-driven, or stateful linear family.
    pub(crate) fn has_repeatable_diode_transient_load(&self) -> bool {
        !self.diodes.is_empty() && self.only_family_on_ordinary_rc(OrdinaryRcLoadFamily::Diode)
    }

    /// Whether the transient's nonlinear devices are all generated Verilog-A
    /// instances whose Newton load repeats at a candidate, over the same
    /// ordinary RC network as [`Self::has_repeatable_diode_transient_load`].
    /// A second Newton load at a candidate then assembles exactly the first.
    ///
    /// Like that capability, this fails closed around every other nonlinear,
    /// behavioral, event-driven, or stateful linear family.
    pub(crate) fn has_repeatable_generated_veriloga_transient_load(&self) -> bool {
        #[cfg(feature = "veriloga-builtins-base")]
        let generated_loads_repeat = self.has_generated_veriloga_devices()
            && self.generated_veriloga_devices.newton_loads_repeat();
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let generated_loads_repeat = false;

        generated_loads_repeat
            && self.only_family_on_ordinary_rc(OrdinaryRcLoadFamily::GeneratedVeriloga)
    }

    /// Whether the transient's nonlinear devices are all promoted
    /// Gummel-Poon BJTs, over the same ordinary RC network as
    /// [`Self::has_repeatable_diode_transient_load`]. A promoted device's load
    /// stamps the state its last update left, junction limiting included,
    /// so a second Newton load at a candidate assembles exactly the first.
    pub(crate) fn has_repeatable_gummel_poon_transient_load(&self) -> bool {
        !self.bjts.is_empty()
            && self
                .bjts
                .devices
                .iter()
                .all(|bjt| bjt.uses_legacy_gummel_poon() && bjt.mna_promoted())
            && self.only_family_on_ordinary_rc(OrdinaryRcLoadFamily::GummelPoon)
    }

    /// A single-family MOS network with no drive except independent voltages.
    pub(crate) fn has_bsim4_only_rc_load(&self) -> bool {
        !self.bsim4v8.is_empty()
            && self.only_family_on_ordinary_rc(OrdinaryRcLoadFamily::Bsim4)
            && self.current_sources.is_empty()
            && self.resistor_branches.is_empty()
            && self.vcvs.is_empty()
            && self.vccs.is_empty()
            && self.cccs.is_empty()
            && self.ccvs.is_empty()
            && !self.has_global_shunt()
            && self.capacitors.ic.iter().all(Option::is_none)
            && self.resistors.conductances.iter().all(|&g| g > 0.0)
    }

    /// Whether the residual of the transient is the sum of the currents of
    /// resistors, capacitors, sources and any diodes, classic MOS transistors,
    /// Gummel-Poon transistors that carry what their junctions do, VDMOS and
    /// junction field-effect transistors of ordinary cards, and switches
    /// between two resistances, and of the voltages of linear windings: the
    /// ordinary RC network of [`Self::has_repeatable_diode_transient_load`]
    /// with every capacitor carrying its own charge current, and any inductors,
    /// coupled in pairs or not. A behavioral source is one of the sources where
    /// it is a compiled function of the unknowns and the time alone.
    pub(crate) fn has_network_transient_load(&self) -> bool {
        let inductors = &self.inductors;
        self.only_family_on_linear_network(OrdinaryRcLoadFamily::DiodeAndClassicMos)
            && inductors.prescribed.is_none()
            && inductors.branch_indices.iter().all(|&ordinal| ordinal > 0)
            && self.coupled_windings().count() == self.coupled_inductor_pairs.len()
            && self.capacitors.prescribed.is_none()
            && (self.capacitors.ic_branch_indices.iter()).all(Option::is_none)
    }

    /// Whether the transient's nonlinear devices are all BSIM4 transistors,
    /// over the same ordinary RC network as
    /// [`Self::has_repeatable_diode_transient_load`] with every capacitor
    /// carrying its own charge current. The residual of such a circuit is the
    /// sum of its devices' own currents.
    pub(crate) fn has_bsim4_transient_load(&self) -> bool {
        !self.bsim4v8.is_empty()
            && self.only_family_on_ordinary_rc(OrdinaryRcLoadFamily::Bsim4)
            && self.capacitors.prescribed.is_none()
            && (self.capacitors.ic_branch_indices.iter()).all(Option::is_none)
    }

    /// Whether `family` is the only nonlinear family present and the linear
    /// network is ordinary RC: no solution-dependent capacitor, thermal
    /// resistor, inductor, line, coupling, behavioral source, XSPICE or
    /// dynamic Verilog-A participant. It fails closed around every family
    /// it does not name. The load of diodes and classic MOS transistors also
    /// serves the behavioral sources that hold no state.
    fn only_family_on_ordinary_rc(&self, family: OrdinaryRcLoadFamily) -> bool {
        self.inductors.is_empty()
            && self.couplings.is_empty()
            && self.coupled_inductor_pairs.is_empty()
            && self.only_family_on_linear_network(family)
    }

    /// [`Self::only_family_on_ordinary_rc`] with linear inductors allowed,
    /// also where they are coupled in pairs.
    fn only_family_on_linear_network(&self, family: OrdinaryRcLoadFamily) -> bool {
        #[cfg(feature = "veriloga-builtins-base")]
        let has_generated_veriloga = self.has_generated_veriloga_devices();
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let has_generated_veriloga = false;
        #[cfg(feature = "veriloga")]
        let has_dynamic_veriloga = self.has_veriloga_devices() || self.has_mixed_signal_hosts();
        #[cfg(not(feature = "veriloga"))]
        let has_dynamic_veriloga = false;

        let diodes = matches!(
            family,
            OrdinaryRcLoadFamily::Diode | OrdinaryRcLoadFamily::DiodeAndClassicMos
        );
        // Legacy BSIM's coupled charges are not branches between terminals.
        let classic_mos = family == OrdinaryRcLoadFamily::DiodeAndClassicMos
            && !(self.mosfets.devices.iter()).any(crate::device::Mosfet::uses_legacy_bsim);
        let switched_resistors = family == OrdinaryRcLoadFamily::DiodeAndClassicMos
            && self
                .vswitches
                .iter()
                .all(VoltageSwitch::is_switched_resistor)
            && self
                .iswitches
                .iter()
                .all(CurrentSwitch::is_switched_resistor);
        // Installing a JIT kernel must not change the residual summation
        // or Newton stopping rule for the same stateless source.
        let behavioral = family == OrdinaryRcLoadFamily::DiodeAndClassicMos
            && self.behavioral_sources.are_memoryless();

        let bipolar = family == OrdinaryRcLoadFamily::GummelPoon
            || family == OrdinaryRcLoadFamily::DiodeAndClassicMos
                && (self.bjts.devices.iter()).all(|bjt| bjt.gummel_poon_card().is_some());
        let vdmos = family == OrdinaryRcLoadFamily::DiodeAndClassicMos
            && (self.vdmoses.devices.iter()).all(|vdmos| vdmos.load_card().is_some());
        let jfet = family == OrdinaryRcLoadFamily::DiodeAndClassicMos
            && (self.jfets.iter()).all(|jfet| jfet.load_card().is_some());

        (diodes || self.diodes.is_empty())
            && (bipolar || self.bjts.is_empty())
            && (family == OrdinaryRcLoadFamily::GeneratedVeriloga || !has_generated_veriloga)
            && !self.capacitors.has_solution_dependent_values()
            && (classic_mos || self.mosfets.is_empty())
            && self.b3soi.is_empty()
            && self.b3soi_fd.is_empty()
            && self.b3soi_pd.is_empty()
            && self.bsim3v3.is_empty()
            && (family == OrdinaryRcLoadFamily::Bsim4 || self.bsim4v8.is_empty())
            && (vdmos || self.vdmoses.is_empty())
            && (jfet || self.jfets.is_empty())
            && self.xyce_memristors.is_empty()
            && (switched_resistors || (self.vswitches.is_empty() && self.iswitches.is_empty()))
            && self.generic_switches.is_empty()
            && self.jiles_atherton_inductors.is_empty()
            && self.xyce_core_groups.is_empty()
            && (behavioral || self.behavioral_sources.is_empty())
            && self.resistors.thermal.iter().all(Option::is_none)
            && self.tlines.is_empty()
            && self.coupled_tlines.is_empty()
            && self.nports.is_empty()
            && self.multi_winding_transformers.is_empty()
            && !self.has_xspice_devices()
            && !has_dynamic_veriloga
    }

    fn has_native_nonlinear_devices(&self) -> bool {
        self.capacitors.has_solution_dependent_values()
            || !self.diodes.is_empty()
            || !self.bjts.is_empty()
            || !self.mosfets.is_empty()
            || !self.b3soi.is_empty()
            || !self.b3soi_fd.is_empty()
            || !self.b3soi_pd.is_empty()
            || !self.bsim3v3.is_empty()
            || !self.bsim4v8.is_empty()
            || !self.vdmoses.is_empty()
            || !self.jfets.is_empty()
            || !self.xyce_memristors.is_empty()
            || !self.vswitches.is_empty()
            || !self.iswitches.is_empty()
            || !self.generic_switches.is_empty()
            || self
                .jiles_atherton_inductors
                .iter()
                .any(|binding| binding.device.is_xyce_core())
            || self
                .xyce_core_groups
                .iter()
                .any(|binding| binding.device.is_xyce_core())
            || self.behavioral_sources.has_solution_dependent_sources()
    }

    fn has_non_xspice_nonlinear_devices(&self) -> bool {
        self.has_native_nonlinear_devices() || self.has_any_veriloga_devices()
    }

    /// Whether the native storage interpolation bound can also cover this
    /// circuit's analog loads. A Verilog-A `ddt` charge has the same
    /// charge and companion history as a native capacitor. Other operators,
    /// junction limiting and mixed feedback have their own timestep controls.
    pub(crate) fn supports_native_storage_interpolation(&self) -> bool {
        if self.has_native_nonlinear_devices() || self.has_xyce_core_inductors() {
            return false;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if self.has_generated_veriloga_devices() {
            return false;
        }
        #[cfg(feature = "veriloga")]
        if self.mixed_module_drives_analog_load
            || self
                .mixed_signal_hosts
                .iter()
                .any(crate::xspice::verilog::MixedSignalHost::meets_analog_solution)
            || self.veriloga_devices.iter().any(|device| {
                device.limits_newton_steps()
                    || match device.analog_operator_inventory().as_slice() {
                        [] => false,
                        ["ddt"] => {
                            device.num_terminals() != 2
                                || device.num_internal_nodes() != 0
                                || device.num_branch_unknowns() != 0
                        }
                        _ => true,
                    }
            })
        {
            return false;
        }
        true
    }

    /// Whether a transient segment takes every charge the circuit stores
    /// from its starting solution. Capacitors', inductors' and their
    /// couplings' histories are written from it, and so is every native
    /// semiconductor's: a run's start evaluates each junction, diffusion and
    /// gate charge at the solution it starts from, as a fresh run does, so a
    /// segment from a shooting iterate integrates the iterate's charges and
    /// none carried over from the image the iterate was written into. A code
    /// model that keeps no state and whose partials are the exact derivatives
    /// of its outputs (an OTA's or a varistor's, which put their capacitance
    /// on ordinary capacitors) stores nothing at all, and its stamp at each
    /// point is the derivative of what the step integrates. A code model whose
    /// state event shooting carries, and whose every move the period map's
    /// recurrence states, is the recurrence's to carry. Any other device whose
    /// state is a coordinate of its own or that the start leaves as the image
    /// held it does not: a code model's integrator and event state, a core's
    /// magnetization, a memristor's internal state, a thermal resistor's
    /// temperature, and the B3SOI FD/PD models, which keep their charges and
    /// limiter state inside the device. Runtime Verilog-A instances, whose
    /// integrators are coordinates of their own, are left to the caller.
    pub(crate) fn segment_takes_every_other_charge_from_its_start(&self) -> bool {
        let semiconductors = self.b3soi_fd.is_empty()
            && self.b3soi_pd.is_empty()
            && self.resistors.thermal.iter().all(Option::is_none);
        let models = self.xyce_memristors.is_empty()
            && self.jiles_atherton_inductors.is_empty()
            && self.xyce_core_groups.is_empty()
            && self.xspice_instances.iter().all(|instance| {
                instance.is_differentiable_memoryless() || instance.event_sources_are_complete()
            });
        #[cfg(feature = "veriloga-builtins-base")]
        let models = models && !self.has_generated_veriloga_devices();
        #[cfg(feature = "veriloga")]
        let models = models && !self.has_mixed_signal_hosts();
        semiconductors && models
    }

    /// Whether native shooting's period start takes every charge a native
    /// device stores from the solution it starts from. A junction diode's is:
    /// the start resets each junction's bias and charge from that solution
    /// and restarts its integration. Every other semiconductor family, a
    /// core's magnetization, a memristor's state and an XSPICE model's keep
    /// histories the start is not shown to re-take. Switches and behavioral
    /// sources keep none; Verilog-A models are left to the caller.
    pub(crate) fn shooting_takes_every_native_charge_from_its_start(&self) -> bool {
        let semiconductors = self.bjts.is_empty()
            && self.mosfets.is_empty()
            && self.b3soi.is_empty()
            && self.b3soi_fd.is_empty()
            && self.b3soi_pd.is_empty()
            && self.bsim3v3.is_empty()
            && self.bsim4v8.is_empty()
            && self.vdmoses.is_empty()
            && self.jfets.is_empty();
        let models = self.xyce_memristors.is_empty()
            && self.jiles_atherton_inductors.is_empty()
            && self.xyce_core_groups.is_empty()
            && !self.has_xspice_devices();
        semiconductors && models
    }

    pub(crate) fn can_use_zero_bias_for_explicit_xspice_ac(&self) -> bool {
        !self.xspice_instances.is_empty()
            && !self.has_non_xspice_nonlinear_devices()
            && self
                .xspice_instances
                .iter()
                .all(|instance| matches!(instance.model_name(), "tline" | "cpline"))
    }

    /// Check if circuit has any nonlinear devices requiring Newton-Raphson
    pub fn has_nonlinear_devices(&self) -> bool {
        self.has_non_xspice_nonlinear_devices() || self.has_xspice_devices()
    }

    /// Whether all nonlinear-looking transient participants are XSPICE models
    /// whose stamps are affine in the current solution and stateless across
    /// trial iterations.
    pub(crate) fn has_only_memoryless_linear_xspice_nonlinearity(&self) -> bool {
        !self.xspice_instances.is_empty()
            && !self.has_non_xspice_nonlinear_devices()
            && self
                .xspice_instances
                .iter()
                .all(|instance| instance.has_memoryless_linear_transient_stamp())
    }

    /// Check if circuit has any BSIM3SOI device (DD, FD, or PD variant).
    ///
    /// The three variants share one transient charge-history pipeline
    /// (companion stamping, history commit, and charge LTE), indexed DD
    /// devices first, then FD, then PD.
    #[inline]
    pub fn has_b3soi_devices(&self) -> bool {
        !self.b3soi.is_empty() || !self.b3soi_fd.is_empty() || !self.b3soi_pd.is_empty()
    }

    /// Select whether native BSIMSOI devices are being stamped for an
    /// operating-point solve. Xyce-style instance IC branch constraints are
    /// active only in this mode; real transient timesteps keep the internal IC
    /// branch unknowns isolated with identity rows.
    pub(crate) fn set_b3soi_operating_point_mode(&mut self, operating_point: bool) {
        for dev in &self.b3soi.devices {
            dev.set_dc_mode(operating_point);
        }
        for dev in &self.b3soi_fd.devices {
            dev.set_dc_mode(operating_point);
        }
        for dev in &self.b3soi_pd.devices {
            dev.set_dc_mode(operating_point);
        }
    }

    /// Select the family-specific operating-point state equation. This is
    /// disabled for real transient steps, where the private Q(x) companion
    /// supplies the dynamic row.
    pub(crate) fn set_xyce_memristor_operating_point_mode(&mut self, operating_point: bool) {
        self.xyce_memristor_operating_point_mode = operating_point;
    }

    pub(crate) fn reset_b3soi_operating_point_history(&mut self) {
        for dev in &mut self.b3soi.devices {
            dev.reset_operating_point_history();
        }
        for dev in &mut self.b3soi_fd.devices {
            dev.reset_operating_point_history();
        }
        for dev in &mut self.b3soi_pd.devices {
            dev.reset_operating_point_history();
        }
    }

    pub(crate) fn reset_legacy_bjt_operating_point_history(&mut self) {
        for dev in &mut self.bjts.devices {
            dev.reset_legacy_operating_point_history();
        }
    }

    /// Reopen every semiconductor on its MODEINITJCT load, as ngspice opens
    /// each operating-point aid
    /// ([`crate::device::NonlinearDevice::reopen_operating_point`]).
    pub(crate) fn reopen_operating_point(&mut self) {
        fn reopen<D: crate::device::NonlinearDevice>(devices: &mut [D]) {
            devices.iter_mut().for_each(D::reopen_operating_point);
        }
        reopen(&mut self.diodes.devices);
        reopen(&mut self.bjts.devices);
        reopen(&mut self.mosfets.devices);
        reopen(&mut self.b3soi.devices);
        reopen(&mut self.b3soi_fd.devices);
        reopen(&mut self.b3soi_pd.devices);
        reopen(&mut self.bsim3v3.devices);
        reopen(&mut self.bsim4v8.devices);
        reopen(&mut self.vdmoses.devices);
        reopen(&mut self.jfets);
    }

    pub(crate) fn seed_b3soi_self_heating_temperature_guess(&self, solution: &mut [Value]) {
        for dev in &self.b3soi.devices {
            dev.seed_self_heating_temperature_from_power(solution);
        }
        for dev in &self.b3soi_fd.devices {
            dev.seed_self_heating_temperature_from_power(solution);
        }
        for dev in &self.b3soi_pd.devices {
            dev.seed_self_heating_temperature_from_power(solution);
        }
    }

    pub(crate) fn zero_b3soi_self_heating_temperature_guess(&self, solution: &mut [Value]) {
        for node in self
            .b3soi
            .devices
            .iter()
            .filter(|dev| dev.has_self_heating_node())
            .map(|dev| dev.node_temp)
            .chain(
                self.b3soi_fd
                    .devices
                    .iter()
                    .filter(|dev| dev.has_self_heating_node())
                    .map(|dev| dev.node_temp),
            )
            .chain(
                self.b3soi_pd
                    .devices
                    .iter()
                    .filter(|dev| dev.has_self_heating_node())
                    .map(|dev| dev.node_temp),
            )
        {
            if let Some(slot) = solution.get_mut(node - 1) {
                *slot = 0.0;
            }
        }
    }

    pub(crate) fn prime_b3soi_operating_point_from_solution(&mut self, solution: &[Value]) {
        for dev in &mut self.b3soi.devices {
            dev.prime_operating_point_from_solution(solution);
        }
        for dev in &mut self.b3soi_fd.devices {
            dev.prime_operating_point_from_solution(solution);
        }
        for dev in &mut self.b3soi_pd.devices {
            dev.prime_operating_point_from_solution(solution);
        }
    }

    pub(crate) fn has_b3soi_self_heating(&self) -> bool {
        self.b3soi
            .devices
            .iter()
            .any(|dev| dev.has_self_heating_node())
            || self
                .b3soi_fd
                .devices
                .iter()
                .any(|dev| dev.has_self_heating_node())
            || self
                .b3soi_pd
                .devices
                .iter()
                .any(|dev| dev.has_self_heating_node())
    }

    /// Hand every native BSIMSOI instance the engine's bypass tolerance triple,
    /// or `None` to keep bypass off.
    ///
    /// Circuit construction is the only point at which a resolved
    /// `SimulationConfig` and the device instances it governs are both in hand;
    /// past that, an analysis receives a built circuit and never sees the
    /// config that built it. The devices decide per iterate whether the freeze
    /// applies, so the engine states the policy once and never again.
    pub(crate) fn set_b3soi_bypass_tolerances(&self, tolerances: Option<(Value, Value, Value)>) {
        for dev in &self.b3soi.devices {
            dev.set_bypass_tolerances(tolerances);
        }
        for dev in &self.b3soi_fd.devices {
            dev.set_bypass_tolerances(tolerances);
        }
        for dev in &self.b3soi_pd.devices {
            dev.set_bypass_tolerances(tolerances);
        }
    }

    /// Newton iterates the native BSIMSOI instances answered from a frozen
    /// linearization, summed over the circuit.
    pub fn b3soi_bypass_hits(&self) -> u64 {
        self.b3soi
            .devices
            .iter()
            .map(|dev| dev.bypass_hits())
            .chain(self.b3soi_fd.devices.iter().map(|dev| dev.bypass_hits()))
            .chain(self.b3soi_pd.devices.iter().map(|dev| dev.bypass_hits()))
            .sum()
    }

    pub(crate) fn set_b3soi_self_heating_startup_disabled(&self, disabled: bool) {
        for dev in &self.b3soi.devices {
            dev.set_self_heating_startup_disabled(disabled);
        }
        for dev in &self.b3soi_fd.devices {
            dev.set_self_heating_startup_disabled(disabled);
        }
        for dev in &self.b3soi_pd.devices {
            dev.set_self_heating_startup_disabled(disabled);
        }
    }

    /// Check if circuit has any native BSIM3v3.3 (level 8/49) device.
    ///
    /// Their coupled charge companion runs through a dedicated transient
    /// pipeline (companion stamping, history commit, charge LTE) parallel to
    /// the B3SOI one.
    #[inline]
    pub fn has_bsim3v3_devices(&self) -> bool {
        !self.bsim3v3.is_empty()
    }

    /// Check if circuit has any native BSIM4 v4.8 (level 14/54) device.
    ///
    /// Same dedicated transient pipeline shape as the BSIM3 one, over the
    /// BSIM4 composite charge states.
    #[inline]
    pub fn has_bsim4v8_devices(&self) -> bool {
        !self.bsim4v8.is_empty()
    }

    /// Check whether circuit contains strongly-coupled physical nonlinearities
    /// that benefit from conservative Newton damping (e.g., voltage limiting).
    #[inline]
    pub fn has_physical_nonlinear_devices(&self) -> bool {
        !self.diodes.is_empty()
            || !self.bjts.is_empty()
            || !self.mosfets.is_empty()
            || !self.b3soi.is_empty()
            || !self.b3soi_fd.is_empty()
            || !self.b3soi_pd.is_empty()
            || !self.bsim3v3.is_empty()
            || !self.bsim4v8.is_empty()
            || !self.vdmoses.is_empty()
            || !self.jfets.is_empty()
            || !self.xyce_memristors.is_empty()
            || !self.vswitches.is_empty()
            || !self.iswitches.is_empty()
            || self
                .jiles_atherton_inductors
                .iter()
                .any(|binding| binding.device.is_xyce_core())
            || self
                .xyce_core_groups
                .iter()
                .any(|binding| binding.device.is_xyce_core())
            || self
                .xspice_instances
                .iter()
                .any(|instance| instance.requires_conservative_newton_damping())
            || {
                #[cfg(feature = "veriloga-builtins-base")]
                {
                    self.has_generated_veriloga_devices()
                }
                #[cfg(not(feature = "veriloga-builtins-base"))]
                {
                    false
                }
            }
            || {
                #[cfg(feature = "veriloga")]
                {
                    self.has_veriloga_devices()
                }
                #[cfg(not(feature = "veriloga"))]
                {
                    false
                }
            }
    }

    /// Check whether the nonlinear solve should apply global nodal damping.
    ///
    /// Classic JFETs already use ngspice-style local gate-branch limiting
    /// (`DEVpnjlim`/`DEVfetlim`). For circuits made only from those devices,
    /// global line-search damping adds substantial cost without improving the
    /// Newton path. Voltage/current switches are likewise bounded
    /// conductances: globally clipping their ideal-source node updates hides
    /// the authored initial-junction state behind artificial 0.5 V steps.
    /// Keep damping enabled for compact models and mixed nonlinear circuits
    /// where device-local limiting is not sufficient.
    #[inline]
    pub fn requires_conservative_solution_damping(&self) -> bool {
        if !self.diodes.is_empty()
            || !self.bjts.is_empty()
            || !self.mosfets.is_empty()
            || !self.b3soi.is_empty()
            || !self.b3soi_fd.is_empty()
            || !self.b3soi_pd.is_empty()
            || !self.bsim3v3.is_empty()
            || !self.bsim4v8.is_empty()
            || !self.vdmoses.is_empty()
            || !self.xyce_memristors.is_empty()
            || self
                .xspice_instances
                .iter()
                .any(|instance| instance.requires_conservative_newton_damping())
        {
            return true;
        }

        // A Verilog-A model, loaded from its `.va` source or generated from
        // it, is not clamped here: it can model ideal branch constraints whose
        // exact Newton step a clamp would cut, and ngspice applies no global
        // damping to an OSDI model either; the model's own `$limit` calls are
        // its limiting. The operating-point Newton line-searches the step of
        // one that limits nothing (`has_veriloga_instance_without_limiting`),
        // which keeps a step whole unless it raises the residual. Both routes
        // of one model take the same Newton step.

        self.jfets.iter().any(|jfet| {
            !matches!(
                jfet.params.channel_model,
                crate::device::JfetChannelModel::ShichmanHodges
            )
        })
    }

    /// Set the circuit-level semiconductor junction GMIN seen by compact models.
    ///
    /// ngspice passes the active `CKTgmin` into device junction branches during
    /// gmin stepping, not only as a nodal shunt. Keep model-local gate/body
    /// diode loading aligned with the continuation stage.
    pub fn set_semiconductor_junction_gmin(&mut self, gmin: Value) {
        let gmin = if gmin.is_finite() && gmin > 0.0 {
            gmin
        } else {
            0.0
        };
        for mos in &mut self.mosfets.devices {
            mos.set_junction_gmin(gmin);
        }
        for jfet in &mut self.jfets {
            jfet.set_junction_gmin(gmin);
        }
        for bjt in &mut self.bjts.devices {
            bjt.set_junction_gmin(gmin);
        }
        for diode in &mut self.diodes.devices {
            diode.set_junction_gmin(gmin);
        }
        for vdmos in &mut self.vdmoses.devices {
            vdmos.set_junction_gmin(gmin);
        }
        // BSIM3 consumes CKTgmin inside its diode equations (b3ld.c forms
        // `gbs = ... + gmin` directly); there is no separate shunt path.
        for dev in &mut self.bsim3v3.devices {
            dev.set_eval_gmin(gmin);
        }
        // BSIM4 follows the same discipline (b4ld.c diode/TAT terms).
        for dev in &mut self.bsim4v8.devices {
            dev.set_eval_gmin(gmin);
        }
        // Xyce BSIMSOI3 carries CKTgmin as two terminal conductances
        // (body-source and gate-drain). Its device option scales that GMIN by
        // 1e-6 by default, but decks can disable the scaling.
        let b3soi_gmin = gmin * self.b3soi_gmin_scale.max(0.0);
        for dev in &mut self.b3soi.devices {
            dev.set_eval_gmin(b3soi_gmin);
        }
        for dev in &mut self.b3soi_fd.devices {
            dev.set_eval_gmin(b3soi_gmin);
        }
        for dev in &mut self.b3soi_pd.devices {
            dev.set_eval_gmin(b3soi_gmin);
        }
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        self.generated_simulation_parameters.set_gmin(gmin);
        #[cfg(feature = "veriloga")]
        self.sync_veriloga_simulation_parameters();
    }

    /// Return true when any JFET-family compact model exposes a stiff gate
    /// generation-recombination branch that can benefit from homotopy.
    pub(crate) fn has_jfet_gate_generation_branches(&self) -> bool {
        self.jfets
            .iter()
            .any(crate::device::Jfet::has_gate_generation_branch)
    }

    /// Scale JFET-family gate generation-recombination branches during
    /// continuation. A scale of 1.0 restores the physical model equations.
    pub(crate) fn set_jfet_gate_generation_scale(&mut self, scale: Value) {
        for jfet in &mut self.jfets {
            if jfet.has_gate_generation_branch() {
                jfet.set_gate_generation_scale(scale);
            }
        }
    }

    /// Capture mutable nonlinear evaluation state before probing trial residuals.
    ///
    /// Newton line-search and fallback merit functions evaluate rejected trial
    /// points. Those probes must not commit device limiter caches, previous
    /// voltages, behavioral-source linearization scratch, or code-model context.
    pub(crate) fn nonlinear_state_snapshot(&mut self) -> NonlinearDeviceStateSnapshot {
        #[cfg(feature = "veriloga")]
        let veriloga_devices = self.veriloga_devices.rollback_image();
        self.nonlinear_state_snapshot_impl(
            true,
            #[cfg(feature = "veriloga")]
            veriloga_devices,
        )
    }

    /// Whether a transient trial image must hold the instances whose probes
    /// run on the live instance
    /// ([`crate::xspice::XspiceInstance::runs_probe_on_live_instance`]).
    ///
    /// A trial image spans an attempted step, or a merit checkpoint inside
    /// one, and is restored only before that attempt is accepted. When the
    /// code models are evaluated independently of every other participant,
    /// the only evaluations inside that span are Newton probes, so such an
    /// instance holds nothing there the next evaluation does not overwrite
    /// and the image need not hold it. Coupled event nets and Verilog-A or
    /// mixed participants evaluate code models in other phases inside the
    /// span (circuit trials, event-root inspection), and then every instance
    /// is held.
    pub(crate) fn transient_trial_images_hold_live_probes(&self) -> bool {
        self.has_coupled_event_nets() || self.has_any_veriloga_devices()
    }

    fn nonlinear_state_snapshot_impl(
        &self,
        include_fixed_reactive_stores: bool,
        #[cfg(feature = "veriloga")] veriloga_devices: crate::device::veriloga::VerilogADevices,
    ) -> NonlinearDeviceStateSnapshot {
        // Counted because this image is the one cost here that is proportional
        // to the design rather than to what the step touched: see
        // `xspice::settle_cost`, and `engine::xspice_settle_ratchet` for the
        // ceiling that keeps it off paths which mutate only code models.
        crate::xspice::settle_cost::note_device_state_snapshot();
        NonlinearDeviceStateSnapshot(Box::new(NonlinearDeviceStateImage {
            capacitors: (include_fixed_reactive_stores
                || self.capacitors.has_solution_dependent_values())
            .then(|| self.capacitors.clone()),
            inductors: (include_fixed_reactive_stores
                || !self.jiles_atherton_inductors.is_empty()
                || !self.xyce_core_groups.is_empty())
            .then(|| self.inductors.clone()),
            jiles_atherton_inductors: self.jiles_atherton_inductors.clone(),
            xyce_core_groups: self.xyce_core_groups.clone(),
            diodes: self.diodes.nonlinear_state_snapshot(),
            bjts: {
                let mut states = Vec::new();
                self.bjts.nonlinear_state_snapshot_into(&mut states);
                states
            },
            mosfets: self.mosfets.nonlinear_state_snapshot(),
            b3soi: self.b3soi.clone(),
            b3soi_fd: self.b3soi_fd.clone(),
            b3soi_pd: self.b3soi_pd.clone(),
            bsim3v3: self.bsim3v3.clone(),
            bsim4v8: self.bsim4v8.clone(),
            vdmoses: self.vdmoses.clone(),
            jfets: self.jfets.clone(),
            xyce_memristors: self.xyce_memristors.clone(),
            xyce_memristor_operating_point_mode: self.xyce_memristor_operating_point_mode,
            vswitches: self.vswitches.clone(),
            iswitches: self.iswitches.clone(),
            generic_switches: self.generic_switches.clone(),
            behavioral_sources: self.behavioral_sources.clone(),
            xspice_instances: self.xspice_instances.image(
                include_fixed_reactive_stores || self.transient_trial_images_hold_live_probes(),
            ),
            xspice_event_values: self.scheduler.xspice_event_values.clone(),
            xspice_event_queue: self.scheduler.xspice_event_queue.clone(),
            xspice_rate_limits: self.xspice_output_iterates.rate_limits().clone(),
            #[cfg(feature = "veriloga")]
            veriloga_devices,
            #[cfg(feature = "veriloga-builtins-base")]
            generated_veriloga_devices: self.generated_veriloga_devices.capture_rollback_state(),
        }))
    }

    /// Capture the mutable state touched while assembling a transient trial.
    ///
    /// Fixed-value capacitors and ordinary inductors retain accepted history
    /// until the step-commit phase, so copying their topology-sized stores at
    /// every attempted timestep is unnecessary.  Solution-dependent
    /// capacitor evaluators and nonlinear magnetic devices do mutate during
    /// trial assembly and therefore retain the exact full rollback behavior.
    pub(crate) fn transient_trial_state_snapshot(&self) -> NonlinearDeviceStateSnapshot {
        self.nonlinear_state_snapshot_impl(
            false,
            #[cfg(feature = "veriloga")]
            self.veriloga_devices.clone(),
        )
    }

    /// Refresh an existing rollback snapshot without reallocating its
    /// topology-sized buffers.
    ///
    /// Transient integration takes these snapshots at every attempted step
    /// and merit checkpoint. Circuit topology is immutable during an
    /// analysis, so `clone_from` and the compact state-vector writers retain
    /// all backing allocations after the first capture.
    fn refresh_nonlinear_state_snapshot_impl(
        &self,
        snapshot: &mut NonlinearDeviceStateSnapshot,
        include_fixed_reactive_stores: bool,
        classic_mos_team: Option<&rspice_matrix::SharedTeam>,
    ) {
        let snapshot = &mut *snapshot.0;
        if include_fixed_reactive_stores || self.capacitors.has_solution_dependent_values() {
            if let Some(capacitors) = snapshot.capacitors.as_mut() {
                capacitors.clone_from(&self.capacitors);
            } else {
                snapshot.capacitors = Some(self.capacitors.clone());
            }
        } else {
            snapshot.capacitors = None;
        }
        if include_fixed_reactive_stores
            || !self.jiles_atherton_inductors.is_empty()
            || !self.xyce_core_groups.is_empty()
        {
            if let Some(inductors) = snapshot.inductors.as_mut() {
                inductors.clone_from(&self.inductors);
            } else {
                snapshot.inductors = Some(self.inductors.clone());
            }
        } else {
            snapshot.inductors = None;
        }
        snapshot
            .jiles_atherton_inductors
            .clone_from(&self.jiles_atherton_inductors);
        snapshot.xyce_core_groups.clone_from(&self.xyce_core_groups);
        self.diodes
            .nonlinear_state_snapshot_into(&mut snapshot.diodes);
        self.bjts.nonlinear_state_snapshot_into(&mut snapshot.bjts);
        match classic_mos_team {
            Some(team) => {
                (self.mosfets).share_nonlinear_state_snapshot_into(&mut snapshot.mosfets, team);
            }
            None => (self.mosfets).nonlinear_state_snapshot_into(&mut snapshot.mosfets),
        }
        snapshot.b3soi.clone_from(&self.b3soi);
        snapshot.b3soi_fd.clone_from(&self.b3soi_fd);
        snapshot.b3soi_pd.clone_from(&self.b3soi_pd);
        snapshot.bsim3v3.clone_from(&self.bsim3v3);
        snapshot.bsim4v8.clone_from(&self.bsim4v8);
        snapshot.vdmoses.clone_from(&self.vdmoses);
        snapshot.jfets.clone_from(&self.jfets);
        snapshot.xyce_memristors.clone_from(&self.xyce_memristors);
        snapshot.xyce_memristor_operating_point_mode = self.xyce_memristor_operating_point_mode;
        snapshot.vswitches.clone_from(&self.vswitches);
        snapshot.iswitches.clone_from(&self.iswitches);
        snapshot.generic_switches.clone_from(&self.generic_switches);
        snapshot
            .behavioral_sources
            .clone_from(&self.behavioral_sources);
        self.xspice_instances.refill(
            &mut snapshot.xspice_instances,
            include_fixed_reactive_stores || self.transient_trial_images_hold_live_probes(),
        );
        snapshot
            .xspice_event_values
            .clone_from(&self.scheduler.xspice_event_values);
        snapshot
            .xspice_event_queue
            .clone_from(&self.scheduler.xspice_event_queue);
        snapshot
            .xspice_rate_limits
            .clone_from(self.xspice_output_iterates.rate_limits());
        #[cfg(feature = "veriloga")]
        snapshot
            .veriloga_devices
            .refresh_attempt_image(&self.veriloga_devices);
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .capture_rollback_state_into(&mut snapshot.generated_veriloga_devices);
    }

    /// Refresh a reusable transient-trial snapshot while preserving the
    /// elision of immutable fixed-value reactive-device stores.
    ///
    /// The refreshed image spans an attempted step, or a merit checkpoint
    /// inside one: it is put back only on this circuit, before the attempt is
    /// accepted, and the circuit is evaluated before anything reads it. It
    /// leaves out what that evaluation restores.
    pub(crate) fn refresh_transient_trial_state_snapshot(
        &self,
        snapshot: &mut NonlinearDeviceStateSnapshot,
    ) {
        self.refresh_nonlinear_state_snapshot_impl(snapshot, false, None);
    }

    /// [`Self::refresh_transient_trial_state_snapshot`] with the BSIM4
    /// transistors' part shared among `team`, and the classic MOS
    /// transistors' among `classic_mos_team`.
    pub(crate) fn share_transient_trial_state_snapshot(
        &mut self,
        snapshot: &mut NonlinearDeviceStateSnapshot,
        team: &rspice_matrix::SharedTeam,
        classic_mos_team: Option<&rspice_matrix::SharedTeam>,
    ) {
        let mut live = std::mem::take(&mut self.bsim4v8);
        let mut kept = std::mem::take(&mut snapshot.0.bsim4v8);
        kept.share_clone_from(&mut live, team);
        self.refresh_nonlinear_state_snapshot_impl(snapshot, false, classic_mos_team);
        self.bsim4v8 = live;
        snapshot.0.bsim4v8 = kept;
    }

    /// Restore mutable nonlinear evaluation state after a trial residual probe.
    pub(crate) fn restore_nonlinear_state(&mut self, snapshot: NonlinearDeviceStateSnapshot) {
        self.restore_nonlinear_state_with_xyce_core_carry(snapshot, false);
    }

    /// Restore a rejected adaptive timestep while retaining Xyce LEVEL=2's
    /// latest `MagVarUpdate` evaluation member. Xyce does not roll that
    /// member back on timestep rejection, although merit/line-search probes
    /// do require the ordinary strict rollback above.
    pub(crate) fn restore_nonlinear_state_preserving_xyce_core_level2_carry(
        &mut self,
        snapshot: NonlinearDeviceStateSnapshot,
    ) {
        self.restore_nonlinear_state_with_xyce_core_carry(snapshot, true);
    }

    fn restore_nonlinear_state_with_xyce_core_carry(
        &mut self,
        snapshot: NonlinearDeviceStateSnapshot,
        preserve_xyce_core_carry: bool,
    ) {
        let snapshot = *snapshot.0;
        let vswitch_initial_loads = self
            .vswitches
            .iter()
            .map(crate::device::VoltageSwitch::initial_load_phase)
            .collect::<Vec<_>>();
        let iswitch_initial_loads = self
            .iswitches
            .iter()
            .map(crate::device::CurrentSwitch::initial_load_phase)
            .collect::<Vec<_>>();
        let generic_switch_initial_loads = self
            .generic_switches
            .iter()
            .map(crate::device::GenericSwitch::initial_load_phase)
            .collect::<Vec<_>>();
        let core_mag_updates = if preserve_xyce_core_carry {
            self.jiles_atherton_inductors
                .iter()
                .map(|binding| {
                    binding
                        .device
                        .is_xyce_core_level2()
                        .then(|| binding.device.xyce_core_mag_update())
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let grouped_core_mag_updates = if preserve_xyce_core_carry {
            self.xyce_core_groups
                .iter()
                .map(|group| {
                    group
                        .device
                        .is_xyce_core_level2()
                        .then(|| group.device.xyce_core_mag_update())
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if let Some(capacitors) = snapshot.capacitors {
            self.capacitors = capacitors;
        }
        if let Some(inductors) = snapshot.inductors {
            self.inductors = inductors;
        }
        self.jiles_atherton_inductors = snapshot.jiles_atherton_inductors;
        self.xyce_core_groups = snapshot.xyce_core_groups;
        if preserve_xyce_core_carry {
            for (binding, update) in self
                .jiles_atherton_inductors
                .iter_mut()
                .zip(core_mag_updates)
            {
                if let Some(update) = update {
                    binding.device.restore_xyce_core_mag_update(update);
                }
                binding.device.invalidate_xyce_core_trial();
            }
            for (group, update) in self
                .xyce_core_groups
                .iter_mut()
                .zip(grouped_core_mag_updates)
            {
                if let Some(update) = update {
                    group.device.restore_xyce_core_mag_update(update);
                }
                group.device.invalidate_xyce_core_trial();
            }
        }
        self.diodes.restore_nonlinear_state(snapshot.diodes);
        self.bjts.restore_nonlinear_state(snapshot.bjts);
        self.mosfets.restore_nonlinear_state(snapshot.mosfets);
        self.b3soi = snapshot.b3soi;
        self.b3soi_fd = snapshot.b3soi_fd;
        self.b3soi_pd = snapshot.b3soi_pd;
        self.bsim3v3 = snapshot.bsim3v3;
        self.bsim4v8 = snapshot.bsim4v8;
        self.vdmoses = snapshot.vdmoses;
        self.jfets = snapshot.jfets;
        self.xyce_memristors = snapshot.xyce_memristors;
        self.xyce_memristor_operating_point_mode = snapshot.xyce_memristor_operating_point_mode;
        self.vswitches = snapshot.vswitches;
        self.iswitches = snapshot.iswitches;
        self.generic_switches = snapshot.generic_switches;
        for (switch, phase) in self.vswitches.iter_mut().zip(vswitch_initial_loads) {
            switch.retain_initial_load_progress(phase);
        }
        for (switch, phase) in self.iswitches.iter_mut().zip(iswitch_initial_loads) {
            switch.retain_initial_load_progress(phase);
        }
        for (switch, phase) in self
            .generic_switches
            .iter_mut()
            .zip(generic_switch_initial_loads)
        {
            switch.retain_initial_load_progress(phase);
        }
        self.behavioral_sources = snapshot.behavioral_sources;
        self.xspice_instances
            .restore_image(snapshot.xspice_instances);
        self.scheduler.xspice_event_values = snapshot.xspice_event_values;
        self.scheduler.xspice_event_queue = snapshot.xspice_event_queue;
        // The recorded outputs were the rejected attempt's, and the attempt
        // that replaces it starts with no previous iterate of its own.
        self.xspice_output_iterates
            .roll_back(snapshot.xspice_rate_limits);
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices.roll_back(snapshot.veriloga_devices);
            self.sync_veriloga_simulation_parameters();
        }
        #[cfg(feature = "veriloga-builtins-base")]
        {
            self.generated_veriloga_devices
                .restore_rollback_state(snapshot.generated_veriloga_devices);
        }
    }

    /// Link only independent drives directly on intrinsic terminals.
    /// A lead resistance, for example, puts the device on a different node.
    pub(super) fn link_dc_terminal_drives(&mut self) {
        if self.voltage_sources.fet_drives_active || self.voltage_sources.behavioral_drives_active {
            self.release_dc_terminal_drives();
        }
        let sources = &mut self.voltage_sources;
        sources.diode_pairs.clear();
        sources.mos_drives.clear();
        sources.jfet_drives.clear();
        sources.behavioral_pairs.clear();
        if (self.diodes.is_empty()
            && self.mosfets.is_empty()
            && self.jfets.is_empty()
            && self.behavioral_sources.is_empty())
            || sources.is_empty()
        {
            return;
        }
        let mut floating = std::collections::HashMap::new();
        for (i, (&p, &n)) in sources.node_pos.iter().zip(&sources.node_neg).enumerate() {
            if p != 0 && n != 0 && p != n {
                floating.insert((p.min(n), p.max(n)), i);
            }
        }
        if floating.is_empty() {
            return;
        }
        self.behavioral_sources.dc_controls(|control| {
            let [p, n] = control.terminals;
            if let Some(&source) = floating.get(&(p.min(n), p.max(n))) {
                sources.behavioral_pairs.push((control, source));
            }
        });
        for (index, diode) in self.diodes.devices.iter().enumerate() {
            let (p, n) = (diode.node_anode, diode.node_cathode);
            if let Some(&source) = floating.get(&(p.min(n), p.max(n))) {
                sources.diode_pairs.push((index, source));
            }
        }
        let driven = |[g, d, s, b]: [usize; 4]| {
            let nodes = [g, d, b];
            let drivers = nodes.map(|p| floating.get(&(p.min(s), p.max(s))).copied());
            nodes
                .into_iter()
                .zip(drivers)
                .all(|(p, src)| p == s || src.is_some())
                .then_some(drivers)
        };
        for (index, mos) in self.mosfets.devices.iter().enumerate() {
            let s = mos.node_source;
            if s == 0
                || mos.node_drain == s
                || !matches!(mos.level, 1..=3 | 6 | 9)
                || mos.uses_legacy_bsim()
            {
                continue;
            }
            if let Some(drivers) = driven([mos.node_gate, mos.node_drain, s, mos.node_bulk]) {
                sources.mos_drives.push((index, drivers));
            }
        }
        for (index, jfet) in self.jfets.iter().enumerate() {
            use crate::device::JfetChannelModel;
            let s = jfet.source;
            if s == 0
                || !matches!(
                    jfet.params.channel_model,
                    JfetChannelModel::ShichmanHodges
                        | JfetChannelModel::XyceSydney
                        | JfetChannelModel::ParkerSkellern
                )
            {
                continue;
            }
            if let Some([gate, drain, _]) = driven([jfet.gate, jfet.drain, s, s]) {
                sources.jfet_drives.push((index, [gate, drain]));
            }
        }
    }

    /// A nonlinear observation without the linear assembly still needs
    /// the prescribed voltage rows, normally supplied by the DC stamp.
    pub(crate) fn seed_dc_terminal_voltage_rows(&self, rhs: &mut [Value]) {
        let sources = &self.voltage_sources;
        let diode = sources.diode_pairs.iter().map(|&(_, source)| source);
        let mos = sources
            .mos_drives
            .iter()
            .flat_map(|&(_, drivers)| drivers.into_iter().flatten());
        let behavioral = sources.behavioral_pairs.iter().map(|&(_, source)| source);
        let jfet = sources
            .jfet_drives
            .iter()
            .flat_map(|&(_, drivers)| drivers.into_iter().flatten());
        for source in diode.chain(mos).chain(jfet).chain(behavioral) {
            rhs[self.num_nodes + sources.branch_indices[source] - 1] = sources.dc_values[source];
        }
    }

    /// Supply the very same voltage to the limiter, Jacobian, and candidate
    /// model update. The equivalent current remains I(V) - G(V) V since
    /// the linear solve still includes the independent source's equation.
    pub(crate) fn hold_dc_terminal_drives(
        &mut self,
        solution: &[Value],
        drive: impl Fn(usize, Value) -> Value,
    ) {
        if self.voltage_sources.fet_drives_active || self.voltage_sources.behavioral_drives_active {
            self.release_dc_terminal_drives();
        }
        let sources = &mut self.voltage_sources;
        let imposed = |p, source: usize| {
            let row = self.num_nodes + sources.branch_indices[source] - 1;
            let value = drive(row, sources.dc_values[source]);
            if sources.node_pos[source] == p {
                value
            } else {
                -value
            }
        };
        let mut behavioral_active = false;
        for &(control, source) in &sources.behavioral_pairs {
            let [p, n] = control.terminals;
            let (a, b) = (solution[p - 1], solution[n - 1]);
            if DcVoltageDrops::needs_resolution(a, b) {
                let drop = imposed(p, source);
                if DcVoltageDrops::improves(a, b, drop) {
                    self.behavioral_sources
                        .hold_dc_control(control, Some(([a, b], drop)));
                    behavioral_active = true;
                }
            }
        }
        sources.behavioral_drives_active = behavioral_active;
        for &(index, source) in &sources.diode_pairs {
            let diode = &mut self.diodes.devices[index];
            let (p, n) = (diode.node_anode, diode.node_cathode);
            let (a, b) = (solution[p - 1], solution[n - 1]);
            let vd = imposed(p, source);
            diode.hold_terminal_voltage(DcVoltageDrops::improves(a, b, vd).then_some(([a, b], vd)));
        }
        if sources.mos_drives.is_empty() && sources.jfet_drives.is_empty() {
            return;
        }
        let resolved = |[g, d, s, b]: [usize; 4], drivers: [Option<usize>; 3]| {
            let vs = solution[s - 1];
            // Do not read the drive rows or touch the cold model state
            // unless an untied terminal is close to its source.
            let close = |n: usize| n != s && DcVoltageDrops::needs_resolution(solution[n - 1], vs);
            if !close(d) && !close(g) && !close(b) {
                return None;
            }
            let mut needed = false;
            let mut consistent = true;
            let bias = std::array::from_fn(|i| {
                let p = [g, d, b][i];
                let v = solution[p - 1];
                let drop = drivers[i].map_or(0., |source| imposed(p, source));
                needed |= drop != 0. && DcVoltageDrops::needs_resolution(v, vs);
                consistent &= (v - vs - drop).abs() <= 64. * Value::EPSILON * v.abs().max(vs.abs());
                drop
            });
            (needed && consistent).then(|| ([d, g, s, b].map(|n| solution[n - 1]), bias))
        };
        let mut active = false;
        for &(index, drivers) in &sources.mos_drives {
            let mos = &mut self.mosfets.devices[index];
            let nodes = [
                mos.node_gate,
                mos.node_drain,
                mos.node_source,
                mos.node_bulk,
            ];
            if let Some(held) = resolved(nodes, drivers) {
                mos.hold_terminal_bias(Some(held));
                active = true;
            }
        }
        for &(index, [gate, drain]) in &sources.jfet_drives {
            let jfet = &mut self.jfets[index];
            let nodes = [jfet.gate, jfet.drain, jfet.source, jfet.source];
            if let Some(([d, g, s, _], [vgs, vds, _])) = resolved(nodes, [gate, drain, None]) {
                jfet.hold_terminal_bias(Some(([d, g, s], [vgs, vds])));
                active = true;
            }
        }
        self.voltage_sources.fet_drives_active = active;
    }

    pub(crate) fn release_dc_terminal_drives(&mut self) {
        if self.voltage_sources.behavioral_drives_active {
            for &(control, _) in &self.voltage_sources.behavioral_pairs {
                self.behavioral_sources.hold_dc_control(control, None);
            }
            self.voltage_sources.behavioral_drives_active = false;
        }
        for &(index, _) in &self.voltage_sources.diode_pairs {
            self.diodes.devices[index].hold_terminal_voltage(None);
        }
        if self.voltage_sources.fet_drives_active {
            for &(index, _) in &self.voltage_sources.mos_drives {
                self.mosfets.devices[index].hold_terminal_bias(None);
            }
            for &(index, _) in &self.voltage_sources.jfet_drives {
                self.jfets[index].hold_terminal_bias(None);
            }
            self.voltage_sources.fet_drives_active = false;
        }
    }

    pub(crate) fn with_dc_terminal_drives<T>(
        &mut self,
        solution: &[Value],
        read: impl FnOnce(&Self) -> T,
    ) -> T {
        self.hold_dc_terminal_drives(solution, |_, value| value);
        let result = read(self);
        self.release_dc_terminal_drives();
        result
    }

    /// Update all nonlinear devices with current solution
    pub fn update_nonlinear(&mut self, voltages: &[Value]) {
        self.update_nonlinear_impl(voltages, None, None, false);
    }

    /// Prime device history from a solver seed while preserving the one-shot
    /// BJT and switch initial-junction loads. Preparatory seed evaluation is
    /// not a matrix load and therefore must not consume instance `ON`/`OFF`.
    pub(crate) fn prime_nonlinear_operating_point(&mut self, voltages: &[Value]) {
        self.update_nonlinear_impl(voltages, None, None, true);
    }

    /// Start the next operating-point solve from a solved bias, or leave the
    /// operating point for the transient: no device replays its MODEINITJCT
    /// startup state.
    pub(crate) fn skip_operating_point_startup(&mut self) {
        for mosfet in &mut self.mosfets.devices {
            mosfet.enter_operating_point(true);
        }
    }

    /// Enter the one-shot SPICE initial-junction phase for every switch in a
    /// freshly built circuit. Each device ignores repeated calls after the
    /// phase starts, so continuation retries and sweep points cannot replay
    /// an authored initial state.
    pub(crate) fn begin_switch_initial_junction_load(&mut self) {
        for switch in &mut self.vswitches {
            switch.begin_initial_junction_load();
        }
        for switch in &mut self.iswitches {
            switch.begin_initial_junction_load();
        }
        for switch in &mut self.generic_switches {
            switch.begin_initial_junction_load();
        }
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn update_nonlinear_parallel_classic_mos(
        &mut self,
        voltages: &[Value],
        worker_count: usize,
        team: &rspice_matrix::SharedTeam,
    ) {
        self.update_nonlinear_impl(voltages, Some(worker_count), Some(team), false);
    }

    /// [`Self::update_nonlinear`] with the BSIM4 instances shared among
    /// `team`. The result is the serial one.
    pub(crate) fn update_nonlinear_sharing_bsim4(
        &mut self,
        voltages: &[Value],
        team: &rspice_matrix::SharedTeam,
    ) {
        self.update_nonlinear_impl(voltages, None, Some(team), false);
    }

    fn update_nonlinear_impl(
        &mut self,
        voltages: &[Value],
        parallel_classic_mos_workers: Option<usize>,
        bsim4_team: Option<&rspice_matrix::SharedTeam>,
        preserve_initial_load: bool,
    ) {
        use crate::device::NonlinearDevice;
        self.diodes.update_all(voltages);
        if preserve_initial_load {
            // Legacy GP initialization belongs to the first Newton load.
            // Consuming it here would discard its OFF/startup bias before
            // any matrix could use it.
            for bjt in &mut self.bjts.devices {
                if !bjt.uses_legacy_gummel_poon() {
                    bjt.update(voltages);
                }
            }
        } else {
            self.bjts.update_all(voltages);
        }
        if preserve_initial_load {
            for mosfet in &mut self.mosfets.devices {
                mosfet.enter_operating_point(false);
            }
        }
        #[cfg(feature = "parallel")]
        if let Some(worker_count) = parallel_classic_mos_workers {
            self.mosfets.update_all_parallel(voltages, worker_count);
        } else {
            self.mosfets.update_all(voltages);
        }
        #[cfg(not(feature = "parallel"))]
        {
            let _ = parallel_classic_mos_workers;
            self.mosfets.update_all(voltages);
        }
        self.b3soi.update_all(voltages);
        self.b3soi_fd.update_all(voltages);
        self.b3soi_pd.update_all(voltages);
        self.bsim3v3.update_all(voltages);
        match bsim4_team {
            Some(team) => self.bsim4v8.share_update_all(voltages, team),
            None => self.bsim4v8.update_all(voltages),
        }
        self.vdmoses.update_all(voltages);
        let mut order: Vec<usize> = (0..self.jfets.len()).collect();
        order.sort_by_key(|&idx| (self.jfets[idx].model_order(), std::cmp::Reverse(idx)));
        let mut hfet_inverse_latched = false;
        for idx in order {
            let jfet = &mut self.jfets[idx];
            let uses_hfet_legacy_inverse = jfet.uses_hfet_legacy_inverse_mode();
            jfet.set_hfet_legacy_inverse_active(uses_hfet_legacy_inverse && hfet_inverse_latched);
            jfet.update(voltages);
            if uses_hfet_legacy_inverse && jfet.internal_vds_limited_state() < 0.0 {
                hfet_inverse_latched = true;
            }
        }
        for vswitch in &mut self.vswitches {
            if preserve_initial_load {
                vswitch.prime_operating_point_seed(voltages);
            } else {
                vswitch.update(voltages);
            }
        }
        for iswitch in &mut self.iswitches {
            if preserve_initial_load {
                iswitch.prime_operating_point_seed(voltages);
            } else {
                iswitch.update(voltages);
            }
        }
        #[cfg(feature = "veriloga")]
        {
            self.veriloga_devices_mut().update_all_voltages(voltages);
        }
    }

    /// What the Newton iterations of a step change in every ideal switch.
    pub(crate) fn switch_states_into(&self, states: &mut Vec<SwitchNonlinearState>) {
        states.clear();
        states.extend(self.vswitches.iter().map(VoltageSwitch::nonlinear_state));
        states.extend(self.iswitches.iter().map(CurrentSwitch::nonlinear_state));
    }

    /// Return every ideal switch to `states`, which
    /// [`Self::switch_states_into`] read.
    pub(crate) fn restore_switch_states(&mut self, states: &[SwitchNonlinearState]) {
        let (voltage, current) = states.split_at(self.vswitches.len());
        for (switch, &state) in self.vswitches.iter_mut().zip(voltage) {
            switch.restore_nonlinear_state(state);
        }
        for (switch, &state) in self.iswitches.iter_mut().zip(current) {
            switch.restore_nonlinear_state(state);
        }
    }

    /// Commit nonlinear hysteresis state that must advance only after a
    /// transient timestep has been accepted.
    pub(crate) fn commit_accepted_nonlinear_state(&mut self) {
        for vswitch in &mut self.vswitches {
            vswitch.commit_transient_hysteresis();
        }
        for iswitch in &mut self.iswitches {
            iswitch.commit_transient_hysteresis();
        }
    }

    /// The first ideal switch the present step attempt found no consistent
    /// state for: see `VoltageSwitch::holds_no_consistent_state`.
    pub(crate) fn switch_with_no_consistent_state(&self) -> Option<&str> {
        self.vswitches
            .iter()
            .find(|switch| switch.holds_no_consistent_state())
            .map(|switch| switch.name.as_str())
            .or_else(|| {
                self.iswitches
                    .iter()
                    .find(|switch| switch.holds_no_consistent_state())
                    .map(|switch| switch.name.as_str())
            })
    }

    /// Whether an ideal switch changed state between the last accepted
    /// transient point and the present candidate, so that the solution
    /// stepped at the candidate: see `VoltageSwitch::stepped_since_accepted`.
    pub(crate) fn ideal_switch_stepped_since_accepted(&self) -> bool {
        self.vswitches
            .iter()
            .any(crate::device::VoltageSwitch::stepped_since_accepted)
            || self
                .iswitches
                .iter()
                .any(crate::device::CurrentSwitch::stepped_since_accepted)
    }

    /// Re-linearize JFET/MESFET devices directly at a static probe solution.
    ///
    /// Normal nonlinear updates intentionally apply ngspice-style branch
    /// limiting to protect Newton iterations. Residual and fallback validation
    /// probes, however, need the JFET stamp at the candidate voltage itself so
    /// they can measure the actual operating-point equation error.
    pub(crate) fn update_jfet_static_linearizations(&mut self, voltages: &[Value]) {
        let mut order: Vec<usize> = (0..self.jfets.len()).collect();
        order.sort_by_key(|&idx| (self.jfets[idx].model_order(), std::cmp::Reverse(idx)));
        let mut hfet_inverse_latched = false;
        for idx in order {
            let jfet = &mut self.jfets[idx];
            let uses_hfet_legacy_inverse = jfet.uses_hfet_legacy_inverse_mode();
            jfet.set_hfet_legacy_inverse_active(uses_hfet_legacy_inverse && hfet_inverse_latched);
            jfet.update_static_linearization(voltages);
            if uses_hfet_legacy_inverse && jfet.internal_vds_limited_state() < 0.0 {
                hfet_inverse_latched = true;
            }
        }
    }

    /// Re-linearize promoted native VBIC BJTs directly at a static probe
    /// solution. Regular Newton updates keep VBIC's junction limiter; residual
    /// validation probes need the true candidate equations.
    pub(crate) fn update_bjt_static_linearizations(&mut self, voltages: &[Value]) {
        for bjt in &mut self.bjts.devices {
            bjt.update_static_linearization(voltages);
        }
    }

    /// Re-linearize BSIMSOI devices directly at a static probe solution.
    ///
    /// Normal nonlinear updates intentionally apply BSIMSOI branch/body
    /// limiters to protect Newton iterations. Residual and fallback validation
    /// probes must evaluate the compact-model equations at the candidate
    /// voltage itself so false limiter-history roots are rejected.
    pub(crate) fn update_b3soi_static_linearizations(&mut self, voltages: &[Value]) {
        for dev in &mut self.b3soi.devices {
            dev.update_static_linearization(voltages);
        }
        for dev in &mut self.b3soi_fd.devices {
            dev.update_static_linearization(voltages);
        }
        for dev in &mut self.b3soi_pd.devices {
            dev.update_static_linearization(voltages);
        }
    }

    /// Stamp all nonlinear devices into matrix using O(1) direct indexing
    pub fn stamp_nonlinear(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
    ) -> Result<(), StampError> {
        self.try_stamp_nonlinear(matrix, rhs, voltages)
    }

    /// Checked nonlinear stamping path for simulator analyses that can report
    /// external model diagnostics instead of unwinding.
    pub fn try_stamp_nonlinear(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
    ) -> Result<(), StampError> {
        let mut tails = StampRemainders::default();
        self.try_stamp_nonlinear_with_mode(
            matrix,
            rhs,
            voltages,
            NonlinearStampMode::LimitedNewton,
            false,
            &mut tails,
        )?;
        tails.finish(rhs);
        Ok(())
    }

    /// Checked nonlinear stamping path for residual probes.
    ///
    /// Diodes are stamped at the candidate bias rather than through pnjlim,
    /// so residual validation measures the physical nonlinear equations. The
    /// live Newton path still uses limited diode companions.
    pub fn try_stamp_static_probe_nonlinear(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
    ) -> Result<(), StampError> {
        let mut tails = StampRemainders::default();
        self.try_stamp_nonlinear_with_mode(
            matrix,
            rhs,
            voltages,
            NonlinearStampMode::StaticProbe,
            false,
            &mut tails,
        )?;
        tails.finish(rhs);
        Ok(())
    }

    /// Static DAE history omits runtime Verilog-A derivatives while retaining
    /// each device's settled operator state. Ordinary residual probes keep
    /// their complete transient companions. `defer_vbic` leaves promoted
    /// VBIC rows for a direct residual pass, as the Newton correction does.
    pub(crate) fn try_stamp_static_dae_nonlinear(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        defer_vbic: bool,
        tails: &mut StampRemainders,
    ) -> Result<(), StampError> {
        self.try_stamp_nonlinear_with_mode(
            matrix,
            rhs,
            voltages,
            NonlinearStampMode::StaticDaeProbe,
            defer_vbic,
            tails,
        )
    }

    /// Carry assembly roundoff until the mixed trial has also stamped.
    /// Promoted VBIC rows may be left for the direct residual pass.
    pub(crate) fn try_stamp_nonlinear_with_tails(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        static_probe: bool,
        defer_vbic: bool,
        tails: &mut StampRemainders,
    ) -> Result<(), StampError> {
        let mode = if static_probe {
            NonlinearStampMode::StaticProbe
        } else {
            NonlinearStampMode::LimitedNewton
        };
        self.try_stamp_nonlinear_with_mode(matrix, rhs, voltages, mode, defer_vbic, tails)
    }

    pub(crate) fn stamp_promoted_vbic_correction(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        anchor: &[Value],
    ) {
        let mut stamper = StaticMatrixStamper { matrix, rhs };
        for bjt in &self.bjts.devices {
            if bjt.mna_promoted() {
                bjt.stamp_mna_correction(&mut stamper, anchor);
            }
        }
    }

    /// The right-hand side of [`Self::stamp_promoted_vbic_correction`]
    /// alone, addition for addition, for a residual whose matrix has
    /// already been read.
    pub(crate) fn stamp_promoted_vbic_correction_rhs(&self, rhs: &mut [Value], anchor: &[Value]) {
        let mut stamper = RhsStamper { rhs };
        for bjt in &self.bjts.devices {
            if bjt.mna_promoted() {
                bjt.stamp_mna_correction(&mut stamper, anchor);
            }
        }
    }

    fn try_stamp_nonlinear_with_mode(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        stamp_mode: NonlinearStampMode,
        defer_vbic: bool,
        #[cfg_attr(not(feature = "veriloga"), allow(unused_variables))] tails: &mut StampRemainders,
    ) -> Result<(), StampError> {
        use crate::device::NonlinearDevice;
        match stamp_mode {
            NonlinearStampMode::LimitedNewton => {
                self.diodes.stamp_all_direct(matrix, rhs, voltages)
            }
            NonlinearStampMode::StaticProbe | NonlinearStampMode::StaticDaeProbe => {
                self.diodes
                    .stamp_static_probe_all_direct(matrix, rhs, voltages);
            }
        }
        if defer_vbic {
            for bjt in &self.bjts.devices {
                if !bjt.mna_promoted() {
                    bjt.stamp_direct(matrix, rhs, voltages);
                }
            }
        } else {
            self.bjts.stamp_all_direct(matrix, rhs, voltages);
        }
        match stamp_mode {
            NonlinearStampMode::LimitedNewton => {
                self.mosfets.stamp_all_direct(matrix, rhs, voltages);
            }
            NonlinearStampMode::StaticProbe | NonlinearStampMode::StaticDaeProbe => {
                self.mosfets
                    .stamp_all_static_probe_direct(matrix, rhs, voltages);
            }
        }
        for jfet in &self.jfets {
            jfet.stamp_direct(matrix, rhs, voltages);
        }
        self.stamp_xyce_memristors(matrix, rhs, voltages)?;
        let mut stamper = StaticMatrixStamper { matrix, rhs };
        // B3SOIDD devices use the generic stamper path (1-indexed -> 0-indexed
        // handled by StaticMatrixStamper). Their DC conductance/current stamp is
        // applied here; the transient charge companion is added by the engine's
        // dedicated B3SOI transient pass.
        self.b3soi.stamp_all(&mut stamper, &mut [], voltages);
        self.b3soi_fd.stamp_all(&mut stamper, &mut [], voltages);
        self.b3soi_pd.stamp_all(&mut stamper, &mut [], voltages);
        // BSIM3 stamps its equivalent currents through the stamper's RHS
        // hook (the b3ld.c cdreq/ceqbd/ceqbs rows), not the legacy `rhs`
        // slice, so the same path serves DC and transient assembly.
        if stamp_mode == NonlinearStampMode::LimitedNewton {
            self.bsim3v3.stamp_all(&mut stamper, &mut [], voltages);
        } else {
            for device in &self.bsim3v3.devices {
                device.stamp_static_probe(voltages, &mut stamper);
            }
        }
        // BSIM4 rides the identical path (b4ld.c ceqdrn/ceqbd/ceqbs/ceqj*
        // rows through the stamper's RHS hook), replaying each instance's
        // recorded matrix offsets.
        if !self.bsim4v8.is_empty() {
            let replay = &mut self.bsim4_stamp_replay;
            replay.prepare(&*stamper.matrix, self.bsim4v8.devices.len());
            for (index, device) in self.bsim4v8.devices.iter().enumerate() {
                let mut device_stamper =
                    replay.stamper(index, &mut *stamper.matrix, &mut *stamper.rhs);
                if stamp_mode == NonlinearStampMode::LimitedNewton {
                    device.stamp_nonlinear(voltages, &mut device_stamper, &mut []);
                } else {
                    device.stamp_static_probe(voltages, &mut device_stamper);
                }
            }
        }
        self.vdmoses.stamp_all(&mut stamper, &mut [], voltages);
        for vswitch in &self.vswitches {
            vswitch.stamp_nonlinear(voltages, &mut stamper, &mut []);
        }
        for iswitch in &self.iswitches {
            iswitch.stamp_nonlinear(voltages, &mut stamper, &mut []);
        }
        #[cfg(feature = "veriloga")]
        {
            // Each instance takes its unknowns from `voltages` as it stamps.
            let veriloga_devices = &mut self.veriloga_devices;
            let evaluation_mode = match stamp_mode {
                NonlinearStampMode::LimitedNewton => {
                    crate::device::veriloga::VerilogAEvaluationMode::NewtonLimited
                }
                NonlinearStampMode::StaticProbe => {
                    crate::device::veriloga::VerilogAEvaluationMode::StaticProbe
                }
                NonlinearStampMode::StaticDaeProbe => {
                    crate::device::veriloga::VerilogAEvaluationMode::StaticDaeProbe
                }
            };
            let limits = &mut self.nature_tolerances;
            let record = self.has_nature_flow_limits && !veriloga_devices.is_empty();
            if record {
                for row in limits.values_mut() {
                    row.analog_peak = 0.0;
                }
            }
            let mut observe = |node: usize, current: Value| {
                if let Some(row) = limits.get_mut(&node) {
                    row.analog_peak = row.analog_peak.max(current);
                }
            };
            veriloga_devices.try_stamp_all_recording(
                voltages,
                |row, col, value| matrix.add(row, col, value),
                |index, value| {
                    if let Some(slot) = rhs.get_mut(index) {
                        tails.add(index, slot, value);
                    }
                },
                evaluation_mode,
                record.then_some(&mut observe),
            )?;
        }
        Ok(())
    }

    fn stamp_xyce_memristors(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
    ) -> Result<(), StampError> {
        #[inline]
        fn value_at(solution: &[Value], node: NodeId) -> Result<Value, StampError> {
            solution_node_voltage(solution, node).ok_or_else(|| {
                StampError::Structural(format!(
                    "Xyce memristor node {node} is outside the solution vector"
                ))
            })
        }

        #[inline]
        fn stamp_row(
            matrix: &mut StaticMatrix,
            rhs: &mut [Value],
            row: NodeId,
            columns: &[(NodeId, Value)],
            equivalent_rhs: Value,
        ) {
            if row == 0 {
                return;
            }
            for &(column, derivative) in columns {
                if column > 0 && derivative != 0.0 {
                    matrix.add(row - 1, column - 1, derivative);
                }
            }
            rhs[row - 1] += equivalent_rhs;
        }

        for binding in &self.xyce_memristors {
            let v_pos = value_at(solution, binding.node_pos)?;
            let v_neg = value_at(solution, binding.node_neg)?;
            let x = value_at(solution, binding.node_x)?;
            let resistance_factor = binding
                .resistance_noise
                .as_ref()
                .map_or(1.0, |noise| noise.resistance_factor());
            let cache = binding
                .device
                .evaluate_with_resistance_factor(
                    v_pos,
                    v_neg,
                    x,
                    self.xyce_memristor_operating_point_mode,
                    resistance_factor,
                )
                // A memristor whose own arithmetic left the reals at this bias
                // has rejected the iterate, not the run: the message names the
                // instance and the bias it was handed, and the Newton loop cuts
                // dt or steps the sources exactly as it does for Verilog-A.
                //
                // The bias belongs to that sentence and only to it. A
                // structural refusal fails the same way at every bias, so
                // naming one would invite the reader to look for what was
                // special about it.
                .map_err(|fault| {
                    let message = format!(
                        "{} memristor '{}': {fault}",
                        binding.device.family_name(),
                        binding.name
                    );
                    match fault {
                        crate::device::MemristorEvaluationFault::NonFinite(_) => {
                            StampError::nonfinite_trial(
                                binding.name.clone(),
                                format!(
                                    "{message} at the trial iterate [v+={v_pos:.6e}, v-={v_neg:.6e}, x={x:.6e}]"
                                ),
                            )
                        }
                        crate::device::MemristorEvaluationFault::Structural(_) => {
                            StampError::Structural(message)
                        }
                    }
                })?;
            let variables = [v_pos, v_neg, x];
            let nodes = [binding.node_pos, binding.node_neg, binding.node_x];

            for row_index in 0..2 {
                let row_jacobian = cache.jacobian[row_index];
                let equivalent_rhs = row_jacobian
                    .iter()
                    .zip(variables)
                    .map(|(derivative, value)| derivative * value)
                    .sum::<Value>()
                    - cache.residual[row_index];
                let columns = [
                    (nodes[0], row_jacobian[0]),
                    (nodes[1], row_jacobian[1]),
                    (nodes[2], row_jacobian[2]),
                ];
                stamp_row(matrix, rhs, nodes[row_index], &columns, equivalent_rhs);
            }

            let row_jacobian = cache.jacobian[2];
            let state_residual = cache.residual[2];
            let equivalent_rhs = row_jacobian
                .iter()
                .zip(variables)
                .map(|(derivative, value)| derivative * value)
                .sum::<Value>()
                - state_residual;
            let columns = [
                (nodes[0], row_jacobian[0]),
                (nodes[1], row_jacobian[1]),
                (nodes[2], row_jacobian[2]),
            ];
            stamp_row(matrix, rhs, binding.node_x, &columns, equivalent_rhs);
        }
        Ok(())
    }

    /// Stamp expression-controlled generic switches for the given analysis time.
    pub fn stamp_generic_switches(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        time: Value,
    ) {
        self.stamp_generic_switches_with_solution(matrix, rhs, &[], time);
    }

    /// Stamp generic switches using the current Newton solution so CONTROL
    /// expressions containing V(...) or I(...) receive their Jacobian
    /// coupling. The zero-solution compatibility wrapper above remains useful
    /// for the purely time-dependent linear path.
    pub fn stamp_generic_switches_with_solution(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
    ) {
        let mut stamper = StaticMatrixStamper { matrix, rhs };
        for switch in &mut self.generic_switches {
            switch.stamp_time_dependent_with_solution(time, solution, &mut stamper);
        }
    }

    /// Commit generic-switch store vectors after a transient timepoint is
    /// accepted. Trial Newton stamps intentionally remain rollback-free and
    /// continue to observe the previous accepted hysteresis state.
    pub(crate) fn accept_generic_switch_transient_step(&mut self) {
        for switch in &mut self.generic_switches {
            switch.accept_transient_step();
        }
    }

    /// Seed generic-switch accepted store history from the operating point,
    /// mirroring Xyce's constant-history initialization before transient time
    /// integration begins.
    pub(crate) fn initialize_generic_switch_transient_history(&mut self) {
        for switch in &mut self.generic_switches {
            switch.initialize_transient_history();
        }
    }

    /// Capture generic-switch last/current/next store vectors and accepted
    /// conductance in stable circuit insertion order.
    pub(crate) fn generic_switch_transient_store_snapshots(&self) -> Vec<[Value; 4]> {
        self.generic_switches
            .iter()
            .map(crate::device::GenericSwitch::transient_store_snapshot)
            .collect()
    }

    /// Restore generic-switch transient stores after checkpoint shape and
    /// numeric validation has completed.
    pub(crate) fn restore_generic_switch_transient_store_snapshots(
        &mut self,
        snapshots: &[[Value; 4]],
    ) {
        debug_assert_eq!(self.generic_switches.len(), snapshots.len());
        for (switch, &snapshot) in self.generic_switches.iter_mut().zip(snapshots) {
            switch.restore_transient_store_snapshot(snapshot);
        }
    }

    pub(crate) fn generic_switch_count(&self) -> usize {
        self.generic_switches.len()
    }

    pub(crate) fn has_current_mix(&self) -> bool {
        !self.behavioral_sources.current_sources.is_empty()
            && !self.current_sources.is_empty()
            && !self.shares_module_rows()
    }

    /// Physical B currents and module currents can cancel in the same
    /// equation, even if an unrelated source chose correction coordinates.
    pub(crate) fn shares_module_rows(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if self.has_veriloga_devices() || self.has_mixed_signal_hosts() {
            return !self.behavioral_sources.current_sources.is_empty();
        }
        false
    }

    pub(crate) fn stamp_module_correction_currents(
        &mut self,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        tails: &mut StampRemainders,
    ) -> Result<(), StampError> {
        self.behavioral_sources
            .stamp_correction_currents(rhs, solution, time, |row, sum, term| {
                tails.add(row, sum, term);
            })
            .map_err(behavioral_stamp_error)
    }

    pub(crate) fn finish_bias_correction(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        currents: Option<BiasCurrents>,
        currents_stamped: bool,
    ) -> Result<(), StampError> {
        if !currents_stamped {
            return self.stamp_bias_sources::<true>(matrix, rhs, solution, time, currents);
        }
        debug_assert!(currents.is_none());
        self.behavioral_sources
            .finish_correction_after_currents(matrix, rhs, solution, self.num_nodes, time)
            .map_err(behavioral_stamp_error)
    }

    pub(crate) fn stamp_bias_with_tails(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        currents: Option<BiasCurrents>,
        (tails, shared): (&mut StampRemainders, bool),
    ) -> Result<(), StampError> {
        if !shared {
            return self.stamp_bias_sources::<false>(matrix, rhs, solution, time, currents);
        }
        // Independent currents have already entered these rows. Every B
        // terminal can be shared, even a lone current source's.
        debug_assert!(currents.is_none());
        self.behavioral_sources
            .stamp_system_with_row_finish::<false, true>(
                matrix,
                rhs,
                solution,
                self.num_nodes,
                time,
                (
                    &mut self.behavioral_rhs,
                    |_: &mut [Value]| {},
                    |row, sum: &mut Value, error| tails.add(row, sum, error),
                ),
            )
            .map_err(behavioral_stamp_error)
    }

    pub(crate) fn has_linear_dc_current_mix(&self) -> bool {
        self.has_current_mix() && !self.has_nonlinear_devices()
    }

    pub(crate) fn stamp_linear_dc_current_mix(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
    ) -> Result<(), StampError> {
        let currents = self.stamp_dc_bias(matrix, rhs, 1.);
        self.stamp_bias_sources::<false>(matrix, rhs, solution, 0., currents)
    }

    /// A mixed load needs one sum across independent and behavioral
    /// currents, including any small residual left by converting b - A*x
    /// to correction coordinates. Each source is evaluated exactly once.
    pub(crate) fn stamp_bias_sources<const CORRECTION: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        currents: Option<BiasCurrents>,
    ) -> Result<(), StampError> {
        let Some(currents) = currents else {
            return self.stamp_behavioral_system::<CORRECTION>(matrix, rhs, solution, time);
        };
        self.behavioral_sources
            .stamp_system_with_currents::<CORRECTION, true>(
                matrix,
                rhs,
                solution,
                self.num_nodes,
                time,
                (&mut self.behavioral_rhs, |rhs: &mut [Value]| {
                    currents.stamp(&self.current_sources, rhs)
                }),
            )
            .map_err(behavioral_stamp_error)
    }

    /// Stamp behavioral sources with the given analysis time.
    pub fn stamp_behavioral_sources(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
    ) -> Result<(), StampError> {
        self.stamp_behavioral_system::<false>(matrix, rhs, solution, time)
    }

    pub(crate) fn stamp_behavioral_system<const CORRECTION: bool>(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
    ) -> Result<(), StampError> {
        self.behavioral_sources
            .stamp_system::<CORRECTION>(
                matrix,
                rhs,
                solution,
                self.num_nodes,
                time,
                &mut self.behavioral_rhs,
            )
            .map_err(behavioral_stamp_error)
    }

    /// Stamp each behavioral current source, and each resistor whose value is
    /// an expression, as its linearization at the zero solution. One whose
    /// expression has no finite value or slope there is left out.
    ///
    /// The sources themselves are untouched: a probe of each one is stamped.
    pub(crate) fn stamp_behavioral_currents_at_rest(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) {
        if self.behavioral_sources.current_sources.is_empty() {
            return;
        }
        let rest = vec![0.0; rhs.len()];
        for source in &self.behavioral_sources.current_sources {
            if let Err(error) = source.clone().stamp(matrix, rhs, &rest, 0.0) {
                log::debug!("Linear presolve leaves out {}: {error}", source.name);
            }
        }
    }

    /// Stamp behavioral sources and generated Verilog-A builtins with the
    /// given analysis time.
    pub fn stamp_behavioral(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        analysis: crate::xspice::AnalysisType,
    ) -> Result<(), StampError> {
        self.stamp_behavioral_with_generated_mode(
            matrix,
            rhs,
            solution,
            time,
            analysis,
            crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited,
        )
    }

    /// Stamp behavioral devices for a physical residual probe. Generated
    /// Verilog-A limiters are bypassed and their Newton history is untouched.
    pub fn stamp_behavioral_static_probe(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        analysis: crate::xspice::AnalysisType,
    ) -> Result<(), StampError> {
        self.stamp_behavioral_with_generated_mode(
            matrix,
            rhs,
            solution,
            time,
            analysis,
            crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
        )
    }

    pub(crate) fn stamp_behavioral_with_generated_mode(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        time: Value,
        analysis: crate::xspice::AnalysisType,
        evaluation_mode: crate::device::veriloga_builtins::GeneratedEvaluationMode,
    ) -> Result<(), StampError> {
        self.stamp_behavioral_sources(matrix, rhs, solution, time)?;
        self.stamp_generated_veriloga_companions(matrix, rhs, solution, analysis, evaluation_mode)
    }

    pub(crate) fn stamp_generated_veriloga_companions(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        _analysis: crate::xspice::AnalysisType,
        _evaluation_mode: crate::device::veriloga_builtins::GeneratedEvaluationMode,
    ) -> Result<(), StampError> {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            let num_nodes = self.num_nodes;
            let request = self.generated_evaluation_request(_analysis, _evaluation_mode);
            if self.has_nature_flow_limits && !self.generated_veriloga_devices.is_empty() {
                return self
                    .stamp_generated_with_flow_limits(matrix, rhs, solution, request, false);
            }
            self.generated_veriloga_devices_mut()
                .stamp_all_with_mode(matrix, rhs, solution, num_nodes, request)
                .map_err(generated_veriloga_stamp_error)?;
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let _ = (matrix, rhs, solution);
        Ok(())
    }

    /// Stamp the generated Verilog-A instances in correction form, as
    /// [`Self::stamp_behavioral_with_generated_mode`] stamps them in companion
    /// form: `correction` already holds the Newton correction `b - A*x` of the
    /// rest of the system, each instance adds its physical residual `-F(x)`
    /// to it, and its Jacobian reaches `matrix` only now. A module's large
    /// conductance across nearly equal voltages, VBIC's 1 mOhm parasitic
    /// base floor among them, then carries its small current as the model
    /// computed it, where its companion `J*x - I` would leave the rounding of
    /// `J*x` in the residual.
    pub(crate) fn stamp_generated_veriloga_physical(
        &mut self,
        matrix: &mut StaticMatrix,
        correction: &mut [Value],
        solution: &[Value],
        _analysis: crate::xspice::AnalysisType,
        _evaluation_mode: crate::device::veriloga_builtins::GeneratedEvaluationMode,
    ) -> Result<(), StampError> {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            let num_nodes = self.num_nodes;
            let request = self.generated_evaluation_request(_analysis, _evaluation_mode);
            if self.has_nature_flow_limits && !self.generated_veriloga_devices.is_empty() {
                return self
                    .stamp_generated_with_flow_limits(matrix, correction, solution, request, true);
            }
            self.generated_veriloga_devices_mut()
                .stamp_all_physical_with_mode(matrix, correction, solution, num_nodes, request)
                .map_err(generated_veriloga_stamp_error)?;
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let _ = (matrix, correction, solution);
        Ok(())
    }

    #[cfg(feature = "veriloga-builtins-base")]
    fn stamp_generated_with_flow_limits(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        request: crate::device::veriloga_builtins::GeneratedEvaluationRequest,
        physical: bool,
    ) -> Result<(), StampError> {
        let limits = &mut self.nature_tolerances;
        for row in limits.values_mut() {
            row.generated_peak = 0.0;
        }
        self.generated_veriloga_devices
            .stamp_all_observing(
                matrix,
                rhs,
                solution,
                self.num_nodes,
                request,
                physical,
                &mut |node, current| {
                    if let Some(row) = limits.get_mut(&node) {
                        row.generated_peak = row.generated_peak.max(current);
                    }
                },
            )
            .map_err(generated_veriloga_stamp_error)
    }

    #[cfg(feature = "veriloga-builtins-base")]
    fn generated_evaluation_request(
        &self,
        analysis: crate::xspice::AnalysisType,
        evaluation_mode: crate::device::veriloga_builtins::GeneratedEvaluationMode,
    ) -> crate::device::veriloga_builtins::GeneratedEvaluationRequest {
        let analysis = match analysis {
            crate::xspice::AnalysisType::Ac => {
                crate::device::veriloga_builtins::GeneratedAnalysisKind::Ac
            }
            crate::xspice::AnalysisType::Transient => {
                crate::device::veriloga_builtins::GeneratedAnalysisKind::Tran
            }
            crate::xspice::AnalysisType::Noise => {
                crate::device::veriloga_builtins::GeneratedAnalysisKind::Noise
            }
            _ => crate::device::veriloga_builtins::GeneratedAnalysisKind::Dc,
        };
        crate::device::veriloga_builtins::GeneratedEvaluationRequest {
            analysis,
            simparams: self.generated_simulation_parameters,
            evaluation_mode,
        }
    }

    /// Check if all nonlinear devices have converged
    pub fn nonlinear_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        use crate::device::NonlinearDevice;
        #[cfg(feature = "veriloga-builtins-base")]
        let generated_veriloga_converged = self.generated_veriloga_devices.all_converged();
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let generated_veriloga_converged = true;
        #[cfg(feature = "veriloga")]
        let dynamic_veriloga_converged = self.veriloga_devices.all_converged();
        #[cfg(not(feature = "veriloga"))]
        let dynamic_veriloga_converged = true;
        self.diodes.all_converged(criteria)
            && self.bjts.all_converged(criteria)
            && self.mosfets.all_converged(criteria)
            && self.b3soi.all_converged(criteria)
            && self.b3soi_fd.all_converged(criteria)
            && self.b3soi_pd.all_converged(criteria)
            && self.bsim3v3.all_converged(criteria)
            && self.bsim4v8.all_converged(criteria)
            && self.vdmoses.all_converged(criteria)
            && self.jfets.iter().all(|jfet| jfet.is_converged(criteria))
            && self.vswitches.iter().all(|sw| sw.is_converged(criteria))
            && self.iswitches.iter().all(|sw| sw.is_converged(criteria))
            && self.xspice_converged(criteria)
            && dynamic_veriloga_converged
            && generated_veriloga_converged
            && !self.xyce_core_trial_invalid
    }

    /// Return whether the current transient assembly could not evaluate a
    /// physically valid Xyce Core constitutive endpoint.  This is an
    /// assembly-local status, not a persistent device convergence flag.
    #[inline]
    pub(crate) fn xyce_core_trial_invalid(&self) -> bool {
        self.xyce_core_trial_invalid
    }

    /// Whether every behavioral source's linearization still describes the
    /// candidate the solver is holding.
    ///
    /// This re-evaluates each `B` expression at that candidate, so it fails for
    /// the same reasons a stamp does and is classified the same way: an
    /// expression that left the reals at an overshooting iterate is a rejectable
    /// trial, not a refused circuit. Transient asks this question at a candidate
    /// nothing has stamped yet, which is why the classification cannot be left
    /// to the stamping path alone.
    pub fn behavioral_linearizations_converged(
        &mut self,
        solution: &[Value],
        time: Value,
        reltol: Value,
        voltage_abstol: Value,
        current_abstol: Value,
    ) -> Result<bool, StampError> {
        self.behavioral_sources
            .linearizations_converged(solution, time, reltol, voltage_abstol, current_abstol)
            .map_err(behavioral_stamp_error)
    }

    /// [`BehavioralSources::linearize_transient`], failing as a stamp does.
    pub(crate) fn linearize_behavioral_sources(
        &mut self,
        solution: &[Value],
        time: Value,
        judged: Option<crate::device::behavioral::LinearizationTolerances>,
        values: &mut [Value],
        slopes: &mut [Value],
    ) -> Result<bool, StampError> {
        self.behavioral_sources
            .linearize_transient(solution, time, judged, values, slopes)
            .map_err(behavioral_stamp_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::BehavioralVoltageSource;

    #[test]
    fn behavioral_gmin_does_not_follow_junction_continuation() {
        let mut source = BehavioralVoltageSource::new("B1".to_string(), 1, 0, 1, "GMIN")
            .expect("GMIN behavioral expression parses");
        source.set_gmin(2.5e-8);

        let mut circuit = CircuitData::new();
        circuit.behavioral_sources.add_voltage(source);
        circuit.set_semiconductor_junction_gmin(1.0e-3);

        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0]
                .evaluate(&[], 0.0)
                .expect("finite GMIN source"),
            2.5e-8,
            "expression-visible GMIN is the fixed resolved device option, not the active continuation conductance"
        );
    }

    /// **D5 clause 1**, the half `tests/xspice/sync_contract.rs` cannot reach.
    ///
    /// Conservative lockstep says the digital world executes only at analog
    /// timepoints the integrator accepts. Nothing in the event path enforces
    /// that directly — the settle loop drains at whatever bound it is handed,
    /// including a Newton trial's candidate time. What makes the rejected
    /// trial harmless is that the scheduler rides in this snapshot, so a
    /// discarded attempt's event execution is undone with the rest of the
    /// device state.
    ///
    /// That is a one-line entry in a struct with forty fields, and a
    /// refactor that dropped it would leave every existing test passing while
    /// silently breaking D5: a rejected step's events would stay executed.
    /// This is the assertion that fails instead.
    ///
    /// Both snapshot flavours are checked. `transient_trial_state_snapshot` is
    /// the one the transient loop actually takes per attempt; it omits the
    /// fixed reactive stores, and the event queue must *not* be omitted with
    /// them.
    #[test]
    fn xspice_event_queue_survives_the_nonlinear_state_round_trip() {
        use crate::xspice::DigitalValue;

        fn queue_two_events(circuit: &mut CircuitData) {
            let queue = circuit.scheduler.xspice_event_queue.make_mut();
            queue.schedule(
                2.0e-9,
                1,
                "out",
                "u1",
                0,
                crate::xspice::EventValue::Digital(DigitalValue::one()),
            );
            queue.schedule(
                4.0e-9,
                2,
                "out",
                "u2",
                0,
                crate::xspice::EventValue::Digital(DigitalValue::zero()),
            );
        }

        for (label, take_snapshot) in [
            (
                "nonlinear_state_snapshot",
                CircuitData::nonlinear_state_snapshot
                    as fn(&mut CircuitData) -> NonlinearDeviceStateSnapshot,
            ),
            (
                "transient_trial_state_snapshot",
                |circuit: &mut CircuitData| circuit.transient_trial_state_snapshot(),
            ),
        ] {
            let mut circuit = CircuitData::new();
            queue_two_events(&mut circuit);

            let accepted = take_snapshot(&mut circuit);

            // The rejected attempt executes both events.
            circuit
                .scheduler
                .xspice_event_queue
                .make_mut()
                .run_due_events(4.0e-9, |_| {})
                .expect("a queue nothing feeds back into settles");
            assert!(
                circuit.scheduler.xspice_event_queue.is_empty(),
                "{label}: the attempt must actually consume the queue, or this proves nothing"
            );

            circuit.restore_nonlinear_state(accepted);

            assert_eq!(
                circuit.scheduler.xspice_event_queue.len(),
                2,
                "{label}: a rejected step must leave every event pending again"
            );
            assert_eq!(
                circuit.scheduler.xspice_event_queue.next_event_time(),
                Some(2.0e-9),
                "{label}: the restored queue must present the same next event time, \
                 which is what the retry's breakpoint is placed from"
            );
        }
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn generated_simparam_gmin_is_solver_controlled_and_not_rolled_back() {
        let mut circuit = CircuitData::new();
        circuit.set_semiconductor_junction_gmin(1.0e-6);
        let snapshot = circuit.nonlinear_state_snapshot();

        circuit.set_semiconductor_junction_gmin(0.0);
        circuit.restore_nonlinear_state(snapshot);

        assert_eq!(
            circuit.generated_simulation_parameters.get("gmin"),
            Some(0.0)
        );
    }

    #[test]
    fn nonlinear_snapshot_restores_dynamic_inductor_coefficients() {
        let mut circuit = CircuitData::new();
        circuit.inductors.add("lcore".to_string(), 1, 0, 1, 2.0e-3);
        let snapshot = circuit.nonlinear_state_snapshot();

        circuit.inductors.inductances[0] = 7.0e-3;
        circuit.restore_nonlinear_state(snapshot);

        assert_eq!(circuit.inductors.inductances, vec![2.0e-3]);
    }

    #[test]
    fn nonlinear_snapshot_restores_xyce_memristor_equation_mode() {
        let mut circuit = CircuitData::new();
        circuit.set_xyce_memristor_operating_point_mode(false);
        let snapshot = circuit.nonlinear_state_snapshot();

        circuit.set_xyce_memristor_operating_point_mode(true);
        circuit.restore_nonlinear_state(snapshot);

        assert!(!circuit.xyce_memristor_operating_point_mode);
    }

    #[test]
    fn an_ordinary_bias_releases_the_previous_floating_mos_drive() {
        let mut c = CircuitData::new();
        c.mosfets
            .add(crate::device::Mosfet::new_nmos("m".into(), 1, 2, 3, 3));
        c.voltage_sources.add("VD".into(), 1, 3, 1, 0.05);
        c.voltage_sources.add("VG".into(), 3, 2, 2, -1.5);
        c.link_dc_terminal_drives();
        let large = [1e18; 3];
        let ordinary = [1.05, 2.5, 1.];
        let held = |c: &CircuitData| c.mosfets.devices[0].held_branch_voltages_at(&large);
        c.hold_dc_terminal_drives(&large, |_, v| v);
        assert_eq!(held(&c), Some([1.5, 0.05, 0.]));
        c.hold_dc_terminal_drives(&ordinary, |_, _| panic!("unneeded source lookup"));
        assert_eq!(held(&c), None);
        c.hold_dc_terminal_drives(&large, |_, v| v * 2.);
        assert_eq!(held(&c), Some([3., 0.1, 0.]));
        c.release_dc_terminal_drives();
        assert_eq!(held(&c), None);
    }

    #[test]
    fn nonlinear_snapshot_restores_compact_classic_mos_state() {
        let mut circuit = CircuitData::new();
        circuit.mosfets.add(crate::device::Mosfet::new_nmos(
            "m1".to_string(),
            1,
            2,
            0,
            0,
        ));
        let expected = circuit.mosfets.nonlinear_state_snapshot();
        let snapshot = circuit.nonlinear_state_snapshot();

        circuit.mosfets.devices[0].set_junction_gmin(3.0e-6);
        circuit.mosfets.update_all(&[1.0, 2.0]);
        assert_ne!(circuit.mosfets.nonlinear_state_snapshot(), expected);

        circuit.restore_nonlinear_state(snapshot);

        assert_eq!(circuit.mosfets.nonlinear_state_snapshot(), expected);
        assert_eq!(circuit.mosfets.devices[0].name, "m1");
    }

    #[test]
    fn classic_mos_only_transient_capability_is_fail_closed() {
        let mut circuit = CircuitData::new();
        assert!(!circuit.has_classic_mos_only_transient_nonlinearity());

        circuit.mosfets.add(crate::device::Mosfet::new_nmos(
            "m1".to_string(),
            1,
            2,
            0,
            0,
        ));
        assert!(circuit.has_classic_mos_only_transient_nonlinearity());
        assert!(circuit.has_repeatable_classic_mos_transient_load());

        circuit
            .diodes
            .add(crate::device::Diode::new("d1".to_string(), 1, 0));
        assert!(!circuit.has_classic_mos_only_transient_nonlinearity());
        assert!(!circuit.has_repeatable_classic_mos_transient_load());

        let mut with_inductor = CircuitData::new();
        with_inductor.mosfets.add(crate::device::Mosfet::new_nmos(
            "m1".to_string(),
            1,
            2,
            0,
            0,
        ));
        with_inductor
            .inductors
            .add("l1".to_string(), 1, 0, 1, 1.0e-3);
        assert!(with_inductor.has_classic_mos_only_transient_nonlinearity());
        assert!(!with_inductor.has_repeatable_classic_mos_transient_load());
    }

    #[test]
    fn diode_only_transient_base_capability_is_fail_closed() {
        let mut circuit = CircuitData::new();
        assert!(!circuit.has_repeatable_diode_transient_load());

        circuit
            .diodes
            .add(crate::device::Diode::new("d1".to_string(), 1, 0));
        assert!(circuit.has_repeatable_diode_transient_load());

        circuit.mosfets.add(crate::device::Mosfet::new_nmos(
            "m1".to_string(),
            1,
            2,
            0,
            0,
        ));
        assert!(!circuit.has_repeatable_diode_transient_load());

        let mut with_inductor = CircuitData::new();
        with_inductor
            .diodes
            .add(crate::device::Diode::new("d1".to_string(), 1, 0));
        with_inductor
            .inductors
            .add("l1".to_string(), 1, 0, 1, 1.0e-3);
        assert!(!with_inductor.has_repeatable_diode_transient_load());
    }

    /// The one-pass load evaluates no Verilog-A instance, and only a circuit
    /// with that load takes quiet steps. One with a module takes neither, be
    /// the module linear: every step of it starts from an image of the
    /// instances and evaluates them.
    #[cfg(feature = "veriloga")]
    #[test]
    fn a_circuit_with_a_linear_module_has_no_one_pass_load() {
        let mut circuit = CircuitData::new();
        circuit
            .diodes
            .add(crate::device::Diode::new("d1".to_string(), 1, 0));
        assert!(circuit.has_network_transient_load());

        let report = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(
                "module conduct(p, n); inout p, n; electrical p, n;
                 analog I(p, n) <+ 1.0e-3 * V(p, n); endmodule",
                None,
            )
            .unwrap();
        circuit.add_veriloga_device(
            rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
                "x1",
                report.model,
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap(),
        );
        assert!(!circuit.has_network_transient_load());
    }

    #[test]
    fn nonlinear_snapshot_restores_compact_diode_state() {
        let mut circuit = CircuitData::new();
        circuit
            .diodes
            .add(crate::device::Diode::new("d1".to_string(), 1, 0));
        let expected = circuit.diodes.nonlinear_state_snapshot();
        let snapshot = circuit.nonlinear_state_snapshot();

        circuit.diodes.devices[0].set_junction_gmin(4.0e-6);
        circuit.diodes.update_all(&[0.7]);
        assert_ne!(circuit.diodes.nonlinear_state_snapshot(), expected);

        circuit.restore_nonlinear_state(snapshot);

        assert_eq!(circuit.diodes.nonlinear_state_snapshot(), expected);
        assert_eq!(circuit.diodes.devices[0].name, "d1");
    }

    #[test]
    fn time_only_behavioral_source_does_not_make_circuit_nonlinear() {
        let mut circuit = CircuitData::new();
        circuit.behavioral_sources.add_voltage(
            BehavioralVoltageSource::new("B1".to_string(), 1, 0, 1, "time")
                .expect("time-only behavioral source parses"),
        );

        assert!(!circuit.has_nonlinear_devices());
    }

    #[test]
    fn solution_dependent_behavioral_source_makes_circuit_nonlinear() {
        let mut circuit = CircuitData::new();
        circuit.behavioral_sources.add_voltage(
            BehavioralVoltageSource::new("B1".to_string(), 1, 0, 1, "V(1)*V(1)")
                .expect("solution-dependent behavioral source parses"),
        );

        assert!(circuit.has_nonlinear_devices());
    }

    /// The generated route's half of the three-route classification table.
    ///
    /// The interpreter's rows are pinned in `rspice-veriloga`'s
    /// `every_shared_producer_splits_a_refusal_the_same_way_for_every_route`;
    /// these are the same rows as the generated adapter reports them, and they
    /// must agree. A generated `Integer` refusal now carries the producer's own
    /// answer rather than being classified here by guesswork, and the stamper's
    /// finiteness audit is a rejectable trial for the same reason a runtime
    /// module's `ln(V(p,n)+0.1)` is.
    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn the_generated_route_classifies_a_refusal_as_the_interpreter_does() {
        use crate::device::StampError;
        use rspice_veriloga_runtime::{GeneratedEvaluationError, GeneratedVerilogAEvaluationError};

        let classify = |source: GeneratedEvaluationError| {
            generated_veriloga_stamp_error(GeneratedVerilogAEvaluationError {
                instance_name: "x1".to_string(),
                model_name: "m",
                source,
            })
        };

        for (source, rejectable) in [
            (
                GeneratedEvaluationError::NonFiniteContribution {
                    target: "Jacobian entry",
                },
                true,
            ),
            (
                GeneratedEvaluationError::Integer {
                    reason: "conversion requires a finite value",
                    non_finite: true,
                },
                true,
            ),
            (
                GeneratedEvaluationError::Integer {
                    reason: "conversion rounds outside the signed 32-bit range",
                    non_finite: false,
                },
                false,
            ),
            (
                GeneratedEvaluationError::Integer {
                    reason: "division by zero",
                    non_finite: false,
                },
                false,
            ),
            (
                GeneratedEvaluationError::SimulationParameter { name: "gmin" },
                false,
            ),
            // A non-finite crossing expression belongs to the iterate; a
            // direction outside -1, 0 and 1 belongs to the module.
            (
                GeneratedEvaluationError::EventControl {
                    operator: "last_crossing",
                    slot: 0,
                    source:
                        rspice_veriloga_runtime::GeneratedEventControlError::NonFiniteExpression,
                },
                true,
            ),
            (
                GeneratedEvaluationError::EventControl {
                    operator: "last_crossing",
                    slot: 0,
                    source: rspice_veriloga_runtime::GeneratedEventControlError::InvalidLastCrossingDirection,
                },
                false,
            ),
        ] {
            let rendered = format!("{source}");
            let error = classify(source);
            assert_eq!(
                matches!(error, StampError::NonFiniteTrial(_)),
                rejectable,
                "{rendered}: {error}"
            );
            if let StampError::NonFiniteTrial(trial) = &error {
                assert_eq!(trial.instance, "x1");
            }
        }
    }
}
