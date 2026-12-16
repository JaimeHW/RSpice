//! Time-domain noise paths that need actual operator history. Calls are in
//! evaluation order, so a candidate can feed each operator from the same
//! held source and the earlier outputs without mutating accepted histories.

use super::{Calls, Cut, DescriptorIndex, Place, SmallSignalDescriptor, Transfer};
use crate::vm::VmError;
use num_complex::Complex64;
use std::collections::VecDeque;

/// Exact frequency descriptor or a causal history for one noise input.
#[derive(Clone, Debug)]
pub enum TransientNoiseTransfer {
    Rational(SmallSignalDescriptor),
    History(NoiseHistory),
}

/// A value over (begin, end]. Its right limit at begin is distinct from the
/// previous interval's left limit. In particular a held input is horizontal,
/// never a ramp across a sample boundary.
#[derive(Clone, Copy, Debug, Default)]
struct Span {
    start: f64,
    end: f64,
}

impl Span {
    fn held(value: f64) -> Self {
        Self {
            start: value,
            end: value,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Interval {
    begin: f64,
    end: f64,
    value: Span,
}

fn coincident(a: f64, b: f64) -> bool {
    (a - b).abs() <= 16.0 * f64::EPSILON * a.abs().max(b.abs())
}

impl Interval {
    fn interpolate(&self, time: f64) -> f64 {
        if self.value.start == self.value.end || time <= self.begin {
            return self.value.start;
        }
        if time >= self.end {
            return self.value.end;
        }
        let weight = (time - self.begin) / (self.end - self.begin);
        (1.0 - weight) * self.value.start + weight * self.value.end
    }
}

/// All samples left of the delay window can be discarded. Read from the
/// in-flight interval when the delay is shorter than this candidate step.
fn delayed(history: &VecDeque<Interval>, current: Interval, delay: f64) -> Span {
    let first = history.front().unwrap_or(&current).begin + delay;
    let read = |time: f64, right: bool| {
        if (time < first && !coincident(time, first)) || (!right && coincident(time, first)) {
            return 0.0;
        }
        let index = history.partition_point(|interval| {
            let edge = interval.end + delay;
            if coincident(edge, time) {
                right
            } else {
                edge < time
            }
        });
        history
            .get(index)
            .unwrap_or(&current)
            .interpolate(time - delay)
    };
    Span {
        start: read(current.begin, true),
        end: read(current.end, false),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Terms {
    input: f64,
    prior: Vec<(usize, f64)>,
}

impl Terms {
    fn value(&self, source: f64, values: &[Span]) -> Span {
        let mut result = Span::held(self.input * source);
        for &(index, weight) in &self.prior {
            result.start += values[index].start * weight;
            result.end += values[index].end * weight;
        }
        result
    }

    fn transfer(&self, values: &[Complex64]) -> Complex64 {
        self.prior
            .iter()
            .fold(Complex64::from(self.input), |sum, &(index, weight)| {
                sum + weight * values[index]
            })
    }
}

#[derive(Clone, Debug)]
struct Stage {
    terms: Terms,
    transfer: Transfer,
    history: VecDeque<Interval>,
    accepted: f64,
    prior_input: f64,
}

/// An accepted-only noise history for one process. Outputs share the same
/// source and operator values, even if their injection polarities differ.
#[derive(Clone, Debug)]
pub struct NoiseHistory {
    stages: Vec<Stage>,
    outputs: Vec<Terms>,
    time: f64,
}

impl Calls {
    /// Keep only calls feeding the chosen process. One measurement can also
    /// contain other processes, including calls with a different state shape.
    pub(crate) fn noise_history(
        &self,
        statics: &[f64],
        place: impl Fn(usize) -> Option<Place>,
        fixed: &[(DescriptorIndex, DescriptorIndex, f64)],
        count: usize,
    ) -> Result<Option<NoiseHistory>, VmError> {
        let mut used = vec![false; self.cuts.len()];
        for &(entry, call, gain) in &self.entries {
            if gain != 0.0 && place(entry).is_some() {
                used[call] = true;
            }
        }
        for i in (0..used.len()).rev() {
            if used[i] {
                for &(source, weight) in &self.feeds[i] {
                    if weight != 0.0 {
                        used[source] = true;
                    }
                }
            }
        }
        if !self
            .cuts
            .iter()
            .zip(&used)
            .any(|((cut, _), &live)| live && matches!(cut, Cut::Delay { .. }))
        {
            return Ok(None);
        }
        let mut stages = Vec::new();
        let mut index = vec![0; used.len()];
        for (i, &(_, class)) in self.cuts.iter().enumerate() {
            if !used[i] {
                continue;
            }
            let mut transfer = self.transfers[class].clone();
            match &mut transfer {
                Transfer::Laplace(_, filter) => filter.reset(),
                Transfer::Zi(_, _) => return Err(VmError::NonRationalOperator(super::ZI)),
                _ => {}
            }
            index[i] = stages.len();
            stages.push(Stage {
                terms: Terms {
                    input: self.inputs[i],
                    prior: self.feeds[i]
                        .iter()
                        .filter(|(_, w)| *w != 0.0)
                        .map(|&(source, weight)| (index[source], weight))
                        .collect(),
                },
                transfer,
                history: VecDeque::new(),
                accepted: 0.0,
                prior_input: 0.0,
            });
        }
        let mut outputs = vec![Terms::default(); count];
        for &(row, _, gain) in fixed {
            if let DescriptorIndex::Circuit(i) = row {
                outputs[i].input += gain;
            }
        }
        for (entry, &gain) in statics.iter().enumerate() {
            if let Some(Place {
                row: DescriptorIndex::Circuit(i),
                ..
            }) = place(entry)
            {
                outputs[i].input += gain;
            }
        }
        for &(entry, call, gain) in &self.entries {
            if let Some(Place {
                row: DescriptorIndex::Circuit(i),
                ..
            }) = place(entry)
            {
                outputs[i].prior.push((index[call], gain));
            }
        }
        Ok(Some(NoiseHistory {
            stages,
            outputs,
            time: 0.0,
        }))
    }
}

/// Most paths use one or two calls. Keep their trial values on the stack.
fn with_spans<R>(len: usize, visit: impl FnOnce(&mut [Span]) -> R) -> R {
    let mut local = [Span::default(); 8];
    if len <= local.len() {
        visit(&mut local[..len])
    } else {
        visit(&mut vec![Span::default(); len])
    }
}

impl NoiseHistory {
    /// Newly active processes have no input history before their activation.
    pub fn start_at(&mut self, time: f64) {
        self.time = time;
    }

    /// Validate this time-domain representation against the independently
    /// evaluated frequency-domain gains before installing any histories.
    pub fn gains(&self, frequency: f64) -> Result<Vec<Complex64>, VmError> {
        let mut values = Vec::with_capacity(self.stages.len());
        for stage in &self.stages {
            values.push(stage.terms.transfer(&values) * stage.transfer.response(frequency)?);
        }
        Ok(self
            .outputs
            .iter()
            .map(|terms| terms.transfer(&values))
            .collect())
    }

    /// The shifted noise clocks reaching any delayed stage, including
    /// cascaded paths. Bound expansion even when paths reconverge.
    pub fn delay_offsets(&self, limit: usize) -> Result<Vec<f64>, VmError> {
        let mut clocks: Vec<Vec<f64>> = Vec::new();
        let mut delayed = Vec::new();
        for stage in &self.stages {
            let mut offsets = Vec::new();
            if stage.terms.input != 0.0 {
                offsets.push(0.0);
            }
            for &(source, _) in &stage.terms.prior {
                offsets.extend_from_slice(&clocks[source]);
                offsets.sort_unstable_by(f64::total_cmp);
                offsets.dedup();
                if offsets.len() > limit {
                    return Err(VmError::InvalidRuntimeConfiguration(
                        "too many delayed noise clocks".into(),
                    ));
                }
            }
            if let Transfer::Delay(delay) = stage.transfer {
                for offset in &mut offsets {
                    *offset += delay;
                    if *offset > 0.0 {
                        delayed.push(*offset);
                    }
                }
            }
            clocks.push(offsets);
        }
        delayed.sort_unstable_by(f64::total_cmp);
        delayed.dedup();
        Ok(delayed)
    }

    /// A refresh can change output weights, never the state transition that
    /// produced the accepted history.
    pub fn same_dynamics(&self, other: &Self, reltol: f64) -> bool {
        let close = |a: f64, b: f64| a == b || (a - b).abs() <= reltol * a.abs().max(b.abs());
        self.stages.len() == other.stages.len()
            && self.stages.iter().zip(&other.stages).all(|(left, right)| {
                close(left.terms.input, right.terms.input)
                    && left.terms.prior.len() == right.terms.prior.len()
                    && left
                        .terms
                        .prior
                        .iter()
                        .zip(&right.terms.prior)
                        .all(|(&(i, x), &(j, y))| i == j && close(x, y))
                    && match (&left.transfer, &right.transfer) {
                        (Transfer::Delay(a), Transfer::Delay(b)) => a == b,
                        (Transfer::Derivative, Transfer::Derivative)
                        | (Transfer::Integral, Transfer::Integral) => true,
                        (Transfer::Laplace(id, a), Transfer::Laplace(other_id, b))
                            if id == other_id =>
                        {
                            match (a.realization(), b.realization()) {
                                (Ok(a), Ok(b)) => {
                                    a.a == b.a && a.b == b.b && a.c == b.c && a.d == b.d
                                }
                                _ => false,
                            }
                        }
                        _ => false,
                    }
            })
    }

    pub fn refresh_outputs(&mut self, current: Self) {
        self.outputs = current.outputs;
    }

    fn values(&self, time: f64, source: f64, values: &mut [Span]) -> Result<(), VmError> {
        let dt = time - self.time;
        for (i, stage) in self.stages.iter().enumerate() {
            if dt <= 0.0 {
                values[i] = Span::held(stage.accepted);
                continue;
            }
            let input = stage.terms.value(source, &values[..i]);
            let output = match &stage.transfer {
                Transfer::Delay(delay) => delayed(
                    &stage.history,
                    Interval {
                        begin: self.time,
                        end: time,
                        value: input,
                    },
                    *delay,
                ),
                Transfer::Integral => Span {
                    start: stage.accepted,
                    end: stage.accepted + input.end * dt,
                },
                Transfer::Derivative => Span::held((input.end - stage.prior_input) / dt),
                Transfer::Laplace(_, filter) => {
                    let (d, end) = filter
                        .noise_output(input.end, dt)
                        .map_err(|err| VmError::InvalidNumericResult(err.to_string()))?;
                    Span {
                        start: stage.accepted + d * (input.start - stage.prior_input),
                        end,
                    }
                }
                Transfer::Zi(_, _) => return Err(VmError::NonRationalOperator(super::ZI)),
            };
            values[i] = output;
        }
        Ok(())
    }

    /// Evaluate without changing any accepted state. A rejected trial cannot
    /// change a delay buffer or consume a sample from the input train.
    pub fn evaluate(
        &self,
        time: f64,
        source: f64,
        mut visit: impl FnMut(usize, f64),
    ) -> Result<(), VmError> {
        with_spans(self.stages.len(), |values| {
            self.values(time, source, values)?;
            for (i, output) in self.outputs.iter().enumerate() {
                visit(i, output.value(source, values).end);
            }
            Ok(())
        })
    }

    /// Accept the interval once, before the bias refresh changes its gains.
    pub fn commit(&mut self, time: f64, source: f64) -> Result<(), VmError> {
        if time <= self.time {
            return Ok(());
        }
        with_spans(self.stages.len(), |values| {
            self.values(time, source, values)?;
            for (i, stage) in self.stages.iter_mut().enumerate() {
                let input = stage.terms.value(source, &values[..i]);
                match &mut stage.transfer {
                    Transfer::Delay(delay) => {
                        while stage
                            .history
                            .front()
                            .is_some_and(|k| k.end + *delay <= time)
                        {
                            stage.history.pop_front();
                        }
                        if *delay > 0.0 {
                            if let Some(previous) = stage.history.back_mut()
                                && previous.value.start == input.start
                                && previous.value.end == input.start
                                && input.start == input.end
                            {
                                previous.end = time;
                            } else {
                                stage.history.push_back(Interval {
                                    begin: self.time,
                                    end: time,
                                    value: input,
                                });
                            }
                        }
                    }
                    Transfer::Laplace(_, filter) => {
                        filter
                            .step(input.end, time - self.time)
                            .map_err(|err| VmError::InvalidNumericResult(err.to_string()))?;
                        filter.commit();
                    }
                    _ => {}
                }
                stage.prior_input = input.end;
                stage.accepted = values[i].end;
            }
            self.time = time;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(transfers: &[Transfer]) -> NoiseHistory {
        let stages = transfers
            .iter()
            .enumerate()
            .map(|(index, transfer)| Stage {
                terms: if index == 0 {
                    Terms {
                        input: 1.0,
                        prior: vec![],
                    }
                } else {
                    Terms {
                        input: 0.0,
                        prior: vec![(index - 1, 1.0)],
                    }
                },
                transfer: transfer.clone(),
                history: VecDeque::new(),
                accepted: 0.0,
                prior_input: 0.0,
            })
            .collect();
        NoiseHistory {
            stages,
            time: 0.0,
            outputs: vec![Terms {
                input: 0.0,
                prior: vec![(transfers.len() - 1, 1.0)],
            }],
        }
    }

    fn probe(path: &NoiseHistory, time: f64, source: f64) -> f64 {
        let mut result = f64::NAN;
        path.evaluate(time, source, |_, value| result = value)
            .unwrap();
        result
    }

    #[test]
    fn delayed_integral_interpolates_accepted_intervals_and_discards_rejections() {
        let mut path = path(&[Transfer::Integral, Transfer::Delay(0.25)]);
        assert_eq!(probe(&path, 1.0, 2.0), 1.5);
        path.commit(1.0, 2.0).unwrap();
        let _rejected = probe(&path, 2.0, 100.0);
        assert_eq!(probe(&path, 1.125, -4.0), 1.75);
        path.commit(1.125, -4.0).unwrap();
        assert_eq!(probe(&path, 1.25, -4.0), 2.0);
        assert_eq!(probe(&path, 1.375, -4.0), 1.5);
        assert_eq!(probe(&path, 1.5, -4.0), 1.0);
    }

    #[test]
    fn repeated_laplace_trials_use_only_the_accepted_state() {
        let filter =
            crate::laplace::StateSpaceFilter::new(vec![vec![-1.0]], vec![1.0], vec![1.0], 0.25)
                .unwrap();
        let mut path = path(&[
            Transfer::Laplace(0, Box::new(filter)),
            Transfer::Delay(0.25),
        ]);
        // x' = u - x, y = x + 0.25 u. Backward Euler with h = 1
        // advances x from zero to one, then from one to 1/2.
        assert_eq!(probe(&path, 1.0, 2.0), 1.25);
        path.commit(1.0, 2.0).unwrap();
        let _rejected = probe(&path, 3.0, 100.0);
        assert_eq!(probe(&path, 2.0, 0.0), 0.625);
    }

    #[test]
    fn short_delay_holds_both_sides_and_bounds_history_by_the_delay_window() {
        let mut path = path(&[Transfer::Delay(0.25)]);
        for index in 1..100 {
            let start = f64::from(index - 1);
            let source = start + 1.0;
            assert_eq!(probe(&path, start + 0.25, source), start);
            assert_eq!(probe(&path, start + 0.26, source), source);
            path.commit(start + 1.0, source).unwrap();
            assert_eq!(path.stages[0].history.len(), 1);
        }
    }
}
