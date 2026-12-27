//! A monitor reports a change to its arguments even when the final values
//! match the previous display. Reconstruct intermediate states from the
//! existing transition batch; no design or effect journal is cloned.

use super::*;
use crate::xspice::verilog::store::{SignalTransition, TransitionValues};
use rspice_veriloga::canonical_ir::digital_eval::{
    DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalRealDrive,
};
use rspice_veriloga::canonical_ir::digital_evaluator::DigitalEvaluatorScratch;
use rspice_veriloga::canonical_ir::ids::DigitalAnalogProbeId;
use std::collections::BTreeMap;

fn reads_analog(function: &CfgFunction) -> bool {
    function.values.iter().any(|value| {
        matches!(
            value.kind,
            CfgValueKind::DigitalAnalogVariable { .. }
                | CfgValueKind::DigitalAnalogPotential { .. }
                | CfgValueKind::DigitalAnalogFlow { .. }
        )
    })
}

impl HdlEffects {
    pub(crate) fn has_analog_observers(plan: &CanonicalDigitalPlan) -> bool {
        !plan.analog_probes.is_empty()
            && plan
                .observers
                .iter()
                .any(|observer| reads_analog(&observer.function))
    }

    pub(crate) fn needs_analog_observation(&self, plan: &CanonicalDigitalPlan) -> bool {
        !plan.observers.is_empty()
            && !plan.analog_probes.is_empty()
            && self
                .enabled_monitor()
                .into_iter()
                .chain(self.file_monitors.iter().map(|monitor| monitor.observer))
                .chain(
                    self.queue
                        .iter()
                        .filter_map(|&task| self.task_observer(task)),
                )
                .any(|observer| reads_analog(&plan.observers[observer as usize].function))
    }

    /// A monitor reading an analog quantity compares its arguments at
    /// accepted points (Verilog-AMS 2.4 §9.4). Keep a mixed batch in
    /// scheduling order. When only the comparison itself needs an analog
    /// sample, leave any digital-only batch for the end of its tick.
    pub(crate) fn take_analog_observers(
        &mut self,
        plan: &CanonicalDigitalPlan,
        accepted_point: bool,
    ) -> Vec<MonitorTask> {
        let reads = |observer: u32| reads_analog(&plan.observers[observer as usize].function);
        let pending = self.queue.len();
        if accepted_point {
            self.queue_matching_monitors(reads);
        }
        if self.queue[..pending]
            .iter()
            .any(|&task| self.task_observer(task).is_some_and(reads))
        {
            return self.take_monitor_region();
        }
        let tasks = self.queue.split_off(pending);
        self.monitor_queued = self.queue.contains(&MonitorTask::Monitor);
        for monitor in &mut self.file_monitors {
            monitor.queued = self
                .queue
                .contains(&MonitorTask::FileMonitor(monitor.serial));
        }
        tasks
    }

    pub(crate) fn observe_monitors(
        &mut self,
        plan: &CanonicalDigitalPlan,
        store: &DigitalSignalStore,
        changes: &[SignalTransition],
    ) {
        if let Some(monitor) = self.monitor.as_mut().filter(|monitor| monitor.enabled) {
            observe(plan, store, changes, monitor.observer, &mut monitor.shown);
        }
        for monitor in &mut self.file_monitors {
            observe(plan, store, changes, monitor.observer, &mut monitor.shown);
        }
    }

    /// Also checked at `$monitoroff` before this activation yields.
    pub(super) fn observe_monitor(
        &mut self,
        plan: &CanonicalDigitalPlan,
        store: &DigitalSignalStore,
        changes: &[SignalTransition],
    ) {
        if let Some(monitor) = self.monitor.as_mut().filter(|monitor| monitor.enabled)
            && observe(plan, store, changes, monitor.observer, &mut monitor.shown)
        {
            self.queue_monitor();
        }
    }
}

/// Return whether a dependency changed. Clear the previous display upon
/// seeing a changed argument, so later transitions cannot cancel the display.
fn observe(
    plan: &CanonicalDigitalPlan,
    store: &DigitalSignalStore,
    changes: &[SignalTransition],
    observer: u32,
    shown: &mut Option<Vec<ShownValue>>,
) -> bool {
    let Some(previous) = shown.as_ref() else {
        return false;
    };
    let site = &plan.observers[observer as usize];
    let mut relevant = changes
        .iter()
        .rev()
        .filter(|change| site.dependencies.binary_search(&change.signal).is_ok())
        .peekable();
    if relevant.peek().is_none() {
        return false;
    }
    let mut sample = MonitorSample {
        plan,
        store,
        observer,
        previous,
        earlier: BTreeMap::new(),
        changed: false,
    };
    let mut scratch = DigitalEvaluatorScratch::default();
    // At each point read the value immediately after this transition. Undo
    // it for the next iteration, including earlier writes of the same bit.
    while let Some(change) = relevant.next() {
        // A whole signal is itself an argument. Its transition is enough
        // even when another argument needs an analog variable that is not
        // available until acceptance. Selections still need evaluation.
        if !plan.analog_probes.is_empty()
            && observer_operands(&site.function).iter().any(|&operand| {
                matches!(
                    site.function.value(operand).kind,
                    CfgValueKind::DigitalSignalRead { signal }
                        | CfgValueKind::DigitalRealSignalRead { signal }
                        if signal == change.signal
                )
            })
        {
            *shown = None;
            break;
        }
        // A speculative read never performs effects. Unsupported operations
        // and diagnostics belong to the ordinary end-of-step evaluation.
        if store
            .evaluator()
            .run_observer(plan, observer as usize, &mut sample, &mut scratch)
            .is_ok()
            && sample.changed
        {
            *shown = None;
            break;
        }
        if relevant.peek().is_some() {
            sample.earlier.insert(change.signal, &change.values);
        }
    }
    true
}

struct MonitorSample<'a> {
    plan: &'a CanonicalDigitalPlan,
    store: &'a DigitalSignalStore,
    observer: u32,
    previous: &'a [ShownValue],
    earlier: BTreeMap<DigitalSignalId, &'a TransitionValues>,
    changed: bool,
}

impl DigitalEnvironment for MonitorSample<'_> {
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        match self.earlier.get(&signal) {
            Some(TransitionValues::FourState { previous, .. }) => Some(previous.clone()),
            _ => self.store.read_signal(signal),
        }
    }

    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        match self.earlier.get(&signal) {
            Some(TransitionValues::Real { previous, .. }) => Some(*previous),
            _ => self.store.read_real_signal(signal),
        }
    }

    fn read_clock(&self) -> Option<DigitalClock> {
        self.store.read_clock()
    }

    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_potential(probe)
    }

    fn system_task(
        &mut self,
        _: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        self.changed = watched_values(self.plan, self.observer, args) != self.previous;
        Ok(DigitalTaskOutcome::CONTINUE)
    }

    // The validated observer function reads signals and calls its own
    // monitor task. No process, drive or write runs in this environment.
    fn write_signal(&mut self, _: DigitalSignalId, _: FourStateValue) {
        unreachable!()
    }
    fn write_real_signal(&mut self, _: DigitalSignalId, _: f64) {
        unreachable!()
    }
    fn drive_signal(&mut self, _: DigitalDrive) {
        unreachable!()
    }
    fn drive_real_signal(&mut self, _: DigitalRealDrive) {
        unreachable!()
    }
    fn defer_update(&mut self, _: DigitalDeferredUpdate) {
        unreachable!()
    }
}
