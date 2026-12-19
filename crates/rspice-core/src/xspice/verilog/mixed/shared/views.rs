//! Each enrolled instance's view of the circuit's store, refreshed after a
//! settle.
//!
//! An instance's analog half reads its signals through a view
//! ([`SignalView`]), and the circuit refreshes every view that no longer
//! matches the store after each settle pass. A view can only have fallen
//! behind in a signal the store changed, and the store logs every change of
//! a signal an instance reads (`store/linked.rs`), so a refresh visits only
//! the readers of the signals logged since the views last all matched it.
//! Comparing every view instead cost every instance all its signals at
//! every refresh of every trial: a circuit of N instances paid N at each of
//! its timepoints whether one instance moved or none did.
//!
//! An instance that is no more than its view takes no trial past time zero
//! ([`MixedSignalHost::is_view_only`]): a refresh is all a trial does to
//! it. Its view is then the coordinator's to put back when the trial is
//! rolled back, which is what [`ViewRollback`] keeps.
use super::*;

/// Which enrolled instances read each signal of the circuit's store: the
/// instance maps inverted, by signal.
#[derive(Default)]
pub(super) struct ViewReaders {
    /// Per store signal, where its readers start in `readers`, with one
    /// entry past the last signal.
    start: Vec<u32>,
    readers: Vec<u32>,
}

impl ViewReaders {
    pub(super) fn new(signals: usize, maps: &[DigitalLinkedInstance]) -> Self {
        let mut start = vec![0u32; signals + 1];
        for map in maps {
            for &global in &map.signals {
                if let Some(count) = start.get_mut(usize::from(global) + 1) {
                    *count += 1;
                }
            }
        }
        for index in 1..start.len() {
            start[index] += start[index - 1];
        }
        let mut next = start.clone();
        let mut readers = vec![0u32; start[signals] as usize];
        for (instance, map) in maps.iter().enumerate() {
            for &global in &map.signals {
                if let Some(slot) = next.get_mut(usize::from(global)) {
                    readers[*slot as usize] = instance as u32;
                    *slot += 1;
                }
            }
        }
        Self { start, readers }
    }

    /// The instances that read `signal`, in instance order.
    fn of(&self, signal: DigitalSignalId) -> &[u32] {
        let index = usize::from(signal);
        match (self.start.get(index), self.start.get(index + 1)) {
            (Some(&first), Some(&end)) => &self.readers[first as usize..end as usize],
            _ => &[],
        }
    }

    /// Per store signal, whether any instance reads it: what the store logs.
    pub(super) fn watched(&self) -> Arc<[bool]> {
        self.start
            .windows(2)
            .map(|pair| pair[1] > pair[0])
            .collect()
    }
}

/// Where the store's change log stood when every view last matched the
/// store: a view can differ from it only in a signal logged since.
#[derive(Clone, Copy)]
pub(super) struct Synced {
    epoch: u64,
    len: usize,
}

/// [`Synced`], or nothing while no such point is known. A copy of the
/// coordinator starts with nothing: the views it will be paired with are not
/// known to it.
#[derive(Default)]
pub(super) struct ViewsSynced(pub(super) Option<Synced>);

impl Clone for ViewsSynced {
    fn clone(&self) -> Self {
        Self(None)
    }
}

/// The instances that take every trial past time zero, ascending: the first
/// instance, and each that is more than a view of the store. Every instance
/// until the circuit narrows it ([`MixedDigitalCoordinator::trial_participants`]).
///
/// The first takes every trial whatever it is, so the checks every instance
/// makes of a candidate in circuit order are still made first by the one
/// that made them first: the scan of the solution for a non-finite entry,
/// the bridge iteration ceiling, and the refusal to accept or keep a trial
/// an interpolated event is refining.
#[derive(Clone, Default)]
pub(super) struct TrialHosts {
    taking: Arc<[u32]>,
    every: Arc<[u32]>,
    narrowed: bool,
    /// The highest circuit node an instance outside `taking` reads, which a
    /// candidate solution still has to reach.
    skipped_max_node: usize,
}

impl TrialHosts {
    pub(super) fn every(count: usize) -> Self {
        let every: Arc<[u32]> = (0..count as u32).collect();
        Self {
            taking: Arc::clone(&every),
            every,
            narrowed: false,
            skipped_max_node: 0,
        }
    }

    /// The instances the coordinator's own passes visit: no instance outside
    /// this list holds an analog probe, an A/D bridge or an analog event.
    pub(super) fn taking(&self) -> &[u32] {
        &self.taking
    }

    pub(super) fn skipped_max_node(&self) -> usize {
        self.skipped_max_node
    }
}

/// The views a refresh moved of instances holding no trial, as each was when
/// the coordinator's trial opened, for a rollback to put back. A copy of the
/// coordinator starts with none: it holds no open trial.
#[derive(Default)]
pub(super) struct ViewRollback {
    images: Vec<(u32, MixedCell<MixedDigital>)>,
    /// Per instance, the trial its image was taken in.
    taken_in: Vec<u64>,
    trial: u64,
}

impl Clone for ViewRollback {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl ViewRollback {
    /// Start a trial: no view has been taken in it.
    pub(super) fn open(&mut self) {
        self.images.clear();
        self.trial += 1;
    }

    /// Let go of every image: the trial is kept, or its images were put back.
    pub(super) fn close(&mut self) {
        self.images.clear();
    }

    /// Keep `view`, instance `index`'s, unless this trial already kept it.
    fn keep(&mut self, index: u32, view: &MixedCell<MixedDigital>) {
        let slot = index as usize;
        if self.taken_in.len() <= slot {
            self.taken_in.resize(slot + 1, 0);
        }
        if self.taken_in[slot] != self.trial {
            self.taken_in[slot] = self.trial;
            self.images.push((index, view.clone()));
        }
    }
}

impl MixedDigitalCoordinator {
    /// Refresh analog-facing values after shared settlement. No model view can
    /// advance a process or resolve a driver independently.
    ///
    /// Visits the readers of the signals the store logged since the views
    /// last all matched it, or every instance while no such point is known:
    /// before the first accepted timepoint, while digital edges are latched
    /// (clearing the latch moves views without moving a signal), and after
    /// anything replaced the store or the views wholesale.
    #[doc(hidden)]
    pub fn synchronize(&mut self, hosts: &mut [MixedSignalHost]) -> Result<bool, MixedSignalError> {
        let log = self.digital.linked_changes();
        let known = self.views_synced.0.filter(|synced| {
            self.accepted_time.is_some()
                && log.is_watching()
                && synced.epoch == log.epoch()
                && synced.len <= log.len()
                && !self.digital.analog_edges().is_raised()
        });
        let mut changed = false;
        match known {
            Some(synced) => {
                let mut visit = std::mem::take(&mut self.view_visits);
                visit.clear();
                for &signal in log.since(synced.len) {
                    visit.extend_from_slice(self.view_readers.of(signal));
                }
                visit.sort_unstable();
                visit.dedup();
                for &index in &visit {
                    let slot = index as usize;
                    if let (Some(host), Some(map)) = (hosts.get_mut(slot), self.maps.get(slot)) {
                        changed |= refresh(
                            &self.digital,
                            self.trial_open.then_some(&mut self.view_rollback),
                            index,
                            host,
                            map,
                        )?;
                    }
                }
                #[cfg(debug_assertions)]
                for (index, (host, map)) in hosts.iter().zip(&self.maps).enumerate() {
                    let (differs, edges_differ) = view_differs(&self.digital, host, map);
                    debug_assert!(
                        visit.binary_search(&(index as u32)).is_ok() || !(differs || edges_differ),
                        "the view of {} moved without a logged change",
                        host.instance
                    );
                }
                self.view_visits = visit;
            }
            None => {
                for (index, (host, map)) in hosts.iter_mut().zip(&self.maps).enumerate() {
                    changed |= refresh(
                        &self.digital,
                        self.trial_open.then_some(&mut self.view_rollback),
                        index as u32,
                        host,
                        map,
                    )?;
                }
            }
        }
        let log = self.digital.linked_changes();
        self.views_synced.0 =
            (log.is_watching() && !self.digital.analog_edges().is_raised()).then(|| Synced {
                epoch: log.epoch(),
                len: log.len(),
            });
        Ok(changed)
    }

    /// Put back the views [`refresh`] kept, before the store goes back
    /// with [`Self::rollback_trial`].
    #[doc(hidden)]
    pub fn restore_untried_views(&mut self, hosts: &mut [MixedSignalHost]) {
        for (index, view) in self.view_rollback.images.drain(..) {
            if let Some(host) = hosts.get_mut(index as usize) {
                host.state.digital = view;
            }
        }
    }

    /// The instances a trial at `time` opens on: every one at time zero,
    /// where each takes the trial, and past it the ones [`TrialHosts`]
    /// keeps, chosen at the first trial once the circuit is built. With them,
    /// the highest circuit node an instance it skips reads.
    #[doc(hidden)]
    pub fn trial_participants(
        &mut self,
        hosts: &[MixedSignalHost],
        time: f64,
    ) -> (Arc<[u32]>, usize) {
        if !self.trial_hosts.narrowed {
            let taking: Arc<[u32]> = hosts
                .iter()
                .enumerate()
                .filter(|(index, host)| *index == 0 || !host.is_view_only())
                .map(|(index, _)| index as u32)
                .collect();
            self.trial_hosts.skipped_max_node = hosts
                .iter()
                .enumerate()
                .filter(|(index, _)| taking.binary_search(&(*index as u32)).is_err())
                .map(|(_, host)| host.max_circuit_node())
                .max()
                .unwrap_or(0);
            log::debug!(
                "{} of {} mixed instances take trials past time zero; the rest are views",
                taking.len(),
                hosts.len()
            );
            self.trial_hosts.taking = taking;
            self.trial_hosts.narrowed = true;
        }
        #[cfg(debug_assertions)]
        for (index, host) in hosts.iter().enumerate() {
            debug_assert!(
                host.is_view_only()
                    || self
                        .trial_hosts
                        .taking
                        .binary_search(&(index as u32))
                        .is_ok(),
                "{} became more than a view after its first trial",
                host.instance
            );
        }
        if time > 0.0 {
            (
                Arc::clone(&self.trial_hosts.taking),
                self.trial_hosts.skipped_max_node,
            )
        } else {
            (Arc::clone(&self.trial_hosts.every), 0)
        }
    }

    /// Empty the store's change log once an accepted trial left every view
    /// matching the store, so the log holds one timepoint's changes rather
    /// than a run's. Skipped while anything else holds the store: emptying
    /// it then would copy it.
    pub(super) fn restart_view_log(&mut self) {
        let log = self.digital.linked_changes();
        let Some(synced) = self.views_synced.0 else {
            return;
        };
        if synced.len == 0
            || synced.epoch != log.epoch()
            || synced.len != log.len()
            || self.digital.is_shared()
        {
            return;
        }
        let log = self.digital.image.make_mut().linked_changes_mut();
        log.restart();
        self.views_synced.0 = Some(Synced {
            epoch: log.epoch(),
            len: 0,
        });
    }
}

/// Whether `host`'s view differs from the store in a value, and in a latched
/// digital edge.
fn view_differs(
    digital: &DigitalHost,
    host: &MixedSignalHost,
    map: &DigitalLinkedInstance,
) -> (bool, bool) {
    let differs = map.signals.iter().enumerate().any(|(local, &global)| {
        let local = DigitalSignalId::from(local);
        if host.state.digital.is_real(local) {
            host.state.digital.read_real(local).map(f64::to_bits)
                != digital.read_real(global).map(f64::to_bits)
        } else {
            host.state.digital.read(local) != digital.read(global)
        }
    });
    // A digital edge an analog event control waits on can move the analog
    // inputs with no net change of value: a pulse inside one settle.
    let edges_differ = match &*host.state.digital {
        MixedDigital::View(view) => super::super::digital_edges::view_differs(
            &view.edges,
            &map.signals,
            digital.analog_edges(),
        ),
        MixedDigital::Owned(_) => false,
    };
    (differs, edges_differ)
}

/// Bring `host`, instance `index`, up to the store if its view differs;
/// whether it did. While a trial is open (`rollback`), an instance holding no
/// trial of its own to put its view back, one that takes no trial past time
/// zero, has its view kept first.
fn refresh(
    digital: &DigitalHost,
    rollback: Option<&mut ViewRollback>,
    index: u32,
    host: &mut MixedSignalHost,
    map: &DigitalLinkedInstance,
) -> Result<bool, MixedSignalError> {
    let (differs, edges_differ) = view_differs(digital, host, map);
    if !differs && !edges_differ {
        return Ok(false);
    }
    if let Some(rollback) = rollback
        && host.trial.is_none()
    {
        rollback.keep(index, &host.state.digital);
    }
    write_view(digital, host, map, edges_differ)?;
    Ok(true)
}

/// Copy the store into `host`'s view, which differs from it, and its latched
/// edges when `edges_differ`.
fn write_view(
    digital: &DigitalHost,
    host: &mut MixedSignalHost,
    map: &DigitalLinkedInstance,
    edges_differ: bool,
) -> Result<(), MixedSignalError> {
    let mut dac_moved = Vec::new();
    for (index, bridge) in host.state.bridges.dac.iter().enumerate() {
        if host
            .state
            .digital
            .read(bridge.signal)
            .map(|value| value.bit(bridge.bit))
            != digital
                .read(map.signals[usize::from(bridge.signal)])
                .map(|value| value.bit(bridge.bit))
        {
            dac_moved.push(index);
        }
    }
    let MixedDigital::View(view) = host.state.digital.make_mut() else {
        return Err(MixedSignalError::TrialProtocol {
            detail: "a coordinated mixed instance lost its signal view".into(),
        });
    };
    for (local, &global) in map.signals.iter().enumerate() {
        if view.plan.signals[local].kind.is_real() {
            view.reals[local] = digital.read_real(global).expect("linked real signal");
        } else if let Some(value) = digital.read(global)
            && view.bits[local] != *value
        {
            view.bits[local].clone_from(value);
        }
    }
    if edges_differ {
        super::super::digital_edges::refresh_view(
            &mut view.edges,
            &map.signals,
            digital.analog_edges(),
        );
    }
    if let Some(trial) = &mut host.trial {
        for index in dac_moved {
            trial.vectors.dac_moved[index] = true;
        }
        trial.bridges_quiet = false;
    }
    Ok(())
}
