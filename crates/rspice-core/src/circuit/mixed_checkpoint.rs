//! The discrete and mixed-model part of an accepted circuit checkpoint.
//! The outer transient format authenticates sources/configuration and restores
//! native devices, the solution and the step controller alongside this image.
use super::CircuitData;
use crate::xspice::event_checkpoint::{EventCheckpointLimits, XspiceEventCheckpoint};
use crate::xspice::instance_checkpoint::{InstanceCheckpointLimits, InstanceRuntimeCheckpoint};
#[cfg(feature = "veriloga")]
use crate::xspice::verilog::coordinator_checkpoint::CoordinatorCheckpoint;
#[cfg(feature = "veriloga")]
use crate::xspice::verilog::host::checkpoint::HostCheckpointLimits;
#[cfg(feature = "veriloga")]
use crate::xspice::verilog::participant_checkpoint::{
    ParticipantCheckpoint, ParticipantCheckpointLimits,
};
#[cfg(feature = "veriloga")]
use crate::xspice::verilog::{MixedDigitalCoordinator, MixedSignalHost};
use crate::xspice::{
    SharedXspiceEventQueue, SharedXspiceEventValues, SharedXspiceInstance, XspiceEventInputs,
};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

/// Change with incompatible native context, dispatch or coupled restore semantics.
/// The outer resolved simulation identity binds this alongside source identity.
#[cfg(feature = "veriloga")]
pub(crate) const MIXED_RUNTIME_CHECKPOINT_ABI: u32 = 1;

#[derive(Clone, Copy)]
pub(crate) struct MixedCheckpointLimits {
    pub max_bytes: usize,
    pub max_instances: usize,
    #[cfg(feature = "veriloga")]
    pub host: HostCheckpointLimits,
    #[cfg(feature = "veriloga")]
    pub participant: ParticipantCheckpointLimits,
    pub instance: InstanceCheckpointLimits,
    pub events: EventCheckpointLimits,
}
impl Default for MixedCheckpointLimits {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_instances: 1_048_576,
            #[cfg(feature = "veriloga")]
            host: Default::default(),
            #[cfg(feature = "veriloga")]
            participant: Default::default(),
            instance: Default::default(),
            events: Default::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixedCircuitCheckpoint {
    version: u32,
    time: u64,
    num_nodes: usize,
    matrix_size: usize,
    #[cfg(feature = "veriloga")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinator: Option<CoordinatorCheckpoint>,
    #[cfg(feature = "veriloga")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    participants: Vec<ParticipantCheckpoint>,
    instances: Vec<InstanceRuntimeCheckpoint>,
    events: XspiceEventCheckpoint,
}

/// Prepared replacements own no mutable references to the receiving circuit.
/// The caller installs them only after every other transient component validates.
pub(crate) struct RestoredMixedCircuit {
    #[cfg(feature = "veriloga")]
    coordinator: Option<MixedDigitalCoordinator>,
    #[cfg(feature = "veriloga")]
    participants: Vec<MixedSignalHost>,
    instances: Vec<SharedXspiceInstance>,
    queue: SharedXspiceEventQueue,
    values: SharedXspiceEventValues,
}
impl RestoredMixedCircuit {
    pub(crate) fn install(self, circuit: &mut CircuitData) {
        #[cfg(feature = "veriloga")]
        {
            circuit.scheduler.mixed_digital_coordinator = self.coordinator;
            circuit.mixed_signal_hosts = self.participants;
        }
        circuit.xspice_instances = self.instances.into();
        circuit.scheduler.xspice_event_queue = self.queue;
        circuit.scheduler.xspice_event_values = self.values;
        #[cfg(feature = "veriloga")]
        circuit.scheduler.ledgers.clear();
        circuit.invalidate_xspice_event_dispatch();
        circuit.xspice_touched_digital_nodes.clear();
        circuit.xspice_touched_real_nodes.clear();
        circuit.xspice_dispatch_pending.clear();
        circuit.xspice_dispatch_next_pending.clear();
        circuit.xspice_output_iterates = Default::default();
        circuit.xspice_evaluation_warning = None;
    }
}

/// Counts canonical encoded bytes without allocating another copy of an image.
struct ByteBudget(usize);
impl Write for ByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.checked_sub(bytes.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "mixed checkpoint byte limit exceeded",
            )
        })?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl ByteBudget {
    fn account(&mut self, value: &impl Serialize) -> Result<(), String> {
        serde_json::to_writer(self, value).map_err(|error| error.to_string())
    }
}

fn count_instances(circuit: &CircuitData, limits: MixedCheckpointLimits) -> Result<(), String> {
    let count = circuit.xspice_instances.len();
    #[cfg(feature = "veriloga")]
    let count = count
        .checked_add(circuit.mixed_signal_hosts.len())
        .ok_or("mixed checkpoint instance count overflow")?;
    if count > limits.max_instances {
        return Err("mixed checkpoint instance limit exceeded".into());
    }
    Ok(())
}

impl CircuitData {
    pub(crate) fn mixed_checkpoint_resume_blockers(&self) -> Vec<String> {
        self.xspice_instances
            .iter()
            .filter_map(|instance| instance.runtime_checkpoint_resume_blocker())
            .collect()
    }

    /// The refusal of the first mixed instance whose analog block holds a
    /// discrete input the restored digital state does not give
    /// ([`MixedSignalHost::restored_discrete_input_refusal`]).
    #[cfg(feature = "veriloga")]
    pub(crate) fn restored_discrete_input_refusal(
        &self,
    ) -> Option<crate::UnsupportedCapabilityError> {
        self.mixed_signal_hosts
            .iter()
            .find_map(MixedSignalHost::restored_discrete_input_refusal)
    }

    fn validate_mixed_checkpoint_idle(&self) -> Result<(), String> {
        if self.xspice_evaluation_error.is_some()
            || self
                .xspice_resource_failure
                .as_ref()
                .is_some_and(|failure| failure.get().is_some())
        {
            return Err("failed XSPICE execution cannot be checkpointed or resumed".into());
        }
        #[cfg(feature = "veriloga")]
        {
            if self
                .scheduler
                .ledgers
                .iter()
                .any(|ledger| ledger.has_pending_candidate())
            {
                return Err("mixed checkpoint has a pending candidate ledger".into());
            }
            if self.scheduler.mixed_digital_coordinator.is_some()
                == self.mixed_signal_hosts.is_empty()
            {
                return Err("mixed checkpoint requires a complete enrolled circuit".into());
            }
            // A trial temporarily takes both owners out of CircuitData. Its parked
            // ledger slots remain, so empty owners cannot masquerade as an idle
            // circuit during the acceptance callback.
            if !self.scheduler.ledgers.is_empty()
                && self.scheduler.ledgers.len() != self.mixed_signal_hosts.len()
            {
                return Err("mixed checkpoint owners are lent to an open trial".into());
            }
        }
        Ok(())
    }

    fn validate_checkpoint_instance_observations(
        &self,
        instance: &crate::xspice::XspiceInstance,
        values: &crate::xspice::XspiceEventValues,
        analog_time: f64,
        #[cfg(feature = "veriloga")] coordinator: Option<&MixedDigitalCoordinator>,
    ) -> Result<(), String> {
        if instance.checkpoint_analog_time() > analog_time {
            return Err("XSPICE analog context is ahead of the accepted point".into());
        }
        instance
            .validate_runtime_event_observations(
                XspiceEventInputs {
                    digital_values: &values.digital_values,
                    digital_event_times: &values.digital_event_times,
                    event_total_loads: &self.xspice_event_loads,
                    real_values: &values.real_values,
                    real_event_times: &values.real_event_times,
                },
                &values.digital_drivers,
                #[cfg(feature = "veriloga")]
                |target| match (&self.scheduler.mixed_xspice_bindings, coordinator) {
                    (Some(bindings), Some(owner)) => {
                        bindings.checkpoint_other_drivers(owner, target)
                    }
                    (None, _) => Ok(None),
                    _ => Err("shared XSPICE checkpoint has no restored HDL owner".into()),
                },
                #[cfg(not(feature = "veriloga"))]
                |_| Ok(None),
            )
            .map_err(|error| format!("{}({}): {error}", instance.name, instance.model_name()))
    }

    pub(crate) fn mixed_runtime_checkpoint(
        &self,
        time: f64,
        limits: MixedCheckpointLimits,
    ) -> Result<MixedCircuitCheckpoint, String> {
        self.validate_mixed_checkpoint_idle()?;
        count_instances(self, limits)?;
        let mut budget = ByteBudget(limits.max_bytes);
        #[cfg(feature = "veriloga")]
        let owner = self.scheduler.mixed_digital_coordinator.as_ref();
        #[cfg(feature = "veriloga")]
        let coordinator = owner
            .map(|owner| {
                owner.validate_checkpoint_boundary(time)?;
                owner.checkpoint(limits.host)
            })
            .transpose()?;
        #[cfg(feature = "veriloga")]
        budget.account(&coordinator)?;
        let topology = self.xspice_event_checkpoint_topology(
            #[cfg(feature = "veriloga")]
            owner,
        )?;
        let horizon = topology.event_horizon(time);
        let events = XspiceEventCheckpoint::capture(
            &self.scheduler.xspice_event_queue,
            &self.scheduler.xspice_event_values,
            time,
            &topology,
            limits.events,
        )?;
        budget.account(&events)?;
        #[cfg(feature = "veriloga")]
        let mut participants = Vec::with_capacity(self.mixed_signal_hosts.len());
        #[cfg(feature = "veriloga")]
        for host in &self.mixed_signal_hosts {
            host.validate_participant_checkpoint_boundary(time)?;
            let image = host.participant_checkpoint(limits.participant)?;
            budget.account(&image)?;
            participants.push(image);
        }
        let mut instances = Vec::with_capacity(self.xspice_instances.len());
        for instance in &self.xspice_instances {
            self.validate_checkpoint_instance_observations(
                instance,
                &self.scheduler.xspice_event_values,
                time,
                #[cfg(feature = "veriloga")]
                owner,
            )?;
            let image =
                instance.runtime_checkpoint(horizon, self.matrix_size(), limits.instance)?;
            budget.account(&image)?;
            instances.push(image);
        }
        let image = MixedCircuitCheckpoint {
            version: 1,
            time: time.to_bits(),
            num_nodes: self.num_nodes(),
            matrix_size: self.matrix_size(),
            #[cfg(feature = "veriloga")]
            coordinator,
            #[cfg(feature = "veriloga")]
            participants,
            instances,
            events,
        };
        ByteBudget(limits.max_bytes).account(&image)?;
        Ok(image)
    }
}

impl MixedCircuitCheckpoint {
    /// Bound transport bytes before serde can allocate nested arrays or names.
    /// Per-component semantic limits are checked again before reconstruction.
    pub(crate) fn decode(bytes: &[u8], limits: MixedCheckpointLimits) -> Result<Self, String> {
        if bytes.len() > limits.max_bytes {
            return Err("mixed checkpoint byte limit exceeded".into());
        }
        serde_json::from_slice(bytes).map_err(|error| error.to_string())
    }

    /// Copies of `hosts` to measure in the analog states this image captured.
    #[cfg(feature = "veriloga")]
    pub(crate) fn measured_hosts(
        &self,
        hosts: &[MixedSignalHost],
    ) -> Result<Vec<MixedSignalHost>, String> {
        if self.participants.len() != hosts.len() {
            return Err("mixed checkpoint participant count differs from circuit".into());
        }
        hosts
            .iter()
            .zip(&self.participants)
            .map(|(host, image)| host.measured_at_checkpoint(image))
            .collect()
    }

    pub(crate) fn restore(
        &self,
        circuit: &CircuitData,
        time: f64,
        limits: MixedCheckpointLimits,
    ) -> Result<RestoredMixedCircuit, String> {
        circuit.validate_mixed_checkpoint_idle()?;
        count_instances(circuit, limits)?;
        if self.version != 1
            || self.time != time.to_bits()
            || self.num_nodes != circuit.num_nodes()
            || self.matrix_size != circuit.matrix_size()
            || self.instances.len() != circuit.xspice_instances.len()
        {
            return Err("mixed checkpoint schema, time or circuit dimensions differ".into());
        }
        ByteBudget(limits.max_bytes).account(self)?;
        #[cfg(feature = "veriloga")]
        if self.participants.len() != circuit.mixed_signal_hosts.len() {
            return Err("mixed checkpoint participant count differs from circuit".into());
        }
        #[cfg(feature = "veriloga")]
        let coordinator = match (
            &self.coordinator,
            &circuit.scheduler.mixed_digital_coordinator,
        ) {
            (Some(image), Some(owner)) => {
                let restored = owner.restored_checkpoint(image, limits.host)?;
                restored.validate_checkpoint_boundary(time)?;
                Some(restored)
            }
            (None, None) => None,
            _ => return Err("mixed checkpoint coordinator differs from circuit".into()),
        };
        let topology = circuit.xspice_event_checkpoint_topology(
            #[cfg(feature = "veriloga")]
            coordinator.as_ref(),
        )?;
        let horizon = topology.event_horizon(time);
        let (queue, values) = self.events.restore(
            &circuit.scheduler.xspice_event_queue,
            &circuit.scheduler.xspice_event_values,
            time,
            &topology,
            limits.events,
        )?;
        #[cfg(feature = "veriloga")]
        let mut participants = Vec::with_capacity(self.participants.len());
        #[cfg(feature = "veriloga")]
        for (image, host) in self.participants.iter().zip(&circuit.mixed_signal_hosts) {
            participants.push(
                host.restored_participant_checkpoint(
                    image,
                    coordinator
                        .as_ref()
                        .ok_or("missing mixed checkpoint coordinator")?,
                    limits.participant,
                )?,
            );
        }
        let mut instances = Vec::with_capacity(self.instances.len());
        for (image, instance) in self.instances.iter().zip(&circuit.xspice_instances) {
            let mut template = (**instance).clone();
            template.prepare_checkpoint_loads(&circuit.xspice_event_loads)?;
            let restored = template.restored_runtime_checkpoint(
                image,
                horizon,
                self.num_nodes,
                self.matrix_size,
                limits.instance,
            )?;
            circuit.validate_checkpoint_instance_observations(
                &restored,
                &values,
                time,
                #[cfg(feature = "veriloga")]
                coordinator.as_ref(),
            )?;
            instances.push(SharedXspiceInstance::new(restored));
        }
        Ok(RestoredMixedCircuit {
            #[cfg(feature = "veriloga")]
            coordinator,
            #[cfg(feature = "veriloga")]
            participants,
            instances,
            queue,
            values,
        })
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod tests;
