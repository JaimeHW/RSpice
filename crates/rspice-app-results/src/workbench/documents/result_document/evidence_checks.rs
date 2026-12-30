//! Validations of retained evidence too large for a frame, taken away from it.
//!
//! The validator reads every sample of every signal an analysis holds in memory, as a run the
//! results store refused holds them. An analysis of a few million samples is validated on a
//! thread of its own and reads as still being read until the verdict is in, as a stored one does
//! while the reader service reads it; a smaller one, and any in the browser, which has one
//! thread, is validated where it is asked. A gesture that reads what is shown, an export or a
//! copy, waits for the verdicts it needs ([`EvidenceChecks::wait_here`]).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{AnalysisPresentationKey, frame_work};
use crate::state::{AnalysisResult, RunHistoryRevision, SimulationState};

/// How many samples held in memory a frame validates itself: about twenty milliseconds of an
/// unoptimized build's frame. A larger analysis is validated away from the frame.
const FRAME_VALIDATION: usize = if cfg!(target_arch = "wasm32") {
    usize::MAX
} else {
    2_000_000
};

type Verdict = Result<(), Arc<str>>;

/// What the check of an analysis's saved results says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EvidenceReading {
    /// It passed, or passed before and is only being looked over again.
    Sound,
    /// Its samples are being read; nothing is known of it yet.
    BeingChecked,
    /// It failed, for this reason.
    Damaged(Arc<str>),
}

/// The validations under way away from the frame, each of an analysis as the retained runs
/// stood when it started.
#[derive(Default)]
pub(crate) struct EvidenceChecks {
    running: RefCell<Vec<Check>>,
    /// The window to wake when a validation ends.
    waker: RefCell<Option<egui::Context>>,
    /// How many gestures under way wait for their verdicts ([`Self::wait_here`]).
    waits: Arc<AtomicUsize>,
    /// The analyses a check found sound. A change of the run history checks a large one again;
    /// it stays drawn meanwhile.
    sound: RefCell<HashSet<AnalysisPresentationKey>>,
    /// Moves as a check of any analysis ends.
    ended: Cell<u64>,
}

/// While held, verdicts are waited for where they are asked.
pub(crate) struct WaitHere(Arc<AtomicUsize>);

impl Drop for WaitHere {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Check {
    analysis: AnalysisPresentationKey,
    source: RunHistoryRevision,
    verdict: std::thread::JoinHandle<Verdict>,
}

impl EvidenceChecks {
    /// The validator's verdict on `analysis`, the retained analysis `key` names: taken here when
    /// a frame can afford it, else away from the frame, the verdict reading as still being read
    /// ([`rspice_results::waveform::is_pending_read`]) until it is in.
    pub(super) fn verdict(
        &self,
        simulation: &SimulationState,
        key: AnalysisPresentationKey,
        analysis: &AnalysisResult,
    ) -> Verdict {
        let verdict = self.taken(simulation, key, analysis);
        self.note(key, &verdict);
        verdict
    }

    /// Remember what a check found of the analysis `key` names.
    pub(super) fn note(&self, key: AnalysisPresentationKey, verdict: &Verdict) {
        match verdict {
            Ok(()) => {
                self.sound.borrow_mut().insert(key);
            }
            Err(cause) if rspice_results::waveform::is_pending_read(cause) => return,
            Err(_) => {
                self.sound.borrow_mut().remove(&key);
            }
        }
        self.ended.set(self.ended.get().wrapping_add(1));
    }

    /// What `verdict`, the memo's on the analysis `key` names, says of it.
    pub(super) fn reading(
        &self,
        key: AnalysisPresentationKey,
        verdict: Verdict,
    ) -> EvidenceReading {
        match verdict {
            Ok(()) => EvidenceReading::Sound,
            Err(cause) if rspice_results::waveform::is_pending_read(&cause) => {
                if self.sound.borrow().contains(&key) {
                    EvidenceReading::Sound
                } else {
                    EvidenceReading::BeingChecked
                }
            }
            Err(cause) => EvidenceReading::Damaged(cause),
        }
    }

    /// Moves as a check of any analysis ends.
    pub(super) fn ended(&self) -> u64 {
        self.ended.get()
    }

    /// Whether the verdict of a validation away from the frame is still to be taken.
    pub(super) fn under_way(&self) -> bool {
        !self.running.borrow().is_empty()
    }

    /// Forget the analyses `live` says are no longer kept.
    pub(super) fn retain(&mut self, live: impl Fn(AnalysisPresentationKey) -> bool) {
        self.sound.get_mut().retain(|analysis| live(*analysis));
    }

    fn taken(
        &self,
        simulation: &SimulationState,
        key: AnalysisPresentationKey,
        analysis: &AnalysisResult,
    ) -> Verdict {
        if held_in_memory(analysis) <= FRAME_VALIDATION {
            return validated_here(analysis);
        }
        let waits = self.waits.load(Ordering::Relaxed) > 0;
        let source = simulation.retained.runs.revision();
        let mut running = self.running.borrow_mut();
        // A check of the runs as they stood before is let go; its thread ends on its own.
        running.retain(|check| check.source == source);
        if let Some(place) = running.iter().position(|check| check.analysis == key) {
            if !waits && !running[place].verdict.is_finished() {
                return Err(rspice_results::waveform::BEING_READ.into());
            }
            return running
                .swap_remove(place)
                .verdict
                .join()
                .unwrap_or_else(|_| validated_here(analysis));
        }
        if waits {
            return validated_here(analysis);
        }
        // The copy shares the samples: each series is one shared array.
        let mut copy = analysis.data.without_waveforms();
        copy.waveforms = analysis
            .data
            .waveforms
            .iter()
            .map(|trace| trace.data.clone())
            .collect();
        let waker = self.waker.borrow().clone();
        let spawned = std::thread::Builder::new()
            .name("validate evidence".to_owned())
            .spawn(move || {
                let verdict = copy.validate_retained_evidence().map_err(Arc::<str>::from);
                if let Some(ctx) = waker {
                    ctx.request_repaint();
                }
                verdict
            });
        match spawned {
            Ok(verdict) => {
                running.push(Check {
                    analysis: key,
                    source,
                    verdict,
                });
                Err(rspice_results::waveform::BEING_READ.into())
            }
            // A thread that cannot start validates nothing: the frame does.
            Err(_) => validated_here(analysis),
        }
    }

    /// Wait for the verdicts asked for while the guard is held: a gesture that reads what is
    /// shown takes them then, waiting for a validation under way, rather than finding an
    /// analysis still being read.
    pub(crate) fn wait_here(&self) -> WaitHere {
        self.waits.fetch_add(1, Ordering::Relaxed);
        WaitHere(Arc::clone(&self.waits))
    }

    /// Whether a validation is still under way away from the frame.
    pub(crate) fn checking(&self) -> bool {
        self.running
            .borrow()
            .iter()
            .any(|check| !check.verdict.is_finished())
    }

    /// Wake the window through `ctx` when a validation ends.
    pub(crate) fn wake_through(&self, ctx: &egui::Context) {
        let mut waker = self.waker.borrow_mut();
        if waker.is_none() {
            *waker = Some(ctx.clone());
        }
    }
}

impl Clone for EvidenceChecks {
    /// A copy knows what was found sound, and takes the validations under way itself, waiting
    /// for them while a gesture does.
    fn clone(&self) -> Self {
        Self {
            waits: Arc::clone(&self.waits),
            sound: self.sound.clone(),
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for EvidenceChecks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvidenceChecks")
            .field("running", &self.running.borrow().len())
            .finish()
    }
}

fn validated_here(analysis: &AnalysisResult) -> Verdict {
    frame_work::note(frame_work::DatasetWalk::EvidenceValidation);
    analysis
        .data
        .validate_retained_evidence()
        .map_err(Into::into)
}

/// The samples `analysis` holds in memory, which the validator reads on the thread that asks.
fn held_in_memory(analysis: &AnalysisResult) -> usize {
    let held = |values: &rspice_results::waveform::WaveformValues| {
        values.in_memory().map_or(0, <[f64]>::len)
    };
    analysis
        .data
        .waveforms
        .iter()
        .map(|trace| {
            let complex = trace
                .data
                .complex
                .iter()
                .map(|complex| held(&complex.real) + held(&complex.imag))
                .sum::<usize>();
            held(&trace.data.x) + held(&trace.data.y) + complex
        })
        .sum()
}
