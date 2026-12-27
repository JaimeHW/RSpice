//! Only accepted state is stored. Re-elaboration supplies the topology and
//! immutable coefficients, which are checked before the history is applied.

use super::{Interval, NoiseHistory, Span, Transfer};
use crate::device::{CheckpointWordDecoder as Decoder, CheckpointWordEncoder as Encoder};
use crate::laplace::LaplaceCheckpoint;

fn finite(decoder: &mut Decoder<'_>, name: &str) -> Result<f64, String> {
    let value = decoder.float(name)?;
    if !value.is_finite() {
        return Err(format!("non-finite {name} in noise history"));
    }
    Ok(value)
}

impl NoiseHistory {
    /// Lossless accepted history for the transient checkpoint's noise section.
    pub fn checkpoint_words(&self) -> Vec<u64> {
        let mut out = Encoder::default();
        out.float(self.started);
        out.float(self.time);
        out.word(self.stages.len() as u64);
        for stage in &self.stages {
            out.float(stage.accepted);
            out.float(stage.prior_input);
            out.float(stage.terms.input);
            out.word(stage.terms.prior.len() as u64);
            for &(slot, gain) in &stage.terms.prior {
                out.word(slot as u64);
                out.float(gain);
            }
            match &stage.transfer {
                Transfer::Operand | Transfer::Product(_) => unreachable!("no product memory stage"),
                Transfer::Derivative => out.word(0),
                Transfer::Integral => {
                    out.word(1);
                    if let Some(branch) = stage.circular {
                        out.word(branch.slot as u64);
                        out.float(branch.phase);
                        out.float(branch.modulus);
                        out.float(branch.offset);
                    } else {
                        out.word(u64::MAX);
                    }
                }
                Transfer::Delay(delay) => {
                    out.word(2);
                    out.float(*delay);
                    out.word(stage.history.len() as u64);
                    for interval in &stage.history {
                        out.float(interval.begin);
                        out.float(interval.end);
                        out.float(interval.value.start);
                        out.float(interval.value.before_end);
                        out.float(interval.value.end);
                    }
                }
                Transfer::Laplace(id, filter) => {
                    out.word(3);
                    out.word(*id as u64);
                    let state = filter.checkpoint();
                    out.floats(&state.state);
                    out.floats(&state.older_state);
                    out.floats(&state.derivative);
                }
                Transfer::Zi(id, filter) => {
                    out.word(4);
                    out.word(*id as u64);
                    out.float(stage.zi_timing.0);
                    out.zi(&filter.checkpoint());
                }
            }
        }
        out.words
    }

    /// Install a checkpoint on a freshly elaborated, matching noise path.
    /// Failures never publish partly restored operator histories.
    pub fn restore_words(&mut self, words: &[u64], time: f64, reltol: f64) -> Result<(), String> {
        let mut decoded = self.clone();
        let mut input = Decoder::new(words);
        decoded.started = finite(&mut input, "noise activation time")?;
        decoded.time = finite(&mut input, "noise acceptance time")?;
        if decoded.started < 0.0
            || decoded.started > time
            || decoded.time != time
            || input.word("noise stages")? != decoded.stages.len() as u64
        {
            return Err("noise history time or stage count does not match".into());
        }
        for (index, stage) in decoded.stages.iter_mut().enumerate() {
            stage.accepted = finite(&mut input, "accepted output")?;
            stage.prior_input = finite(&mut input, "accepted input")?;
            stage.terms.input = finite(&mut input, "input gain")?;
            if input.word("feed count")? != stage.terms.prior.len() as u64 {
                return Err("noise stage input count does not match".into());
            }
            for (slot, gain) in &mut stage.terms.prior {
                if input.word("feed slot")? != *slot as u64 {
                    return Err("noise stage input slot does not match".into());
                }
                *gain = finite(&mut input, "feed gain")?;
            }
            match (&mut stage.transfer, input.word("operator")?) {
                (Transfer::Derivative, 0) => {}
                (Transfer::Integral, 1) => {
                    let slot = input.word("integral slot")?;
                    match stage.circular {
                        None if slot == u64::MAX => {}
                        Some(branch)
                            if slot == branch.slot as u64
                                && input.float("phase")? == branch.phase
                                && input.float("modulus")? == branch.modulus
                                && input.float("offset")? == branch.offset => {}
                        _ => return Err("noise integrator branch does not match".into()),
                    }
                }
                (Transfer::Delay(delay), 2) if input.float("delay")? == *delay => {
                    stage.history.clear();
                    let count = input.length("delay history", 5)?;
                    for _ in 0..count {
                        let begin = finite(&mut input, "delay begin")?;
                        let end = finite(&mut input, "delay end")?;
                        if begin < decoded.started
                            || begin >= end
                            || end > time
                            || stage.history.back().is_some_and(|last| last.end != begin)
                        {
                            return Err("inconsistent noise delay history".into());
                        }
                        stage.history.push_back(Interval {
                            begin,
                            end,
                            value: Span {
                                start: finite(&mut input, "delay start value")?,
                                before_end: finite(&mut input, "delay left limit")?,
                                end: finite(&mut input, "delay end value")?,
                            },
                        });
                    }
                    if *delay > 0.0
                        && time > decoded.started
                        && stage.history.back().is_none_or(|last| last.end != time)
                    {
                        return Err("incomplete noise delay history".into());
                    }
                }
                (Transfer::Laplace(id, filter), 3) if input.word("Laplace slot")? == *id as u64 => {
                    let state = LaplaceCheckpoint {
                        state: input.floats("Laplace state")?,
                        older_state: input.floats("Laplace older state")?,
                        derivative: input.floats("Laplace derivative")?,
                    };
                    filter
                        .validate_checkpoint(&state)
                        .map_err(|err| err.to_string())?;
                    filter.restore_checkpoint(&state);
                }
                (Transfer::Zi(id, filter), 4)
                    if input.word("Zi slot")? == *id as u64
                        && input.float("transition")? == stage.zi_timing.0 =>
                {
                    let state = input.zi(index)?;
                    if !state.definition_frozen
                        || state.accepted_time != Some(time)
                        || filter.definition()
                            != (
                                &state.num[..],
                                &state.den[..],
                                state.period,
                                state.first_transition,
                            )
                    {
                        return Err("sampled noise definition or time does not match".into());
                    }
                    filter
                        .validate_checkpoint(&state)
                        .map_err(|err| err.to_string())?;
                    filter.restore_checkpoint(&state);
                }
                _ => {
                    return Err(format!(
                        "noise operator {index} does not match the checkpoint"
                    ));
                }
            }
        }
        input.finish()?;
        if !self.same_dynamics(&decoded, reltol) {
            return Err("noise history input dynamics do not match".into());
        }
        *self = decoded;
        Ok(())
    }
}
