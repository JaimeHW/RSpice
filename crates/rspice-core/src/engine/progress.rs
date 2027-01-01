//! Progress belongs to the whole analysis, including result projection.

use super::SimulationError;
use crate::abort_signal::{AbortReason, AbortSignal, ModelRunControl, TransientSample};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct StudyProgress<'a> {
    parent: &'a dyn AbortSignal,
    last: Mutex<f64>,
}

impl<'a> StudyProgress<'a> {
    pub(super) fn new(parent: &'a dyn AbortSignal) -> Result<Self, SimulationError> {
        if parent.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Ok(Self {
            parent,
            last: Mutex::new(0.0),
        })
    }

    pub(super) fn stage(&self, start: f64, end: f64) -> StudyStage<'_, 'a> {
        debug_assert!(0.0 <= start && start <= end && end < 1.0);
        StudyStage {
            study: self,
            start,
            end,
        }
    }

    fn publish(&self, fraction: f64) {
        // Serialize delivery as well as the stored maximum: an atomic maximum
        // alone can deliver callbacks out of order when workers finish together.
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fraction > *last {
            *last = fraction;
            self.parent.observe_progress(fraction);
        }
    }

    pub(super) fn report(&self, fraction: f64) -> Result<(), SimulationError> {
        if self.parent.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        self.publish(fraction);
        if self.parent.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        Ok(())
    }

    pub(super) fn complete<T>(&self, result: T) -> Result<T, SimulationError> {
        self.report(1.0)?;
        Ok(result)
    }
}

pub(super) struct StudyStage<'scope, 'parent> {
    study: &'scope StudyProgress<'parent>,
    start: f64,
    end: f64,
}

impl AbortSignal for StudyStage<'_, '_> {
    fn is_aborted(&self) -> bool {
        self.study.parent.is_aborted()
    }
    fn abort_reason(&self) -> AbortReason {
        self.study.parent.abort_reason()
    }
    fn model_control(&self) -> Option<&ModelRunControl> {
        self.study.parent.model_control()
    }
    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        self.study.parent.observe_transient_sample(sample);
    }
    fn observes_transient_samples(&self) -> bool {
        self.study.parent.observes_transient_samples()
    }
    fn observe_phase(&self, phase: crate::abort_signal::EnginePhase) {
        self.study.parent.observe_phase(phase);
    }
    fn observe_progress(&self, fraction: f64) {
        if fraction.is_finite() {
            self.study.publish(
                (self.start + fraction.clamp(0.0, 1.0) * (self.end - self.start)).min(self.end),
            );
        }
    }
}

/// The share solved of `total` independent points, whichever workers solve
/// them. It is reported once for each whole percent, so a sweep of many short
/// points does not spend its time on saying how far it is, and not at all for
/// a single point, which has no share.
pub(super) struct PointProgress<'a> {
    abort: &'a dyn AbortSignal,
    total: usize,
    solved: AtomicUsize,
    said: Mutex<usize>,
}

impl<'a> PointProgress<'a> {
    pub(super) fn new(abort: &'a dyn AbortSignal, total: usize) -> Self {
        Self {
            abort,
            total,
            solved: AtomicUsize::new(0),
            said: Mutex::new(0),
        }
    }

    /// One more point is solved.
    pub(super) fn solved(&self) {
        let percent = |solved: usize| solved.saturating_mul(100) / self.total.max(1);
        let solved = self.solved.fetch_add(1, Ordering::Relaxed) + 1;
        if self.total < 2 || percent(solved) == percent(solved - 1) {
            return;
        }
        let mut said = self
            .said
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if solved > *said {
            *said = solved;
            self.abort
                .observe_progress(solved as f64 / self.total as f64);
        }
    }
}

/// A run as a part of it sees it whose progress is not the run's: the
/// building of its circuit, whose compilers report their own, or one member of
/// a study that counts its members. The part stops with the run.
pub(super) struct PartSignal<'a> {
    run: &'a dyn AbortSignal,
    names_stages: bool,
}

impl<'a> PartSignal<'a> {
    /// The building of the run's circuit, which still says what it is doing.
    pub(super) fn building(run: &'a dyn AbortSignal) -> Self {
        Self {
            run,
            names_stages: true,
        }
    }

    /// One member of a study: its stages are not the study's.
    pub(super) fn member(run: &'a dyn AbortSignal) -> Self {
        Self {
            run,
            names_stages: false,
        }
    }
}

impl AbortSignal for PartSignal<'_> {
    fn is_aborted(&self) -> bool {
        self.run.is_aborted()
    }
    fn abort_reason(&self) -> AbortReason {
        self.run.abort_reason()
    }
    fn model_control(&self) -> Option<&ModelRunControl> {
        self.run.model_control()
    }
    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        self.run.observe_transient_sample(sample);
    }
    fn observes_transient_samples(&self) -> bool {
        self.run.observes_transient_samples()
    }
    fn observe_phase(&self, phase: crate::abort_signal::EnginePhase) {
        if self.names_stages {
            self.run.observe_phase(phase);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::EnginePhase;
    use std::sync::atomic::AtomicBool;

    #[derive(Default)]
    struct Observer {
        values: Mutex<Vec<f64>>,
        phases: Mutex<Vec<EnginePhase>>,
        samples: AtomicUsize,
        stopped: AtomicBool,
        control: ModelRunControl,
    }
    impl AbortSignal for Observer {
        fn is_aborted(&self) -> bool {
            self.stopped.load(Ordering::Relaxed)
        }
        fn abort_reason(&self) -> AbortReason {
            AbortReason::TimeLimit
        }
        fn model_control(&self) -> Option<&ModelRunControl> {
            Some(&self.control)
        }
        fn observe_progress(&self, fraction: f64) {
            self.values.lock().unwrap().push(fraction);
        }
        fn observe_phase(&self, phase: EnginePhase) {
            self.phases.lock().unwrap().push(phase);
        }
        fn observe_transient_sample(&self, sample: TransientSample<'_>) {
            assert_eq!(sample.time, 0.5);
            self.samples.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The shares `observer` was told, checked to grow to the whole, each a
    /// percent or more after the last.
    fn shares(observer: &Observer) -> Vec<f64> {
        let shares = std::mem::take(&mut *observer.values.lock().unwrap());
        assert!(
            shares.windows(2).all(|pair| pair[0] < pair[1]),
            "{shares:?}"
        );
        assert!(shares.len() <= 100, "{}", shares.len());
        assert_eq!(shares.last(), Some(&1.0));
        shares
    }

    #[test]
    fn points_solved_by_several_workers_are_reported_once_for_each_percent() {
        let observer = Observer::default();
        let progress = PointProgress::new(&observer, 100_000);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| (0..25_000).for_each(|_| progress.solved()));
            }
        });
        shares(&observer);

        PointProgress::new(&observer, 1).solved();
        assert!(observer.values.lock().unwrap().is_empty());
    }

    /// An AC and a noise sweep report the share of their frequencies solved.
    #[test]
    fn ac_and_noise_sweeps_report_the_frequencies_they_solved() {
        let netlist =
            crate::Netlist::parse("RC\nV1 in 0 DC 0 AC 1\nR1 in out 1k\nC1 out 0 1n\n.end\n")
                .unwrap();
        let engine = crate::Engine::default();
        for points in [8, 400] {
            let frequencies = (1..=points).map(|k| f64::from(k) * 1e3).collect::<Vec<_>>();
            let observer = Observer::default();
            engine
                .run_ac_with_abort(&netlist, &frequencies, &observer)
                .unwrap();
            assert!(shares(&observer).len() >= 8);
            engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    None,
                    "V1",
                    &frequencies,
                    300.15,
                    &observer,
                )
                .unwrap();
            assert!(shares(&observer).len() >= 8);
        }
    }

    /// A Monte Carlo study says how many of its trials are solved, and none
    /// of a trial's own stages; a study of one trial is that trial, and says
    /// what the trial does.
    #[test]
    fn a_monte_carlo_study_reports_its_trials() {
        let netlist = crate::Netlist::parse(
            "Divider\n.param r={agauss(1k,50,1)}\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.end\n",
        )
        .unwrap();
        let engine = crate::Engine::default();
        let run = |trials: usize| {
            let observer = Observer::default();
            engine
                .run_monte_carlo_with_options_and_abort(
                    &netlist,
                    trials,
                    7,
                    crate::analysis::monte_carlo::Distribution::Gaussian { sigma: 0.05 },
                    None,
                    &observer,
                )
                .unwrap();
            observer.phases.into_inner().unwrap()
        };
        let reported = run(20);
        let expected = (0..=20)
            .map(|done| EnginePhase::Trials { done, trials: 20 })
            .collect::<Vec<_>>();
        assert_eq!(reported, expected);
        let alone = run(1);
        assert!(!alone.is_empty());
        assert!(
            alone
                .iter()
                .all(|phase| !matches!(phase, EnginePhase::Trials { .. })),
            "{alone:?}"
        );
    }

    #[test]
    fn nested_compiler_completions_preserve_outer_progress_and_signal_identity() {
        let observer = Observer::default();
        let progress = StudyProgress::new(&observer).unwrap();
        let stage = progress.stage(0.1, 0.4);
        assert!(std::ptr::eq(
            stage.model_control().unwrap(),
            &observer.control
        ));
        assert_eq!(stage.abort_reason(), AbortReason::TimeLimit);
        stage.observe_transient_sample(TransientSample {
            event_changes: None,
            time: 0.5,
            start: 0.5,
            points: 1,
            node_names: &[],
            branch_names: &[],
            row: crate::abort_signal::TransientRow::default(),
            voltage_impulses: None,
            current_impulses: None,
            digital_values: &[],
            digital_buses: &[],
            real_values: &[],
        });
        assert_eq!(observer.samples.load(Ordering::Relaxed), 1);
        for fraction in [0.0, 0.5, 1.0, 0.0, 0.25, f64::NAN, 1.0] {
            stage.observe_progress(fraction);
        }
        assert_eq!(*observer.values.lock().unwrap(), vec![0.1, 0.25, 0.4]);
        progress.complete(()).unwrap();
        assert_eq!(*observer.values.lock().unwrap(), vec![0.1, 0.25, 0.4, 1.0]);
        observer.stopped.store(true, Ordering::Relaxed);
        assert!(stage.is_aborted());
        assert!(matches!(
            progress.report(1.0),
            Err(SimulationError::Aborted)
        ));
    }
}
