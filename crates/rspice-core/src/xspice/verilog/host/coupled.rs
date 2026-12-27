//! Cooperative Active-region execution over the existing HDL scheduler.
//! The owning circuit must retain the participant and roll it back with the host;
//! this interface neither launches a second simulator nor promotes an HDL region.
#[cfg(test)]
use super::super::store::DigitalBitChange;
use super::super::store::{ExternalBitDriverId, ExternalNetChange, ExternalRealDriverId};
use super::*;

/// One external Active wave. Return true while external work remains, even if
/// it did not change an HDL bit. Consume resolved changes in publication order;
/// reading only the last value can lose intervening edges.
#[doc(hidden)]
pub trait DigitalActiveParticipant {
    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError>;

    /// Process the newly captured explicit analog events before region
    /// promotion. Groups contain the private occurrence counters to wake.
    /// The default is for participants without analog producers and
    /// speculative lookahead. Interpolation must request a boundary if
    /// it cannot publish the returns at the current physical instant.
    fn return_explicit_events(
        &mut self,
        _exchange: &DigitalActiveExchange<'_>,
        _triggered: &[usize],
        _returns: &mut VecDeque<Vec<(DigitalSignalId, FourStateValue)>>,
    ) -> Result<(), DigitalRunError> {
        Ok(())
    }

    /// Whether the participant keeps state that an HDL time step can change
    /// without the participant reporting work.
    ///
    /// A repeated HDL state proves a step can never settle only when nothing
    /// outside the host could break the cycle, so the host searches a step for
    /// one only beside a participant that answers `false`. The default is the
    /// answer that is always safe.
    fn holds_hidden_step_state(&self) -> bool {
        true
    }

    /// Prepare input-only endpoint sampling before an interpolated event interval.
    /// Model evaluation remains ordered by the shared physical timeline.
    fn prepare_interpolated_execution(
        &mut self,
        _endpoint_window: f64,
    ) -> Result<(), DigitalRunError> {
        Ok(())
    }

    /// The next external event, including work scheduled during this interval.
    fn next_event_time(&self) -> Option<f64> {
        None
    }

    /// An interior event reached an analog participant and needs a solver boundary.
    /// A participant reporting this to the digital host suspends region
    /// promotion. Its owner must reject the trial and retry at that boundary.
    fn analog_feedback_pending(&self) -> bool {
        false
    }

    /// The analog trial has recorded converter roots and their causes. Release
    /// deferred input publication, returning whether another Active wave is due.
    fn analog_boundaries_ready(&mut self) -> bool {
        false
    }

    /// Read the connected quantity refreshed for a deferred converter: the
    /// crossing function of its `threshold`-th threshold on `port[element]`.
    fn analog_threshold_sample(
        &self,
        _instance: usize,
        _port: &str,
        _element: usize,
        _threshold: usize,
    ) -> Option<f64> {
        None
    }

    /// Exact affine input segment, when a voltage source directly imposes
    /// this converter's crossing function. Other inputs use their samples.
    fn analog_threshold_segment(
        &self,
        _instance: usize,
        _port: &str,
        _element: usize,
        _at: f64,
    ) -> Option<[(f64, f64); 2]> {
        None
    }

    /// Hand a deferred converter the crossing the root located on the
    /// `threshold`-th threshold of `port[element]`, before it is evaluated at
    /// this candidate: its instant, the decision on its far side and the
    /// threshold crossed. `None` takes back whatever an earlier candidate
    /// left.
    fn locate_analog_crossing(
        &mut self,
        _instance: usize,
        _port: &str,
        _element: usize,
        _threshold: usize,
        _crossing: Option<(f64, crate::xspice::DigitalState, f64)>,
    ) {
    }

    /// All Active prefixes have drained. Evaluate the requested analog
    /// producers at this physical time and publish their common sample bank.
    fn sample_analog(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<(), DigitalRunError> {
        Err(DigitalRunError::ExternalExecution {
            detail: format!(
                "analog-variable sample requests {:?} require a circuit evaluation participant",
                exchange.analog_sample_requests()
            ),
        })
    }
}

/// Restricted access: an event participant can observe resolved nets and drive
/// its enrolled outputs, but cannot advance HDL time or promote a later region.
#[doc(hidden)]
pub struct DigitalActiveExchange<'a> {
    pub(super) host: ExchangeHost<'a>,
    pub(super) tick: u64,
    pub(super) physical_seconds: f64,
}

/// The host an exchange reads and writes: one already taken mutably, or one a
/// rollback image may still share, taken mutably only by the first write.
///
/// A participant that only reads — a converter whose inputs did not cross —
/// then leaves the shared image as it found it, and the trial copies nothing.
pub(crate) enum ExchangeHost<'a> {
    Owned(&'a mut DigitalHost),
    Deferred(&'a mut dyn DeferredHost),
}

/// A host whose mutable view is taken on demand; see [`ExchangeHost`].
pub(crate) trait DeferredHost {
    fn shared(&self) -> &DigitalHost;
    /// The host as the settle would hold it at this point: the image copied
    /// if a capture still shares it, and the settle's own opening writes made.
    fn unique(&mut self) -> &mut DigitalHost;
}

impl<'a> DigitalActiveExchange<'a> {
    /// An exchange whose host is taken mutably only by the first write.
    pub(crate) fn deferred(
        host: &'a mut dyn DeferredHost,
        tick: u64,
        physical_seconds: f64,
    ) -> Self {
        Self {
            host: ExchangeHost::Deferred(host),
            tick,
            physical_seconds,
        }
    }
}

impl ExchangeHost<'_> {
    fn get(&self) -> &DigitalHost {
        match self {
            Self::Owned(host) => host,
            Self::Deferred(host) => host.shared(),
        }
    }

    fn get_mut(&mut self) -> &mut DigitalHost {
        match self {
            Self::Owned(host) => host,
            Self::Deferred(host) => host.unique(),
        }
    }
}

impl DigitalActiveExchange<'_> {
    /// Publish a validated standalone input bank at the active physical slot.
    /// The enclosing settle loop dispatches its sensitivity after this wave.
    pub(crate) fn force_signals(
        &mut self,
        drives: &[(DigitalSignalId, FourStateValue)],
    ) -> Result<(), DigitalRunError> {
        self.host.get().check_forces(drives)?;
        if drives.is_empty() {
            return Ok(());
        }
        let host = self.host.get_mut();
        for (signal, value) in drives {
            host.store.force(*signal, value.clone(), &host.plan)?;
        }
        Ok(())
    }

    pub(crate) fn require_standalone_execution(&self) -> Result<(), DigitalRunError> {
        self.host.get().require_standalone_execution()
    }
    /// Whether a net an event participant observes changed in this settle.
    pub(crate) fn has_external_changes(&self) -> bool {
        self.host.get().has_external_changes()
    }
    pub(crate) fn read_signal(&self, signal: DigitalSignalId) -> Option<&FourStateValue> {
        self.host.get().read(signal)
    }

    #[doc(hidden)]
    pub fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        self.host.get().read_real(signal)
    }
    pub(crate) fn analog_edge(&self, signal: DigitalSignalId) -> u8 {
        self.host.get().analog_edges().seen(signal)
    }
    pub(crate) fn event_rounds(
        &self,
        participant: usize,
    ) -> Option<&super::super::mixed::digital_edges::DigitalEventRounds> {
        self.host.get().analog_edges().rounds(participant)
    }
    pub(crate) fn analog_sample_requests(&self) -> Vec<DigitalAnalogProbeId> {
        let mut probes = BTreeSet::new();
        let host = self.host.get();
        for index in &host.analog_waiters {
            if let ProcessStatus::AwaitingAnalog(probe) = host.slots[*index].status {
                probes.insert(probe);
            }
        }
        probes.into_iter().collect()
    }

    /// Validate the entire producer bank before publishing any value.
    pub(crate) fn publish_analog_variables(
        &mut self,
        samples: &[(DigitalAnalogProbeId, f64)],
    ) -> Result<(), DigitalRunError> {
        use rspice_veriloga::canonical_ir::digital::DigitalAnalogQuantity;
        let mut seen = BTreeSet::new();
        for &(id, value) in samples {
            let valid =
                self.host
                    .get()
                    .plan
                    .analog_probe(id)
                    .is_some_and(|probe| match probe.quantity {
                        DigitalAnalogQuantity::RealVariable => value.is_finite(),
                        DigitalAnalogQuantity::IntegerVariable => {
                            value.is_finite()
                                && value.fract() == 0.0
                                && value >= i32::MIN as f64
                                && value <= i32::MAX as f64
                        }
                        _ => false,
                    });
            if !valid || !seen.insert(id) {
                return Err(DigitalRunError::ExternalExecution {
                    detail: format!("invalid or repeated analog-variable sample {id}: {value}"),
                });
            }
        }
        if !samples.is_empty() {
            self.host.get_mut().store.sample_analog_variables(samples);
        }
        Ok(())
    }
    #[cfg(test)]
    #[doc(hidden)]
    pub fn tick(&self) -> u64 {
        self.tick
    }
    #[doc(hidden)]
    pub fn physical_seconds(&self) -> f64 {
        self.physical_seconds
    }
    #[doc(hidden)]
    pub fn read_net(&self, net: usize) -> Result<DigitalValue, DigitalRunError> {
        self.host.get().store.connected_value(net).ok_or_else(|| {
            DigitalRunError::ExternalExecution {
                detail: format!("unknown shared digital net {net}"),
            }
        })
    }
    /// What a converter on the shared net `net` converts, at its strength
    /// levels: the design's drive with every XSPICE driver of the net but
    /// `excluded`; see `DigitalSignalStore::connected_drive`.
    #[doc(hidden)]
    pub fn read_net_drive(
        &self,
        net: usize,
        excluded: &[ExternalBitDriverId],
    ) -> Option<crate::xspice::verilog::store::BitDrive> {
        self.host.get().store.connected_drive(net, excluded)
    }
    #[doc(hidden)]
    pub fn read_other_drivers(
        &self,
        driver: ExternalBitDriverId,
    ) -> Result<DigitalValue, DigitalRunError> {
        self.host
            .get()
            .store
            .other_driver_value(driver)
            .ok_or_else(|| DigitalRunError::ExternalExecution {
                detail: format!("unknown external bit observer {}", driver.index()),
            })
    }
    /// Whether the net a receiving real driver samples into is driven by its
    /// own drivers.
    #[doc(hidden)]
    pub fn read_real_drive(&self, driver: ExternalRealDriverId) -> Result<bool, DigitalRunError> {
        self.host
            .get()
            .store
            .real_fallback_driven(driver)
            .ok_or_else(|| DigitalRunError::ExternalExecution {
                detail: format!("unknown receiving real driver {}", driver.index()),
            })
    }
    #[cfg(test)]
    #[doc(hidden)]
    pub fn take_changes(&mut self) -> Vec<DigitalBitChange> {
        self.host.get_mut().store.take_external_bit_changes()
    }
    #[doc(hidden)]
    pub fn take_event_changes(&mut self) -> Vec<ExternalNetChange> {
        if !self.host.get().store.has_external_changes() {
            return Vec::new();
        }
        self.host.get_mut().store.take_external_changes()
    }
    #[cfg(test)]
    #[doc(hidden)]
    pub fn drive_many(
        &mut self,
        drives: &[(ExternalBitDriverId, DigitalValue)],
    ) -> Result<(), DigitalRunError> {
        self.drive_bank(drives, &[])
    }
    #[doc(hidden)]
    pub fn drive_bank(
        &mut self,
        drives: &[(ExternalBitDriverId, DigitalValue)],
        reals: &[(ExternalRealDriverId, f64)],
    ) -> Result<(), DigitalRunError> {
        let shared = self.host.get();
        shared
            .store
            .check_external_drives(drives)
            .map_err(|detail| DigitalRunError::ExternalExecution { detail })?;
        shared
            .store
            .check_external_real_drives(reals)
            .map_err(|detail| DigitalRunError::ExternalExecution { detail })?;
        // An empty bank publishes nothing and activates nothing.
        if drives.is_empty() && reals.is_empty() {
            return Ok(());
        }
        let tick = self.tick;
        let host = self.host.get_mut();
        let at = host.instant_of(tick);
        let resolution = host.resolution;
        for (driver, _) in drives {
            host.scheduler
                .note_external_activation(at, host.external_targets[driver.index()])
                .map_err(|error| super::name_oscillating_tick(resolution, error))?;
        }
        for (driver, _) in reals {
            host.scheduler
                .note_external_activation(at, host.external_real_targets[driver.index()])
                .map_err(|error| super::name_oscillating_tick(resolution, error))?;
        }
        for signal in host.store.publish_external_bank(drives, reals) {
            warn_real_contention(&host.plan, &host.store, &mut host.effects, signal);
        }
        Ok(())
    }
}

pub(super) struct NoActiveParticipant;
impl DigitalActiveParticipant for NoActiveParticipant {
    fn holds_hidden_step_state(&self) -> bool {
        false
    }

    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        exchange.host.get().require_standalone_execution()?;
        Ok(false)
    }
}

impl DigitalHost {
    /// Bind every analog-variable producer to the discrete inputs its equations
    /// consume. Until this is provided, all resolved digital changes invalidate
    /// all variable samples. Electrical probes always follow the trial solution.
    pub(crate) fn bind_analog_variable_inputs(
        &mut self,
        dependencies: &[(DigitalAnalogProbeId, Vec<DigitalSignalId>)],
    ) -> Result<(), DigitalRunError> {
        use rspice_veriloga::canonical_ir::digital::DigitalAnalogProbeTarget;
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "analog sample inputs must be bound before digital execution starts".into(),
            });
        }
        let expected: BTreeSet<_> = self
            .plan
            .analog_probes
            .iter()
            .filter_map(|probe| {
                matches!(probe.target, DigitalAnalogProbeTarget::Variable { .. })
                    .then_some(probe.id)
            })
            .collect();
        let mut seen = BTreeSet::new();
        let mut inputs = std::collections::HashMap::<_, Vec<_>>::new();
        for (probe, signals) in dependencies {
            if !expected.contains(probe)
                || !seen.insert(*probe)
                || signals
                    .iter()
                    .any(|signal| self.plan.signal(*signal).is_none())
            {
                return Err(DigitalRunError::ExternalExecution {
                    detail: format!("invalid analog-variable input binding for probe {probe}"),
                });
            }
            for signal in signals {
                let probes = inputs.entry(*signal).or_default();
                if !probes.contains(probe) {
                    probes.push(*probe);
                }
            }
        }
        if seen != expected {
            return Err(DigitalRunError::ExternalExecution {
                detail: "analog input bindings must cover every variable probe".into(),
            });
        }
        self.store.bind_analog_variable_inputs(inputs);
        Ok(())
    }
    pub(super) fn resume_analog_waiters(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        use rspice_veriloga::canonical_ir::digital_eval::DigitalEnvironment;
        // Check every request first. A participant that forgot a producer must
        // not resume a prefix of the waiting readers and silently finish.
        for index in &self.analog_waiters {
            let ProcessStatus::AwaitingAnalog(probe) = self.slots[*index].status else {
                unreachable!("sample waiter must have an analog continuation")
            };
            if self.store.read_analog_variable(probe).is_none() {
                return Err(DigitalRunError::Evaluation {
                    process: self.describe(*index),
                    error: DigitalEvalError::AnalogProbeUnavailable(probe),
                });
            }
        }
        let mut waiters = std::mem::take(&mut self.analog_waiters);
        for index in waiters.drain(..) {
            self.queue_ready(index, tick)?;
        }
        self.analog_waiters = waiters;
        Ok(())
    }
    pub(super) fn require_standalone_execution(&self) -> Result<(), DigitalRunError> {
        if self.store.has_external_participants() {
            return Err(DigitalRunError::ExternalExecution {
                detail: "enrolled event drivers require their circuit Active participant".into(),
            });
        }
        Ok(())
    }

    pub(crate) fn is_external_target(&self, target: &EventTarget) -> bool {
        self.store
            .external_sources()
            .iter()
            .any(|(_, external)| external == target)
            || self
                .store
                .external_real_sources()
                .iter()
                .any(|(_, external)| external == target)
    }

    /// Enroll external driver identities at elaboration, before process execution.
    /// The returned IDs and immutable topology survive fresh analysis and cloning.
    #[doc(hidden)]
    pub fn attach_external_bits(
        &mut self,
        observed: &[usize],
        drivers: &[(usize, EventTarget)],
    ) -> Result<Vec<ExternalBitDriverId>, DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        let identities = self
            .store
            .attach_external_bits(observed, drivers)
            .map_err(|detail| DigitalRunError::ExternalExecution { detail })?;
        self.external_targets = drivers
            .iter()
            .map(|(_, target)| self.scheduler.intern_target(target.clone()))
            .collect();
        Ok(identities)
    }

    #[doc(hidden)]
    pub fn observe_other_drivers(
        &mut self,
        drivers: &[ExternalBitDriverId],
    ) -> Result<(), DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        self.store
            .observe_other_drivers(drivers)
            .map_err(|detail| DigitalRunError::ExternalExecution { detail })
    }

    /// Segregate the nets the external `drivers`, a built-in bidirectional
    /// converter's A/D half each, drive.
    #[doc(hidden)]
    pub fn segregate_external_bits(
        &mut self,
        drivers: &[ExternalBitDriverId],
    ) -> Result<(), DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        self.store
            .segregate_external_bits(drivers)
            .map_err(|detail| DigitalRunError::ExternalExecution { detail })
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn attach_external_reals(
        &mut self,
        observed: &[DigitalSignalId],
        drivers: &[(DigitalSignalId, EventTarget)],
    ) -> Result<Vec<ExternalRealDriverId>, DigitalRunError> {
        self.attach_external_reals_with_fallbacks(observed, drivers, &[])
    }

    /// `fallbacks` names the receiving drivers by index into `drivers`.
    pub(crate) fn attach_external_reals_with_fallbacks(
        &mut self,
        observed: &[DigitalSignalId],
        drivers: &[(DigitalSignalId, EventTarget)],
        fallbacks: &[usize],
    ) -> Result<Vec<ExternalRealDriverId>, DigitalRunError> {
        if self.elaboration_closed {
            return Err(DigitalRunError::ExternalExecution {
                detail: "event topology cannot change after digital execution starts".into(),
            });
        }
        let ids = self
            .store
            .attach_external_reals_with_fallbacks(observed, drivers, fallbacks)
            .map_err(|detail| DigitalRunError::ExternalExecution { detail })?;
        self.external_real_targets = drivers
            .iter()
            .map(|(_, target)| self.scheduler.intern_target(target.clone()))
            .collect();
        Ok(ids)
    }
}
