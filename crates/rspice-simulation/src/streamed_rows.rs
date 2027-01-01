//! The rows of a transient that solves where its host cannot reach them, kept as they arrive.
//!
//! A browser solves in a worker with a memory of its own, and Stop ends the worker at once: what
//! the solver had written goes with it. The worker sends every point it accepts for the live
//! plot, which thins what it holds and lets points go while the page is busy. The runner keeps
//! each of the same points here, so a run that is stopped or fails leaves its host the rows the
//! solver came to, as a desktop run does.

#[cfg(target_arch = "wasm32")]
use std::sync::{Arc, Mutex};

use rspice_results::waveform::{SampledWaveform, WaveformValues};

use crate::execution::run_memory::BROWSER_MEMORY_BYTES;
use crate::live_transient::TransientSampleDelta;
use crate::results::SimulationResult;
use crate::runner::{PartialRows, RowsLeftOut};

/// The most memory the rows take: an eighth of what a browser tab can address. A column takes up
/// to twice its values as it grows, and the page holds the run's other results beside them.
const MOST_BYTES: u64 = BROWSER_MEMORY_BYTES / 8;

/// The rows as the runner and what receives the worker's messages share them.
#[cfg(target_arch = "wasm32")]
pub(crate) type StreamedRowsSlot = Arc<Mutex<StreamedRows>>;

/// Room for the rows of a transient whose result starts at `start_time`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn slot(start_time: f64) -> StreamedRowsSlot {
    Arc::new(Mutex::new(StreamedRows::from(start_time)))
}

/// Every row a transient sent, from its first one until [`MOST_BYTES`]; from there on, only how
/// many more there were. What is kept therefore never has a gap.
pub(crate) struct StreamedRows {
    /// Where the transient's result starts.
    start_time: f64,
    most_bytes: u64,
    time: Vec<f64>,
    signals: Vec<StreamedSignal>,
    left_out: Option<RowsLeftOut>,
}

struct StreamedSignal {
    name: String,
    unit: String,
    values: Vec<f64>,
}

impl StreamedRows {
    /// The rows of a transient whose result starts at `start_time`.
    pub(crate) fn from(start_time: f64) -> Self {
        Self::bounded(start_time, MOST_BYTES)
    }

    fn bounded(start_time: f64, most_bytes: u64) -> Self {
        Self {
            start_time,
            most_bytes,
            time: Vec::new(),
            signals: Vec::new(),
            left_out: None,
        }
    }

    /// Let go of every row, as of a run that came to its result.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn clear(&mut self) {
        *self = Self::bounded(self.start_time, self.most_bytes);
    }

    /// Keep the row of `sample`. A run sends the same signals, in the same order, in every one.
    pub(crate) fn push(&mut self, sample: &TransientSampleDelta) {
        if self.time.is_empty() && self.left_out.is_none() {
            self.signals = sample
                .waveforms
                .iter()
                .map(|signal| StreamedSignal {
                    name: signal.name.to_string(),
                    unit: signal.y_unit.to_string(),
                    values: Vec::new(),
                })
                .collect();
        }
        let row_bytes = (self.signals.len() as u64 + 1) * size_of::<f64>() as u64;
        let fits = (self.time.len() as u64 + 1).saturating_mul(row_bytes) <= self.most_bytes;
        if self.left_out.is_some() || !fits || sample.waveforms.len() != self.signals.len() {
            let left_out = self.left_out.get_or_insert(RowsLeftOut {
                kept_to_s: self.time.last().copied().unwrap_or(self.start_time),
                rows: 0,
                solved_to_s: sample.time,
            });
            left_out.rows += 1;
            left_out.solved_to_s = sample.time;
            return;
        }
        self.time.push(sample.time);
        for (signal, sent) in self.signals.iter_mut().zip(&sample.waveforms) {
            signal.values.push(sent.value);
        }
    }

    /// The rows as the result of a transient that came no further, in place of what was kept;
    /// `None` where it ended before the first row its result shows.
    ///
    /// Nothing is measured over them, as over a desktop run's: a figure of the part the run
    /// solved is not the run's.
    pub(crate) fn take(&mut self) -> Option<PartialRows> {
        let mut time = std::mem::take(&mut self.time);
        let signals = std::mem::take(&mut self.signals);
        let left_out = self.left_out.take();
        let first = time.partition_point(|at| *at < self.start_time);
        let after = *time.get(first)?;
        // A result that starts between two rows starts on the line between them.
        let lead = first
            .checked_sub(1)
            .filter(|_| after > self.start_time)
            .map(|before| (self.start_time - time[before]) / (after - time[before]));
        keep_from(&mut time, first, lead);
        if lead.is_some() {
            time[0] = self.start_time;
        }
        // One axis for every waveform: each holds the same allocation.
        let time = WaveformValues::from(time);
        let waveforms = signals
            .into_iter()
            .map(|mut signal| {
                keep_from(&mut signal.values, first, lead);
                let waveform = SampledWaveform::new_time_domain_in_unit(
                    &signal.name,
                    time.clone(),
                    signal.values,
                    signal.unit,
                );
                (signal.name, waveform)
            })
            .collect();
        Some(PartialRows {
            result: SimulationResult::Transient {
                time,
                waveforms,
                measurements: Vec::new(),
                periodic_state: None,
                convergence: Default::default(),
                events: Default::default(),
                spectra: Vec::new(),
                hdl_output: Vec::new(),
                module_variables: Vec::new(),
                checks: Default::default(),
                store: None,
            },
            left_out,
        })
    }
}

/// Drop what `values` has before row `first`; with `lead`, the value that far from the row before
/// it to it takes the place of the row before.
fn keep_from(values: &mut Vec<f64>, first: usize, lead: Option<f64>) {
    match lead {
        Some(fraction) => {
            values.drain(..first - 1);
            values[0] += fraction * (values[1] - values[0]);
        }
        None => {
            values.drain(..first);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use rspice_core::abort_signal::{AbortSignal, TransientSample};
    use rspice_simulation_contract::config::{AnalysisConfig, TransientAnalysisConfig};

    use super::*;
    use crate::engine_bridge::EngineBridge;
    #[cfg(not(target_arch = "wasm32"))]
    use crate::error::SimulationError;
    use crate::live_transient::{LiveTransientPublisher, LiveTransientQueue};

    const DECK: &str = "* streamed rows
V1 in 0 PULSE(0 1 0 1u 1u 50u 100u)
R1 in out 1k
C1 out 0 10n
.tran 0.1u 300u
.end
";

    /// Sends each point a run accepts to `rows`, as the worker does, and stops the run at `stop`.
    struct Worker<'a> {
        publisher: LiveTransientPublisher,
        queue: Arc<Mutex<LiveTransientQueue>>,
        rows: &'a Mutex<StreamedRows>,
        stop: f64,
        reached: Mutex<f64>,
    }

    impl<'a> Worker<'a> {
        fn sending(rows: &'a Mutex<StreamedRows>, stop: f64) -> Self {
            let queue = Arc::new(Mutex::new(LiveTransientQueue::default()));
            Self {
                publisher: LiveTransientPublisher::new(Some(Arc::clone(&queue)), None),
                queue,
                rows,
                stop,
                reached: Mutex::new(0.0),
            }
        }
    }

    impl AbortSignal for Worker<'_> {
        fn is_aborted(&self) -> bool {
            *self.reached.lock().unwrap() >= self.stop
        }

        fn observe_transient_sample(&self, sample: TransientSample<'_>) {
            *self.reached.lock().unwrap() = sample.time;
            self.publisher.observe(sample);
            for sent in self.queue.lock().unwrap().drain() {
                self.rows.lock().unwrap().push(&sent);
            }
        }
    }

    fn config(start_time: f64) -> AnalysisConfig {
        AnalysisConfig::Transient(TransientAnalysisConfig {
            stop_time: 300e-6,
            step_time: 0.1e-6,
            start_time,
            ..Default::default()
        })
    }

    /// What [`DECK`] leaves in the page when it is stopped at `stop`, and in a desktop's host.
    #[cfg(not(target_arch = "wasm32"))]
    fn stopped(start_time: f64, stop: f64) -> (Option<PartialRows>, Option<SimulationResult>) {
        let rows = Mutex::new(StreamedRows::from(start_time));
        let slot = crate::partial_transient::PartialTransientSlot::default();
        let installed = crate::partial_transient::install(
            crate::partial_transient::PartialTransient::of(&slot),
        );
        let result = EngineBridge::new().run_with_abort(
            &config(start_time),
            DECK,
            &Worker::sending(&rows, stop),
        );
        drop(installed);
        assert!(matches!(result, Err(SimulationError::Aborted)));
        let streamed = rows.lock().unwrap().take();
        let desktop = slot.lock().unwrap().take();
        (streamed, desktop)
    }

    fn columns(result: SimulationResult) -> std::collections::BTreeMap<String, Vec<u64>> {
        let SimulationResult::Transient {
            time, waveforms, ..
        } = result
        else {
            panic!("a transient");
        };
        let bits = |values: &WaveformValues| {
            let values = values.read_whole().expect("the samples are read");
            values.iter().map(|value| value.to_bits()).collect()
        };
        waveforms
            .iter()
            .map(|(name, waveform)| (name.clone(), bits(&waveform.y_values)))
            .chain([("the time".to_owned(), bits(&time))])
            .collect()
    }

    /// A run stopped in the browser keeps the rows a desktop run stopped at the same point does:
    /// the same signals, from the same start, each sample the same.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_run_stopped_in_the_browser_keeps_the_rows_the_desktop_keeps() {
        for start_time in [0.0, 33.3e-6] {
            let (streamed, desktop) = stopped(start_time, 150e-6);
            let streamed = streamed.expect("the page has the rows");
            assert_eq!(streamed.left_out, None);
            let streamed = columns(streamed.result);
            assert!(streamed["the time"].len() > 100);
            assert_eq!(streamed["the time"][0], start_time.to_bits());
            assert_eq!(streamed, columns(desktop.expect("the host has the rows")));
        }
    }

    /// A run stopped before its result starts keeps nothing, as on the desktop.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_run_stopped_in_the_browser_before_its_result_starts_keeps_nothing() {
        let (streamed, desktop) = stopped(33.3e-6, 5e-6);
        assert!(streamed.is_none());
        assert!(desktop.is_none());
    }

    /// Past the most memory they may take, the rows end, with no gap before, and say how many
    /// more the run solved and how far it came.
    #[test]
    fn rows_past_the_memory_limit_are_counted_and_leave_no_gap() {
        let whole = Mutex::new(StreamedRows::from(0.0));
        let solve = |rows: &Mutex<StreamedRows>| {
            EngineBridge::new()
                .run_with_abort(&config(0.0), DECK, &Worker::sending(rows, f64::INFINITY))
                .expect("the run solves");
        };
        solve(&whole);
        let whole = columns(whole.into_inner().unwrap().take().unwrap().result);
        // Room for fifty rows and a part of the next.
        let row_bytes = 8 * whole.len() as u64;
        let bounded = Mutex::new(StreamedRows::bounded(0.0, row_bytes * 50 + row_bytes / 2));
        solve(&bounded);
        let bounded = bounded.into_inner().unwrap().take().unwrap();
        let time = &whole["the time"];
        assert_eq!(
            bounded.left_out,
            Some(RowsLeftOut {
                kept_to_s: f64::from_bits(time[49]),
                rows: time.len() as u64 - 50,
                solved_to_s: f64::from_bits(*time.last().unwrap()),
            })
        );
        for (name, kept) in columns(bounded.result) {
            assert_eq!(kept, whole[&name][..50], "{name}");
        }
    }
}
