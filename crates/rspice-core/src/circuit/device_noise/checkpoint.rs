//! Accepted state for the engine's versioned transient checkpoint. The
//! materialized train itself can be large. Its seed and horizon reproduce
//! exactly the same samples, so only the mutable filter state is stored.

use super::{NoiseShaping, NoiseTrain, TransientDeviceNoise};
use crate::Value;

struct Input<'a>(&'a [u64]);

impl<'a> Input<'a> {
    fn take(&mut self) -> Result<u64, String> {
        let (word, tail) = self
            .0
            .split_first()
            .ok_or("truncated transient noise checkpoint")?;
        self.0 = tail;
        Ok(*word)
    }

    fn check(&mut self, expected: u64, name: &str) -> Result<(), String> {
        if self.take()? != expected {
            return Err(format!(
                "transient noise {name} does not match the checkpoint"
            ));
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value, String> {
        let x = Value::from_bits(self.take()?);
        x.is_finite()
            .then_some(x)
            .ok_or_else(|| "non-finite transient noise checkpoint state".into())
    }

    fn block(&mut self) -> Result<&'a [u64], String> {
        let len =
            usize::try_from(self.take()?).map_err(|_| "invalid transient noise block length")?;
        let (block, tail) = self
            .0
            .split_at_checked(len)
            .ok_or("truncated transient noise block")?;
        self.0 = tail;
        Ok(block)
    }
}

impl TransientDeviceNoise {
    pub(crate) fn checkpoint_words(&self) -> Vec<u64> {
        let mut words = Vec::with_capacity(4 + self.reference.len());
        words.push(self.reference.len() as u64);
        words.extend(self.reference.iter().map(|entry| entry.to_bits()));
        words.push(self.nt.to_bits());
        words.push(self.sample_count as u64);
        words.push(self.sources.len() as u64);
        for source in &self.sources {
            let (kind, seed) = match &source.train {
                NoiseTrain::Flat { stream_seed } => (0, stream_seed),
                NoiseTrain::Materialized {
                    stream_seed, fmin, ..
                } => (fmin.to_bits(), stream_seed),
            };
            words.extend([
                kind,
                *seed,
                source.amplitude.to_bits(),
                source.injections.len() as u64,
            ]);
            for injection in &source.injections {
                words.extend([
                    injection.node_pos as u64,
                    injection.node_neg as u64,
                    injection.gain.to_bits(),
                ]);
            }
            match &source.shaping {
                None => words.push(0),
                Some(NoiseShaping::Rational(filter)) => {
                    let state = &filter.committed;
                    words.extend([
                        1,
                        filter.warmup as u64,
                        state.absorbed as u64,
                        state.u.to_bits(),
                        state.prior_u.to_bits(),
                        state.z.len() as u64,
                    ]);
                    words.extend(
                        state
                            .z
                            .iter()
                            .chain(&state.prior_z)
                            .map(|entry| entry.to_bits()),
                    );
                }
                #[cfg(feature = "veriloga")]
                Some(NoiseShaping::History(history)) => {
                    let payload = history.checkpoint_words();
                    words.extend([2, payload.len() as u64]);
                    words.extend(payload);
                }
            }
        }
        words
    }

    /// Re-elaborate gains at the last actual refresh, which may precede the
    /// checkpoint when Newton's convergence tolerances suppress updates.
    pub(crate) fn checkpoint_bias(words: &[u64], dimension: usize) -> Result<Vec<Value>, String> {
        let block = Input(words).block()?;
        if block.len() != dimension {
            return Err("transient noise bias dimension does not match the checkpoint".into());
        }
        let mut input = Input(block);
        (0..dimension).map(|_| input.number()).collect()
    }

    /// Called only on a newly installed plan. A failed match aborts resume
    /// before the circuit can take its first trial.
    pub(crate) fn restore_words(
        &mut self,
        words: &[u64],
        time: Value,
        _reltol: Value,
    ) -> Result<(), String> {
        let mut input = Input(words);
        input.block()?;
        input.check(self.nt.to_bits(), "sample interval")?;
        let count = input.take()?;
        input.check(self.sources.len() as u64, "active source set")?;
        let samples = self.sample_index(time).map_or(0, |i| i + 1);
        for source in &mut self.sources {
            match source.train {
                NoiseTrain::Flat { stream_seed } => {
                    input.check(0, "train type")?;
                    input.check(stream_seed, "stream seed")?;
                }
                NoiseTrain::Materialized {
                    stream_seed, fmin, ..
                } => {
                    if count != self.sample_count as u64 || input.take()? != fmin.to_bits() {
                        return Err("transient noise horizon changed for a flicker or tabulated train. Resume a scheduled checkpoint with the original stop time.".into());
                    }
                    input.check(stream_seed, "stream seed")?;
                }
            }
            input.check(source.amplitude.to_bits(), "source amplitude")?;
            input.check(source.injections.len() as u64, "injection count")?;
            for injection in &source.injections {
                input.check(injection.node_pos as u64, "positive terminal")?;
                input.check(injection.node_neg as u64, "negative terminal")?;
                input.check(injection.gain.to_bits(), "gain")?;
            }
            match &mut source.shaping {
                None => input.check(0, "shaping")?,
                Some(NoiseShaping::Rational(filter)) => {
                    input.check(1, "shaping")?;
                    input.check(filter.warmup as u64, "filter warmup horizon")?;
                    let absorbed = filter
                        .warmup
                        .checked_add(samples)
                        .ok_or("noise sample index overflow")?;
                    input.check(absorbed as u64, "filter position")?;
                    let state = &mut filter.committed;
                    state.absorbed = absorbed;
                    state.u = input.number()?;
                    state.prior_u = input.number()?;
                    input.check(state.z.len() as u64, "filter order")?;
                    for entry in state.z.iter_mut().chain(&mut state.prior_z) {
                        *entry = input.number()?;
                    }
                }
                #[cfg(feature = "veriloga")]
                Some(NoiseShaping::History(history)) => {
                    input.check(2, "shaping")?;
                    history.restore_words(input.block()?, time, _reltol)?;
                }
            }
        }
        if !input.0.is_empty() {
            return Err("extraneous transient noise checkpoint state".into());
        }
        Ok(())
    }
}
