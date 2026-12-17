//! Keep only the windowed samples of an interrupted FFT. No solver rows
//! are replayed and a sample exactly on the seam belongs to the prefix.
use super::super::result_rows::TransientRows;
use super::{
    AbortSignal, Engine, Netlist, SimulationError, TransientFftHistory, TransientFftStream,
    TransientResult, Value, sample_time, uses_accurate_sampling,
};
use crate::netlist::AnalysisCommand;

fn signature(netlist: &Netlist, stop: Value) -> blake3::Hash {
    blake3::hash(
        format!(
            "fft-grid-v1 {stop:?} {:?} {:?} {}",
            netlist.fft_analyses,
            netlist.options.fft_mode.unwrap_or_default(),
            uses_accurate_sampling(netlist)
        )
        .as_bytes(),
    )
}

pub(super) fn matching<'a>(
    prefix: Option<&'a TransientFftHistory>,
    netlist: &Netlist,
    stop: Value,
    first: Value,
) -> Result<Option<&'a TransientFftHistory>, SimulationError> {
    // A store may already contain the prefix, or this may be an extension
    // of a shorter run, with a different implicit sample spacing.
    let Some(prefix) = prefix.filter(|h| h.time == first && h.stop == stop) else {
        return Ok(None);
    };
    if prefix.grid != signature(netlist, stop)
        || prefix.samples.len() != netlist.fft_analyses.len()
        || prefix
            .samples
            .iter()
            .zip(&netlist.fft_analyses)
            .any(|(values, card)| {
                let n = values.len();
                n > card.points
                    || (n != 0 && sample_time(card, stop, n - 1) > first)
                    || (n < card.points && sample_time(card, stop, n) <= first)
            })
    {
        return Err(SimulationError::Circuit(
            "checkpoint FFT history does not match the requested sample grid".into(),
        ));
    }
    Ok(Some(prefix))
}

pub(in crate::engine::transient) struct HistoryRecorder {
    stream: TransientFftStream,
    span: TransientResult,
    capacity: usize,
}

impl HistoryRecorder {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::engine::transient) fn new(
        engine: &Engine,
        netlist: &Netlist,
        shell: &TransientResult,
        first: Value,
        stop: Value,
        scheduled: bool,
        retain: bool,
        prefix: Option<&TransientFftHistory>,
    ) -> Result<Option<Self>, SimulationError> {
        if netlist.fft_analyses.is_empty() || !(scheduled || retain) {
            return Ok(None);
        }
        let target = netlist
            .analyses
            .iter()
            .find_map(|cmd| match cmd {
                AnalysisCommand::Tran { stop, .. } => Some(*stop),
                _ => None,
            })
            .unwrap_or(stop)
            .max(stop);
        if !scheduled && target == stop {
            return Ok(None);
        }
        let Some(stream) = engine.transient_fft_stream_with_history(
            netlist,
            shell,
            target,
            (first, target),
            prefix,
        )?
        else {
            return Ok(None);
        };
        // Never upgrade a missing prefix into a complete checkpoint.
        if stream.cards.iter().any(|card| !card.status.is_complete()) {
            return Ok(None);
        }
        let width = shell
            .voltages
            .len()
            .saturating_add(shell.branch_currents.len())
            .saturating_add(1);
        let capacity = (engine.config.resource_limits.max_result_values / width).clamp(1, 128);
        let mut span = shell.clone();
        span.time.clear();
        span.step_sizes.clear();
        for trace in &mut span.device_op_traces {
            trace.values.clear();
        }
        for trace in &mut span.store_traces {
            trace.values.clear();
        }
        Ok(Some(Self {
            stream,
            span,
            capacity,
        }))
    }

    /// Only accepted, published points are passed here. Resolve operands
    /// in small spans using the same evaluator as a disk-backed FFT.
    pub(in crate::engine::transient) fn accepted(
        recorder: &mut Option<Self>,
        rows: &TransientRows<'_>,
        shell: &TransientResult,
        netlist: &Netlist,
        due: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Option<TransientFftHistory>, SimulationError> {
        let Some(this) = recorder else {
            return Ok(None);
        };
        if shell.current_impulses.is_some() || shell.voltage_impulses.is_some() || rows.stopped() {
            // A finite sample prefix cannot represent impulsive charge.
            *recorder = None;
            return Ok(None);
        }
        let row = rows.last_row();
        let layout = rows.layout();
        let span = &mut this.span;
        span.time.push(rows.time());
        for (node, value) in row.node_voltages() {
            span.voltages[node].push(value);
        }
        for (branch, value) in row.branch_currents() {
            span.branch_currents[branch].push(value);
        }
        if let Some(slot) = layout.step_slot() {
            span.step_sizes.push(row.values[slot]);
        } else if let Some(&step) = shell.step_sizes.last() {
            span.step_sizes.push(step);
        }
        for (i, trace) in span.store_traces.iter_mut().enumerate() {
            if let Some(slot) = layout.store_slots() {
                trace.values.push(row.values[slot + i]);
            } else if let Some(&value) = shell.store_traces[i].values.last() {
                trace.values.push(value);
            }
        }
        for (i, trace) in span.device_op_traces.iter_mut().enumerate() {
            if let Some(slot) = layout.device_op_slots() {
                if let Some(&value) = row.values.get(slot + i) {
                    trace.values.push(value);
                }
            } else if let Some(&value) = shell.device_op_traces[i].values.last() {
                trace.values.push(value);
            }
        }
        if due || span.time.len() >= this.capacity {
            match this.stream.rows(netlist, span, abort) {
                Ok(()) => {}
                Err(SimulationError::Aborted) => return Err(SimulationError::Aborted),
                // Some operands need signals made available only after the
                // run. Leave the checkpoint incomplete for these cases.
                Err(_) => {
                    *recorder = None;
                    return Ok(None);
                }
            }
            span.time.clear();
            span.step_sizes.clear();
            for column in span.voltages.iter_mut().chain(&mut span.branch_currents) {
                column.clear();
            }
            for trace in &mut span.device_op_traces {
                trace.values.clear();
            }
            for trace in &mut span.store_traces {
                trace.values.clear();
            }
        }
        if !due || rows.time() >= this.stream.transient_stop {
            return Ok(None);
        }
        let samples = this
            .stream
            .cards
            .iter()
            .map(|card| card.record.input.iter().map(|v| v.re).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        Ok(Some(TransientFftHistory {
            time: rows.time(),
            stop: this.stream.transient_stop,
            grid: signature(netlist, this.stream.transient_stop),
            samples: std::sync::Arc::new(samples),
        }))
    }
}
