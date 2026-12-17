//! Optional v1 tail. Checkpoints without this section still load, but cannot
//! supply pre-seam FFT samples. The netlist identity covers the complete FFT
//! cards. The grid signature also protects standalone sink read-back.
use super::{
    AbortSignal, CheckpointLines, CheckpointParseBudget, SimulationError, Value,
    allocate_checkpoint_rows, read_value_vector, write_value_vector,
};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub struct TransientFftHistory {
    pub(in crate::engine::transient) time: Value,
    pub(in crate::engine::transient) stop: Value,
    pub(in crate::engine::transient) grid: blake3::Hash,
    pub(in crate::engine::transient) samples: Arc<Vec<Vec<Value>>>,
}

impl TransientFftHistory {
    pub(super) fn validate(&self, time: Value) -> Result<(), String> {
        if self.time != time
            || !self.stop.is_finite()
            || self.stop <= time
            || self.samples.is_empty()
            || !self.samples.iter().flatten().all(|v| v.is_finite())
        {
            return Err("invalid checkpoint FFT history".into());
        }
        Ok(())
    }

    pub(super) fn retained_values(&self) -> usize {
        self.samples.iter().fold(7usize, |n, card| {
            n.saturating_add(1).saturating_add(card.len())
        })
    }

    pub(super) fn write(
        &self,
        out: &mut String,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        out.push_str(&format!(
            "fft_history 1 {} {} {}\n",
            self.stop,
            self.grid,
            self.samples.len()
        ));
        for card in self.samples.iter() {
            write_value_vector(out, "fft_samples", card, abort)?;
        }
        Ok(())
    }
}

pub(super) fn read(
    lines: &mut CheckpointLines<'_>,
    budget: &mut CheckpointParseBudget,
    time: Value,
) -> Result<Option<TransientFftHistory>, String> {
    if !lines
        .inner
        .clone()
        .next()
        .is_some_and(|line| line.starts_with("fft_history "))
    {
        return Ok(None);
    }
    let mut fields = lines
        .next()
        .ok_or("missing FFT history")?
        .split_whitespace();
    let bad = "bad FFT history header";
    if fields.next() != Some("fft_history") || fields.next() != Some("1") {
        return Err("unsupported FFT history version".into());
    }
    let stop = fields
        .next()
        .ok_or(bad)?
        .parse::<Value>()
        .map_err(|_| bad)?;
    let grid = blake3::Hash::from_hex(fields.next().ok_or(bad)?).map_err(|_| bad)?;
    let count = fields
        .next()
        .ok_or(bad)?
        .parse::<usize>()
        .map_err(|_| bad)?;
    if fields.next().is_some() {
        return Err(bad.into());
    }
    let mut samples = allocate_checkpoint_rows(lines, count, "FFT history", budget)?;
    for _ in 0..count {
        samples.push(read_value_vector(lines, "fft_samples", budget)?);
    }
    Ok(Some(TransientFftHistory {
        time,
        stop,
        grid,
        samples: Arc::new(samples),
    }))
}
