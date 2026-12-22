//! Portable accepted state of an enrolled analog/bridge participant. The
//! coordinator owns the HDL values; views are rebuilt from it during restore.
use super::*;
use crate::xspice::verilog::store::checkpoint::fingerprint;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct ParticipantCheckpointLimits {
    pub max_analog_words: usize,
    pub max_items: usize,
}
impl Default for ParticipantCheckpointLimits {
    fn default() -> Self {
        Self {
            max_analog_words: 16_777_216,
            max_items: 1_048_576,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[doc(hidden)]
pub struct ParticipantCheckpoint {
    version: u32,
    topology: [u8; 32],
    // Instance, model, source digest and resolved parameter/state shape.
    analog_identity: [String; 4],
    analog: Vec<u64>,
    inputs: SolverInputsImage,
    time: u64,
    tick: u64,
    adc_voltages: Vec<u64>,
    adc_decisions: Vec<Option<u8>>,
    adc_transitions: Vec<Option<u64>>,
    probes: Vec<Option<u64>>,
    adc_history: Vec<HistoryImage>,
    dac_history: Vec<HistoryImage>,
    /// One entry per converted event port, in port order.
    port_history: Vec<HistoryImage>,
    /// The last accepted edge of one of the module's own drives, which a
    /// failure just after the resume point names; absent before any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drive_edge: Option<DriveEdgeSection>,
}

/// The drive edge section, tagged with its own version: the drive (0 for a
/// D/A bridge, 1 for a discrete read) and its index, the edge time's bits,
/// and the values before and after as the diagnostic spells them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DriveEdgeSection {
    version: u32,
    drive: (u8, u64),
    time: u64,
    before: String,
    after: String,
}

const DRIVE_EDGE_SECTION_VERSION: u32 = 1;

impl DriveEdgeSection {
    fn capture(edge: &super::drive_edges::DriveEdge) -> Self {
        let drive = match edge.drive {
            super::drive_edges::Drive::Bridge(index) => (0, index as u64),
            super::drive_edges::Drive::Read(index) => (1, index as u64),
        };
        Self {
            version: DRIVE_EDGE_SECTION_VERSION,
            drive,
            time: edge.time.to_bits(),
            before: edge.before.clone(),
            after: edge.after.clone(),
        }
    }

    /// The edge, refused when this build cannot read the section, it names a
    /// drive the module does not have, or it lies after the accepted time.
    fn restore(
        &self,
        (bridges, reads): (usize, usize),
        accepted: f64,
    ) -> Result<super::drive_edges::DriveEdge, String> {
        let refused = || "participant checkpoint drive edge section is not readable".to_string();
        if self.version != DRIVE_EDGE_SECTION_VERSION || self.before.len() + self.after.len() > 256
        {
            return Err(refused());
        }
        let index = usize::try_from(self.drive.1).map_err(|_| refused())?;
        let drive = match self.drive.0 {
            0 if index < bridges => super::drive_edges::Drive::Bridge(index),
            1 if index < reads => super::drive_edges::Drive::Read(index),
            _ => return Err(refused()),
        };
        let time = f64::from_bits(self.time);
        if !time.is_finite() || time <= 0.0 || time > accepted {
            return Err(refused());
        }
        Ok(super::drive_edges::DriveEdge {
            drive,
            time,
            before: self.before.clone(),
            after: self.after.clone(),
        })
    }
}

/// Version 2 added `port_history`: a loop closed through a shared converter is
/// counted, and an interval leaving a stepped converted output is recognized,
/// from those entries, so a resume without them would forget both.
const PARTICIPANT_CHECKPOINT_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SolverInputsImage {
    analysis: u8,
    phase: u8,
    initial: bool,
    final_step: bool,
    time: u64,
    timestep: u64,
    integration: [u64; 5],
    state_integration: [u64; 5],
}

fn coefficients_image(value: IntegrationCoefficients) -> [u64; 5] {
    [
        u64::from(value.active),
        value.derivative_scale.to_bits(),
        value.previous_value_scale.to_bits(),
        value.older_value_scale.to_bits(),
        value.previous_derivative_scale.to_bits(),
    ]
}
fn coefficients(words: [u64; 5]) -> Result<IntegrationCoefficients, String> {
    if words[0] > 1 {
        return Err("invalid checkpoint integration activity flag".into());
    }
    let value = IntegrationCoefficients {
        active: words[0] == 1,
        derivative_scale: f64::from_bits(words[1]),
        previous_value_scale: f64::from_bits(words[2]),
        older_value_scale: f64::from_bits(words[3]),
        previous_derivative_scale: f64::from_bits(words[4]),
    };
    value.validate().map_err(|e| e.to_string())?;
    Ok(value)
}

impl SolverInputsImage {
    fn capture(value: AnalogSolverInputs) -> Self {
        Self {
            analysis: value.analysis,
            phase: value.phase as u8,
            initial: value.initial_step,
            final_step: value.final_step,
            time: value.time_seconds.to_bits(),
            timestep: value.timestep_seconds.to_bits(),
            integration: coefficients_image(value.integration),
            state_integration: coefficients_image(value.state_integration),
        }
    }
    fn restore(&self, time: f64) -> Result<AnalogSolverInputs, String> {
        // Other physical analyses have separate initialization/linearization
        // contracts. This image represents an accepted transient timepoint.
        if self.analysis != 2 || self.phase != 0 || f64::from_bits(self.time) != time {
            return Err("participant checkpoint is not an accepted transient point".into());
        }
        let dt = f64::from_bits(self.timestep);
        if !dt.is_finite() || dt < 0.0 {
            return Err("invalid participant checkpoint timestep".into());
        }
        let integration = coefficients(self.integration)?;
        let state_integration = coefficients(self.state_integration)?;
        if integration.active != state_integration.active {
            return Err("checkpoint integration rules disagree on activity".into());
        }
        Ok(AnalogSolverInputs {
            analysis: 2,
            phase: rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
            initial_step: self.initial,
            final_step: self.final_step,
            time_seconds: f64::from_bits(self.time),
            timestep_seconds: dt,
            integration,
            state_integration,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryImage {
    run: u32,
    recent: u16,
    filled: u32,
}
impl HistoryImage {
    fn capture(value: &BoundaryNetHistory) -> Self {
        Self {
            run: value.run,
            recent: value.recent,
            filled: value.filled,
        }
    }
    fn restore(self) -> Result<BoundaryNetHistory, String> {
        if self.filled == 0
            || self.filled > BOUNDARY_VALUE_HISTORY
            || self.run > MAX_CONSECUTIVE_BOUNDARY_FLIPS
            || (self.filled < BOUNDARY_VALUE_HISTORY
                && u32::from(self.recent) >> (self.filled * 2) != 0)
        {
            return Err("invalid checkpoint boundary history".into());
        }
        Ok(BoundaryNetHistory {
            run: self.run,
            recent: self.recent,
            filled: self.filled,
        })
    }
}

fn decision(value: u8) -> Result<FourStateBit, String> {
    match value {
        0 => Ok(FourStateBit::Zero),
        1 => Ok(FourStateBit::One),
        2 => Ok(FourStateBit::Unknown),
        _ => Err("invalid checkpoint ADC decision".into()),
    }
}

impl MixedSignalHost {
    /// Whether `held` is the accepted time this instance has once the circuit
    /// has accepted `circuit`. An instance that is only a view of the shared
    /// store takes no trial past time zero ([`Self::is_view_only`]) and rests
    /// there; the circuit's first instance takes every trial even so.
    fn rests_at(&self, held: f64, circuit: f64) -> bool {
        held == circuit || (held == 0.0 && self.is_view_only())
    }

    #[doc(hidden)]
    pub fn validate_participant_checkpoint_boundary(&self, time: f64) -> Result<(), String> {
        self.require_idle("capture a circuit participant")
            .map_err(|e| e.to_string())?;
        if !self.state.started || !self.rests_at(self.state.accepted_time, time) {
            return Err("participant and circuit accepted times differ".into());
        }
        Ok(())
    }

    pub(in crate::xspice::verilog::mixed) fn participant_topology(
        &self,
    ) -> Result<[u8; 32], String> {
        let adc: Vec<_> = self
            .state
            .bridges
            .adc
            .iter()
            .map(|b| {
                (
                    b.signal,
                    b.bit,
                    &b.signal_name,
                    (b.positive, b.negative),
                    (b.low.to_bits(), b.high.to_bits()),
                    b.root_only,
                    match b.threshold_behavior {
                        crate::xspice::AnalogThresholdBehavior::Hysteresis => 0u8,
                        crate::xspice::AnalogThresholdBehavior::UnknownBand => 1,
                    },
                    &b.converter_input,
                )
            })
            .collect();
        let dac: Vec<_> = self
            .state
            .bridges
            .dac
            .iter()
            .map(|b| {
                (
                    b.signal,
                    b.bit,
                    &b.signal_name,
                    (b.positive, b.negative),
                    [b.low.to_bits(), b.high.to_bits(), b.resistance.to_bits()],
                )
            })
            .collect();
        let probes: Vec<_> = self
            .analog_probes
            .iter()
            .map(|probe| match probe {
                AnalogProbeWiring::Solution {
                    positive,
                    negative,
                    scale,
                } => (0u8, (*positive, *negative), scale.to_bits(), None),
                AnalogProbeWiring::Variable { name, retained } => {
                    (1u8, (0, 0), 0, Some((name, *retained)))
                }
                // Bound before any analysis, so a checkpoint never sees one.
                AnalogProbeWiring::External { path, flow, .. } => {
                    (2u8, (0, 0), 0, Some((path, *flow)))
                }
            })
            .collect();
        let inputs: Vec<_> = self
            .discrete_inputs
            .iter()
            .map(|i| {
                (
                    i.signal,
                    i.variable,
                    i.validity,
                    i.selection,
                    i.signed,
                    i.real,
                    &i.name,
                )
            })
            .collect();
        let buses: Vec<_> = self
            .boundary_buses
            .iter()
            .map(|b| (&b.name, b.msb, b.lsb, &b.members))
            .collect();
        let ports: Vec<_> = self
            .event_ports
            .iter()
            .map(|p| {
                (
            p.signal, p.bit, p.node, match p.direction {
                rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Input => 0u8,
                rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Output => 1,
                rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection::Inout => 2,
            }, p.trace_node,
        )
            })
            .collect();
        let terminals: Vec<_> = (0..self.analog.num_terminals())
            .map(|i| self.analog.node_for_terminal(i))
            .collect();
        fingerprint(&(
            1u32,
            &self.instance,
            &self.source_digest,
            self.state.digital.plan().content_identity,
            self.resolution.seconds_per_tick().to_bits(),
            self.analog_step_floor.to_bits(),
            (adc, dac, probes, inputs),
            (buses, ports, &self.event_nodes, terminals),
        ))
    }

    fn converted_port_count(&self) -> usize {
        self.event_ports
            .iter()
            .filter(|port| port.converted_bit().is_some())
            .count()
    }

    fn participant_budget(
        &self,
        image: &ParticipantCheckpoint,
        limits: ParticipantCheckpointLimits,
    ) -> Result<(), String> {
        if image.analog.len() > limits.max_analog_words {
            return Err("analog checkpoint word limit exceeded".into());
        }
        let sizes = [
            image.adc_voltages.len(),
            image.adc_decisions.len(),
            image.adc_transitions.len(),
            image.probes.len(),
            image.adc_history.len(),
            image.dac_history.len(),
            image.port_history.len(),
        ];
        let adc = self.state.bridges.adc.len();
        if sizes
            != [
                adc,
                adc,
                adc,
                self.analog_probes.len(),
                adc,
                self.state.bridges.dac.len(),
                self.converted_port_count(),
            ]
        {
            return Err("participant checkpoint boundary dimensions differ".into());
        }
        sizes
            .into_iter()
            .try_fold(0usize, |n, size| {
                n.checked_add(size).filter(|n| *n <= limits.max_items)
            })
            .ok_or("participant checkpoint item limit exceeded")?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn participant_checkpoint(
        &self,
        limits: ParticipantCheckpointLimits,
    ) -> Result<ParticipantCheckpoint, String> {
        self.require_idle("capture a circuit participant")
            .map_err(|e| e.to_string())?;
        if !self.state.digital.is_view()
            || self.standalone.is_some()
            || !self.digital_started
            || !self.state.started
        {
            return Err("participant capture requires an accepted circuit-owned module".into());
        }
        let analog = self.analog.checkpoint_state().map_err(|e| e.to_string())?;
        let image = ParticipantCheckpoint {
            version: PARTICIPANT_CHECKPOINT_VERSION,
            topology: self.participant_topology()?,
            analog_identity: [
                analog.instance_name.to_string(),
                analog.model_name.to_string(),
                analog.source_digest.to_string(),
                analog.shape_identity.to_string(),
            ],
            analog: analog.to_words(),
            inputs: SolverInputsImage::capture(self.analog_inputs),
            time: self.state.accepted_time.to_bits(),
            tick: self.state.accepted_tick,
            adc_voltages: self
                .state
                .accepted_adc_voltages
                .iter()
                .map(|v| v.to_bits())
                .collect(),
            adc_decisions: self
                .state
                .accepted_adc_decisions
                .iter()
                .map(|v| v.map(|v| BoundaryNetHistory::code(v) as u8))
                .collect(),
            adc_transitions: self
                .state
                .accepted_adc_transition_times
                .iter()
                .map(|v| v.map(f64::to_bits))
                .collect(),
            probes: self
                .state
                .accepted_probe_values
                .iter()
                .map(|v| v.map(f64::to_bits))
                .collect(),
            adc_history: self
                .state
                .adc_history
                .iter()
                .map(HistoryImage::capture)
                .collect(),
            dac_history: self
                .state
                .dac_history
                .iter()
                .map(HistoryImage::capture)
                .collect(),
            port_history: self
                .event_ports
                .iter()
                .zip(&self.state.port_history)
                .filter(|(port, _)| port.converted_bit().is_some())
                .map(|(_, history)| HistoryImage::capture(history))
                .collect(),
            drive_edge: self
                .state
                .accepted_drive_edge
                .as_ref()
                .map(DriveEdgeSection::capture),
        };
        self.participant_budget(&image, limits)?;
        image.inputs.restore(self.state.accepted_time)?;
        Ok(image)
    }

    /// The state `image` captured of the analog half, checked against this
    /// module's.
    fn analog_checkpoint(
        &self,
        image: &ParticipantCheckpoint,
    ) -> Result<VerilogADeviceCheckpoint, String> {
        let [instance, model, source, shape] = &image.analog_identity;
        let analog = VerilogADeviceCheckpoint::from_words(
            instance.as_str().into(),
            model.as_str().into(),
            source.as_str().into(),
            shape.as_str().into(),
            &image.analog,
        )?;
        self.analog
            .validate_checkpoint_state(&analog)
            .map_err(|e| e.to_string())?;
        Ok(analog)
    }

    /// A copy whose analog half is in the state `image` captured, to measure
    /// it there. The copy's digital half is this module's, and the files the
    /// image names are left alone.
    pub(crate) fn measured_at_checkpoint(
        &self,
        image: &ParticipantCheckpoint,
    ) -> Result<Self, String> {
        let analog = self.analog_checkpoint(image)?;
        let mut copy = self.clone();
        copy.analog
            .make_mut()
            .apply_validated_checkpoint_state(&analog);
        Ok(copy)
    }

    /// Validate and construct without modifying either the receiving participant
    /// or the coordinator. The outer circuit must also authenticate its complete
    /// solver topology, temperature/configuration and source include identities.
    #[doc(hidden)]
    pub fn restored_participant_checkpoint(
        &self,
        image: &ParticipantCheckpoint,
        coordinator: &MixedDigitalCoordinator,
        limits: ParticipantCheckpointLimits,
    ) -> Result<Self, String> {
        self.require_idle("restore a circuit participant")
            .map_err(|e| e.to_string())?;
        if !self.state.digital.is_view() || self.standalone.is_some() {
            return Err("participant restore requires a circuit-owned module".into());
        }
        if image.version != PARTICIPANT_CHECKPOINT_VERSION
            || image.topology != self.participant_topology()?
        {
            return Err("participant checkpoint source, topology or time policy differs".into());
        }
        self.participant_budget(image, limits)?;
        let time = f64::from_bits(image.time);
        let circuit_time = coordinator
            .accepted_seconds()
            .filter(|&circuit| self.rests_at(time, circuit))
            .ok_or("participant and coordinator accepted times differ")?;
        let tick =
            hdl_tick(time, |at| at.floor_tick(self.resolution)).map_err(|e| e.to_string())?;
        if tick != image.tick {
            return Err("participant checkpoint accepted tick differs".into());
        }
        let inputs = image.inputs.restore(time)?;
        let analog = self.analog_checkpoint(image)?;
        if analog.accepted.time != time {
            return Err("analog and participant accepted times differ".into());
        }
        let mut restored = self.clone();
        restored.state.digital = MixedCell::new(coordinator.checkpoint_view(
            &self.instance,
            Arc::clone(self.state.digital.plan()),
            circuit_time,
        )?);
        restored.state.accepted_adc_voltages = image
            .adc_voltages
            .iter()
            .map(|v| f64::from_bits(*v))
            .collect();
        if restored
            .state
            .accepted_adc_voltages
            .iter()
            .any(|v| !v.is_finite())
        {
            return Err("non-finite accepted ADC voltage".into());
        }
        restored.state.accepted_adc_decisions = image
            .adc_decisions
            .iter()
            .map(|v| v.map(decision).transpose())
            .collect::<Result<_, _>>()?;
        restored.state.accepted_adc_transition_times = image
            .adc_transitions
            .iter()
            .map(|v| v.map(f64::from_bits))
            .collect();
        if restored
            .state
            .accepted_adc_transition_times
            .iter()
            .flatten()
            .any(|v| !v.is_finite() || *v < 0.0 || *v > time)
        {
            return Err("invalid accepted ADC transition time".into());
        }
        restored.state.accepted_probe_values =
            image.probes.iter().map(|v| v.map(f64::from_bits)).collect();
        // Variable probes may be unavailable until demanded by a process. A
        // present sample must still be a finite accepted analog quantity.
        if restored
            .state
            .accepted_probe_values
            .iter()
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Err("non-finite accepted analog probe".into());
        }
        restored.state.adc_history = image
            .adc_history
            .iter()
            .map(|v| v.restore())
            .collect::<Result<_, _>>()?;
        restored.state.dac_history = image
            .dac_history
            .iter()
            .map(|v| v.restore())
            .collect::<Result<_, _>>()?;
        for (index, (bridge, history)) in restored
            .state
            .bridges
            .adc
            .iter()
            .zip(&restored.state.adc_history)
            .enumerate()
        {
            let bit = if bridge.root_only {
                restored.state.accepted_adc_decisions[index].unwrap_or(FourStateBit::Unknown)
            } else {
                restored
                    .state
                    .digital
                    .read(bridge.driven_signal())
                    .ok_or("missing ADC signal")?
                    .bit(bridge.bit)
            };
            if history.recent & 3 != BoundaryNetHistory::code(bit) {
                return Err(
                    "ADC checkpoint history differs from restored decision or signal".into(),
                );
            }
        }
        for (bridge, history) in restored
            .state
            .bridges
            .dac
            .iter()
            .zip(&restored.state.dac_history)
        {
            let bit = restored
                .state
                .digital
                .read(bridge.signal)
                .ok_or("missing DAC signal")?
                .bit(bridge.bit);
            if history.recent & 3 != BoundaryNetHistory::code(bit) {
                return Err("DAC checkpoint history differs from restored signal".into());
            }
        }
        let mut port_images = image.port_history.iter();
        restored.state.port_history = Vec::with_capacity(restored.event_ports.len());
        for port in &restored.event_ports {
            let history = match port.converted_bit() {
                Some((bit, _)) => {
                    let history = port_images
                        .next()
                        .ok_or("participant checkpoint boundary dimensions differ")?
                        .restore()?;
                    let bit = restored
                        .state
                        .digital
                        .read(port.signal)
                        .ok_or("missing converted port signal")?
                        .bit(bit);
                    if history.recent & 3 != BoundaryNetHistory::code(bit) {
                        return Err(
                            "converted port checkpoint history differs from restored signal".into(),
                        );
                    }
                    history
                }
                None => BoundaryNetHistory::default(),
            };
            restored.state.port_history.push(history);
        }
        let device = restored.analog.make_mut();
        device.apply_validated_checkpoint_state(&analog);
        device
            .restore_checkpoint_files(&analog)
            .map_err(|error| error.to_string())?;
        restored
            .apply_analog_inputs(inputs)
            .map_err(|e| e.to_string())?;
        restored.analog_inputs = inputs;
        restored.state.accepted_time = time;
        restored.state.accepted_tick = tick;
        restored.state.started = true;
        restored.state.accepted_steps_sampled_holds = false;
        restored.state.accepted_drive_edge = image
            .drive_edge
            .as_ref()
            .map(|section| {
                section.restore(
                    (
                        restored.state.bridges.dac.len(),
                        restored.discrete_inputs.len(),
                    ),
                    time,
                )
            })
            .transpose()?;
        restored.state.initial_digital = None;
        restored.digital_started = true;
        restored.scratch = TrialScratch::default();
        Ok(restored)
    }

    /// Refuse a restored participant whose analog block holds a discrete
    /// input the digital state restored beside it does not give.
    ///
    /// A small-signal analysis around a checkpoint's state reads the analog
    /// block's own input slots, which hold exactly the values the accepted
    /// solution used, and the view is the digital half the same image
    /// restored. So this cross-checks the image against itself, where the
    /// view determines a slot:
    /// - an analog event body's read, and a real a code model samples off the
    ///   analog solution, see the value the accepted point settled to, which
    ///   is the view's;
    /// - every other read takes its left limit, the value before the accepted
    ///   point's digital activity ([`DiscreteAnalogInput::reads_left_limit`]),
    ///   so it is checked only where the boundary histories show that every
    ///   bit it reads held still across the accepted point;
    /// - an edge flag is that activity itself, which the view does not hold.
    #[doc(hidden)]
    pub fn restored_discrete_input_refusal(&self) -> Option<crate::UnsupportedCapabilityError> {
        let input = self.discrete_inputs.iter().find(|input| {
            if input.edge.is_some() || (input.reads_left_limit() && !self.read_held_still(input)) {
                return false;
            }
            let expected = DiscreteAnalogInput::lanes(read_discrete_input(&self.state, input));
            [input.variable, input.validity]
                .into_iter()
                .zip(expected)
                .any(|(slot, expected)| {
                    self.analog.discrete_state_value(slot).map(f64::to_bits)
                        != Some(expected.to_bits())
                })
        })?;
        let held = [input.variable, input.validity]
            .map(|slot| self.analog.discrete_state_value(slot).unwrap_or(f64::NAN));
        let restored = DiscreteAnalogInput::lanes(read_discrete_input(&self.state, input));
        Some(
            crate::UnsupportedCapabilityError::new(
                "analysis.small_signal.checkpoint_inconsistent",
                format!(
                    "the checkpoint's analog state for instance `{}` reads `{}` as {} (valid \
                     {}), and the digital state it restores gives {} (valid {}): the image is \
                     not one accepted state, so no analysis linearizes around it",
                    self.instance, input.name, held[0], held[1], restored[0], restored[1]
                ),
            )
            .for_instance(self.instance.clone()),
        )
    }

    /// Whether every bit `input` reads is a boundary bit whose accepted
    /// history shows it held still across the accepted point, so that its
    /// left limit there is the value the restored view holds.
    fn read_held_still(&self, input: &DiscreteAnalogInput) -> bool {
        if self.state.digital.is_real(input.signal) {
            return false;
        }
        let (lsb, width) = match input.selection {
            Some(AnalogSelection::Bits { lsb, width, .. }) => (lsb, width),
            None | Some(AnalogSelection::Clog2) => match self.state.digital.read(input.signal) {
                Some(value) => (0, value.width()),
                None => return false,
            },
        };
        (0..width).all(|offset| {
            lsb.checked_add(i64::from(offset))
                .and_then(|bit| u32::try_from(bit).ok())
                .is_some_and(|bit| self.boundary_bit_held_still(input.signal, bit))
        })
    }

    /// Whether `bit` of `signal` is a D/A, A/D or converted-port bit whose two
    /// newest accepted values, before and after the accepted point, agree.
    fn boundary_bit_held_still(&self, signal: DigitalSignalId, bit: u32) -> bool {
        let still = |history: &BoundaryNetHistory| {
            history.filled >= 2 && (history.recent ^ (history.recent >> 2)) & 0b11 == 0
        };
        let state = &self.state;
        state
            .bridges
            .dac
            .iter()
            .zip(&state.dac_history)
            .any(|(bridge, history)| bridge.signal == signal && bridge.bit == bit && still(history))
            || state
                .bridges
                .adc
                .iter()
                .zip(&state.adc_history)
                .any(|(bridge, history)| {
                    bridge.signal == Some(signal) && bridge.bit == bit && still(history)
                })
            || self
                .event_ports
                .iter()
                .zip(&state.port_history)
                .any(|(port, history)| {
                    port.signal == signal
                        && port
                            .converted_bit()
                            .is_some_and(|(converted, _)| converted == bit)
                        && still(history)
                })
    }
}

#[cfg(test)]
mod tests;
