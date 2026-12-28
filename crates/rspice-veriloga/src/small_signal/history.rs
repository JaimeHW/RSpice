//! Time-domain noise paths that need actual operator history. Calls are in
//! evaluation order, so a candidate can feed each operator from the same
//! held source and the earlier outputs without mutating accepted histories.

use super::{
    Calls, CircularCut, Cut, DescriptorIndex, Phasor, Place, SmallSignalDescriptor, Transfer,
};
use crate::vm::VmError;
use num_complex::Complex64;
use std::collections::VecDeque;

mod checkpoint;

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
    /// Interpolation approaches this value at the far end. A zero-width
    /// zi sample is visible exactly there, never smeared over the interval.
    /// For circular paths this is the *unwrapped* phase displacement.
    before_end: f64,
    end: f64,
}

impl Span {
    fn held(value: f64) -> Self {
        Self {
            start: value,
            before_end: value,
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
        if self.value.start == self.value.before_end || time <= self.begin {
            return self.value.start;
        }
        if time >= self.end {
            return self.value.before_end;
        }
        let weight = (time - self.begin) / (self.end - self.begin);
        (1.0 - weight) * self.value.start + weight * self.value.before_end
    }
}

/// All samples left of the delay window can be discarded. Read from the
/// in-flight interval when the delay is shorter than this candidate step.
fn delayed(
    history: &VecDeque<Interval>,
    current: Interval,
    delay: f64,
    circular: Option<(CircularCut, f64)>,
) -> Result<Span, VmError> {
    let first = history.front().unwrap_or(&current).begin + delay;
    let read = |time: f64, right: bool| -> Result<(f64, f64), VmError> {
        if (time < first && !coincident(time, first)) || (!right && coincident(time, first)) {
            return Ok((0.0, 0.0));
        }
        let index = history.partition_point(|interval| {
            let edge = interval.end + delay;
            if coincident(edge, time) {
                right
            } else {
                edge < time
            }
        });
        let interval = history.get(index).unwrap_or(&current);
        if coincident(interval.end + delay, time) {
            let before = if circular.is_some() {
                interval.value.end
            } else {
                interval.value.before_end
            };
            return Ok((before, interval.value.end));
        }
        let value = interval.interpolate(time - delay);
        // Interpolate before applying the wrap. Joining the two folded
        // endpoints by a straight line invents a ramp across the cut.
        let value = if let Some((branch, gain)) = circular {
            gain * branch.displacement(value / gain)?
        } else {
            value
        };
        Ok((value, value))
    };
    let (before_end, end) = read(current.end, false)?;
    Ok(Span {
        start: read(current.begin, true)?.1,
        before_end,
        end,
    })
}

impl CircularCut {
    fn displacement(self, unwrapped: f64) -> Result<f64, VmError> {
        let phase = rspice_veriloga_runtime::arithmetic::IdtModOrigin::ZERO
            .wrapped_value(self.phase + unwrapped, self.modulus, self.offset)
            .map_err(|error| VmError::InvalidNumericResult(error.into()))?;
        Ok(phase - self.phase)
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
            result.before_end += values[index].before_end * weight;
            result.end += values[index].end * weight;
        }
        result
    }

    fn transfer(&self, values: &[Phasor]) -> Result<Phasor, VmError> {
        Phasor::sum(self.input, self.prior.iter().copied(), values).map_err(super::transfer_error)
    }
}

#[derive(Clone, Debug)]
struct Stage {
    terms: Terms,
    transfer: Transfer,
    zi_timing: (f64, bool),
    circular: Option<CircularCut>,
    /// Process-local copies of a shared circular site all have a gain row.
    /// The first reads the joint drive. Its peers contribute only their
    /// other paths and use the reserved silent input at index zero.
    shared: Option<usize>,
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
    started: f64,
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
        let mut products = false;
        for i in (0..used.len()).rev() {
            if used[i] {
                if let Cut::Product(op) = self.cuts[i].0 {
                    products = true;
                    used[i - op.operands()..i].fill(true);
                }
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
            .any(|((cut, _), &live)| live && matches!(cut, Cut::Delay { .. } | Cut::Zi(_)))
            && !self.circular.iter().any(|&(call, _)| used[call])
        {
            return Ok(None);
        }
        if products {
            return self
                .product_history(&used)?
                .noise_history(statics, place, fixed, count);
        }
        let mut stages = Vec::new();
        let mut index = vec![0; used.len()];
        for (i, &(_, class)) in self.cuts.iter().enumerate() {
            if !used[i] {
                continue;
            }
            let mut transfer = self.transfers[class].clone();
            let circular = self
                .circular
                .iter()
                .find(|&&(call, _)| call == i)
                .map(|&(_, branch)| branch);
            if circular.is_some_and(|branch| !branch.stationary) {
                return Err(VmError::NonRationalOperator(
                    "idtmod with a moving or unknown deterministic phase",
                ));
            }
            let mut zi_timing = (0.0, false);
            if let Transfer::Laplace(_, filter) = &mut transfer {
                filter.reset();
            } else if let Transfer::Zi(_, _) = &transfer {
                let &(_, width, direct) = self
                    .zi_timing
                    .iter()
                    .find(|&&(call, _, _)| call == i)
                    .ok_or(VmError::InvalidInstruction("missing sampled noise timing"))?;
                zi_timing = (width, direct);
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
                zi_timing,
                circular,
                shared: None,
                history: VecDeque::new(),
                accepted: 0.0,
                prior_input: 0.0,
            });
        }
        // A raw drive is held over each interval, so one circular phase
        // and its slope determine the exact value at any fractional delay.
        // Other combinations need additional interior knots or trajectories.
        if !self.circular.is_empty() {
            let mut discontinuous = vec![false; stages.len()];
            for (i, stage) in stages.iter().enumerate() {
                discontinuous[i] = stage.circular.is_some();
                if stage.terms.prior.iter().any(|&(j, _)| discontinuous[j]) {
                    match (&stage.transfer, stage.terms.prior.as_slice()) {
                        (Transfer::Zi(_, _), _) => {}
                        (Transfer::Delay(_), [(j, _)])
                            if stage.terms.input == 0.0
                                && stages[*j].circular.is_some()
                                && stages[*j].terms.prior.is_empty() =>
                        {
                            discontinuous[i] = true;
                        }
                        _ => {
                            return Err(VmError::NonRationalOperator(
                                "idtmod cascade requiring additional interior wrap history",
                            ));
                        }
                    }
                }
            }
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
            started: 0.0,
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
    /// Each physical circular slot and its direct drive. A non-direct
    /// drive needs upstream history, so it cannot be combined as a scalar.
    pub fn circular_inputs(&self) -> impl Iterator<Item = (usize, Option<f64>)> + '_ {
        self.stages.iter().filter_map(|stage| {
            stage.circular.map(|branch| {
                (
                    branch.slot,
                    stage.terms.prior.is_empty().then_some(stage.terms.input),
                )
            })
        })
    }

    /// Associate every output of a physical slot with one shared drive.
    pub fn share_circular_input(&mut self, slot: usize, index: usize) {
        for stage in &mut self.stages {
            if stage.circular.is_some_and(|branch| branch.slot == slot) {
                stage.shared = Some(index);
            }
        }
    }

    /// The noise realization owns independent sample histories. Keep their
    /// landing resolution in step with the device as the solver clock advances.
    pub fn set_analog_step_floor(&mut self, floor: f64) {
        for stage in &mut self.stages {
            if let Transfer::Zi(_, filter) = &mut stage.transfer {
                filter.set_analog_step_floor(floor);
            }
        }
    }

    /// Newly active processes have no input history before their activation.
    pub fn start_at(&mut self, time: f64) -> Result<(), VmError> {
        for stage in &mut self.stages {
            if let Transfer::Zi(_, filter) = &mut stage.transfer {
                let (width, direct) = stage.zi_timing;
                filter
                    .start_noise(time, width, direct)
                    .map_err(|error| VmError::InvalidRuntimeConfiguration(error.to_string()))?;
            }
        }
        self.started = time;
        self.time = time;
        Ok(())
    }

    /// Validate this time-domain representation against the independently
    /// evaluated frequency-domain gains before installing any histories.
    pub fn gains(&self, frequency: f64) -> Result<Vec<Complex64>, VmError> {
        let mut values = Vec::with_capacity(self.stages.len());
        for stage in &self.stages {
            let input = stage.terms.transfer(&values)?;
            values.push(if input.is_zero() {
                input
            } else {
                stage.transfer.response(frequency)?.multiply(input)
            });
        }
        self.outputs
            .iter()
            .map(|terms| Ok(terms.transfer(&values)?.finish(1.)))
            .collect()
    }

    /// Operator clocks as (first edge, period). A zero period designates a
    /// single activation edge. A sampled filter starts a new clock, while a
    /// delay shifts every clock reaching its input, including ramp corners.
    pub fn clocks(&self, nt: f64, limit: usize) -> Result<Vec<(f64, f64)>, VmError> {
        use std::collections::BTreeSet;
        type Clocks = BTreeSet<(u64, u64)>;
        let mut prior: Vec<Clocks> = Vec::with_capacity(self.stages.len());
        let mut scheduled = Clocks::new();
        let overflow =
            || VmError::InvalidRuntimeConfiguration("too many transient noise clocks".into());
        for stage in &self.stages {
            let mut clocks = Clocks::new();
            if let Transfer::Zi(_, filter) = &stage.transfer {
                let (_, _, period, first) = filter.definition();
                clocks.insert((first.to_bits(), period.to_bits()));
                let width = stage.zi_timing.0;
                if width > 0.0 && width < period {
                    clocks.insert(((first + width).to_bits(), period.to_bits()));
                }
            } else {
                if stage.terms.input != 0.0 {
                    clocks.insert((0, nt.to_bits()));
                    if self.started > 0.0 {
                        clocks.insert((self.started.to_bits(), 0));
                    }
                }
                for &(source, _) in &stage.terms.prior {
                    clocks.extend(&prior[source]);
                    if clocks.len() > limit {
                        return Err(overflow());
                    }
                }
                if let Transfer::Delay(delay) = stage.transfer {
                    clocks = clocks
                        .into_iter()
                        .map(|(first, period)| ((f64::from_bits(first) + delay).to_bits(), period))
                        .collect();
                }
            }
            if matches!(stage.transfer, Transfer::Delay(_) | Transfer::Zi(_, _)) {
                scheduled.extend(&clocks);
                if scheduled.len() > limit {
                    return Err(overflow());
                }
            }
            prior.push(clocks);
        }
        Ok(scheduled
            .into_iter()
            .map(|(first, period)| (f64::from_bits(first), f64::from_bits(period)))
            .collect())
    }

    /// A refresh can change output weights, never the state transition that
    /// produced the accepted history.
    pub fn same_dynamics(&self, other: &Self, reltol: f64) -> bool {
        let close = |a: f64, b: f64| a == b || (a - b).abs() <= reltol * a.abs().max(b.abs());
        self.stages.len() == other.stages.len()
            && self.stages.iter().zip(&other.stages).all(|(left, right)| {
                left.circular == right.circular
                    && close(left.terms.input, right.terms.input)
                    && left.terms.prior.len() == right.terms.prior.len()
                    && left
                        .terms
                        .prior
                        .iter()
                        .zip(&right.terms.prior)
                        .all(|(&(i, x), &(j, y))| i == j && close(x, y))
                    && match (&left.transfer, &right.transfer) {
                        (Transfer::Delay(a), Transfer::Delay(b)) => a == b,
                        (Transfer::Zi(i, a), Transfer::Zi(j, b)) => {
                            i == j
                                && a.definition() == b.definition()
                                && left.zi_timing == right.zi_timing
                        }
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

    fn values(
        &self,
        time: f64,
        source: f64,
        shared: &[f64],
        values: &mut [Span],
    ) -> Result<(), VmError> {
        let dt = time - self.time;
        for (i, stage) in self.stages.iter().enumerate() {
            if dt <= 0.0 {
                values[i] = Span::held(stage.accepted);
                continue;
            }
            let input = stage.terms.value(source, &values[..i]);
            let output = match &stage.transfer {
                Transfer::Operand | Transfer::Product(_) => unreachable!("no product memory stage"),
                Transfer::Delay(delay) => delayed(
                    &stage.history,
                    Interval {
                        begin: self.time,
                        end: time,
                        value: input,
                    },
                    *delay,
                    stage.terms.prior.first().and_then(|&(source, gain)| {
                        self.stages[source].circular.map(|branch| (branch, gain))
                    }),
                )?,
                Transfer::Integral => {
                    if stage.shared == Some(0) {
                        values[i] = Span::held(0.0);
                        continue;
                    }
                    // The deterministic branch already contributes its
                    // initial phase. Inject only the wrapped displacement.
                    let increment = if let Some(group) = stage.shared {
                        shared
                            .get(group)
                            .ok_or(VmError::InvalidInstruction("missing shared circular input"))?
                            * dt
                    } else {
                        0.5 * (input.start + input.before_end) * dt
                    };
                    let before_end = stage.accepted + increment;
                    let end = if let Some(branch) = stage.circular {
                        branch.displacement(before_end)?
                    } else {
                        before_end
                    };
                    Span {
                        start: stage.accepted,
                        before_end,
                        end,
                    }
                }
                Transfer::Derivative => Span::held((input.end - stage.prior_input) / dt),
                Transfer::Laplace(_, filter) => {
                    let (d, end) = filter
                        .noise_output(input.end, dt)
                        .map_err(|err| VmError::InvalidNumericResult(err.to_string()))?;
                    Span {
                        start: stage.accepted + d * (input.start - stage.prior_input),
                        before_end: end + d * (input.before_end - input.end),
                        end,
                    }
                }
                Transfer::Zi(_, filter) => {
                    let end = filter
                        .noise_output(input.end, time, stage.zi_timing.0)
                        .map_err(|error| VmError::InvalidNumericResult(error.to_string()))?;
                    Span {
                        start: stage.accepted,
                        before_end: if stage.zi_timing.0 == 0.0 {
                            stage.accepted
                        } else {
                            end
                        },
                        end,
                    }
                }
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
        shared: &[f64],
        mut visit: impl FnMut(usize, f64),
    ) -> Result<(), VmError> {
        with_spans(self.stages.len(), |values| {
            self.values(time, source, shared, values)?;
            for (i, output) in self.outputs.iter().enumerate() {
                visit(i, output.value(source, values).end);
            }
            Ok(())
        })
    }

    /// Accept the interval once, before the bias refresh changes its gains.
    pub fn commit(&mut self, time: f64, source: f64) -> Result<(), VmError> {
        self.commit_shared(time, source, &[])
    }

    pub fn commit_shared(&mut self, time: f64, source: f64, shared: &[f64]) -> Result<(), VmError> {
        if time <= self.time {
            return Ok(());
        }
        with_spans(self.stages.len(), |values| {
            self.values(time, source, shared, values)?;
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
                                && previous.value.before_end == input.start
                                && previous.value.end == input.start
                                && input.start == input.before_end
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
                    Transfer::Zi(_, filter) => {
                        let (width, direct) = stage.zi_timing;
                        filter
                            .eval_with_transition_constraint(input.end, time, true, width, direct)
                            .and_then(|_| filter.commit(time))
                            .map_err(|error| VmError::InvalidNumericResult(error.to_string()))?;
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
                zi_timing: (0.0, false),
                circular: None,
                shared: None,
                history: VecDeque::new(),
                accepted: 0.0,
                prior_input: 0.0,
            })
            .collect();
        NoiseHistory {
            stages,
            started: 0.0,
            time: 0.0,
            outputs: vec![Terms {
                input: 0.0,
                prior: vec![(transfers.len() - 1, 1.0)],
            }],
        }
    }

    fn probe(path: &NoiseHistory, time: f64, source: f64) -> f64 {
        let mut result = f64::NAN;
        path.evaluate(time, source, &[], |_, value| result = value)
            .unwrap();
        result
    }

    #[test]
    fn sampled_delay_checkpoint_restores_the_ramp_and_rejects_an_incomplete_record() {
        let filter =
            crate::zfilter::ZiFilter::new_with_timing(vec![1.0, 2.0], vec![1.0, -0.5], 1.0, 0.5)
                .unwrap();
        let mut original = path(&[Transfer::Zi(0, Box::new(filter)), Transfer::Delay(0.25)]);
        original.stages[0].zi_timing = (0.125, false);
        original.start_at(0.0).unwrap();
        let mut resumed = original.clone();
        original.commit(0.5, 2.0).unwrap();
        original.commit(0.5625, -1.0).unwrap();
        let words = original.checkpoint_words();
        assert!(
            resumed
                .restore_words(&words[..words.len() - 1], 0.5625, 0.0)
                .is_err()
        );
        assert!(resumed.restore_words(&words, 0.5, 0.0).is_err());
        resumed.restore_words(&words, 0.5625, 0.0).unwrap();
        for time in [0.625, 0.75, 0.8125, 0.875, 1.5, 1.625, 1.875] {
            assert_eq!(probe(&original, time, 3.0), probe(&resumed, time, 3.0));
            original.commit(time, 3.0).unwrap();
            resumed.commit(time, 3.0).unwrap();
        }
    }

    #[test]
    fn bias_refresh_cannot_retime_a_live_filter_or_change_a_wrap_branch() {
        let filter = crate::zfilter::ZiFilter::new(vec![1.0], vec![1.0], 1.0).unwrap();
        let mut original = path(&[Transfer::Zi(0, Box::new(filter)), Transfer::Integral]);
        original.stages[1].circular = Some(CircularCut {
            slot: 3,
            phase: 0.25,
            modulus: 1.0,
            offset: -0.5,
            stationary: true,
        });
        original.start_at(0.0).unwrap();
        original.commit(0.75, 1.0).unwrap();
        let mut changed = original.clone();
        changed.outputs[0].prior[0].1 = 2.0;
        assert!(original.same_dynamics(&changed, 1e-3));
        changed.stages[0].zi_timing.0 = 0.25;
        assert!(!original.same_dynamics(&changed, 1e-3));
        changed = original.clone();
        changed.stages[0].transfer = Transfer::Zi(
            0,
            Box::new(crate::zfilter::ZiFilter::new(vec![1.0], vec![1.0], 2.0).unwrap()),
        );
        assert!(!original.same_dynamics(&changed, 1e-3));
        for (phase, modulus, offset) in [(0.25, 1.0, -0.25), (0.25, 1.5, -0.5), (0.0, 1.0, -0.5)] {
            changed = original.clone();
            let branch = changed.stages[1].circular.as_mut().unwrap();
            (branch.phase, branch.modulus, branch.offset) = (phase, modulus, offset);
            assert!(!original.same_dynamics(&changed, 1e-3));
        }
    }

    #[test]
    fn delayed_phase_interpolates_before_wrapping_inside_a_step() {
        let mut path = path(&[Transfer::Integral, Transfer::Delay(1.25)]);
        path.stages[0].circular = Some(CircularCut {
            slot: 0,
            phase: 0.25,
            modulus: 1.0,
            offset: -0.5,
            stationary: true,
        });
        path.commit(1.0, 0.5).unwrap();
        let words = path.checkpoint_words();
        let mut restored = path.clone();
        restored.restore_words(&words, 1.0, 0.0).unwrap();
        for history in [path, restored] {
            assert_eq!(probe(&history, 1.5, 0.0), 0.125);
            assert_eq!(probe(&history, 1.75, 0.0), -0.75);
            assert_eq!(probe(&history, 2.0, 0.0), -0.625);
            assert_eq!(probe(&history, 2.25, 0.0), -0.5);
        }
    }

    #[test]
    fn circular_history_handles_both_wrap_directions_and_ignores_rejected_trials() {
        let mut path = path(&[Transfer::Integral]);
        path.stages[0].circular = Some(CircularCut {
            slot: 0,
            phase: 0.25,
            modulus: 1.0,
            offset: -0.5,
            stationary: true,
        });
        let _rejected = probe(&path, 1.0, 10.5);
        // .25 + .25 is the exact excluded upper edge, so wraps to -.5.
        assert_eq!(probe(&path, 0.5, 0.5), -0.75);
        path.commit(0.5, 0.5).unwrap();
        let _rejected = probe(&path, 1.0, -100.25);
        assert_eq!(probe(&path, 0.75, -0.5), 0.125);
        path.commit(0.75, -0.5).unwrap();
        assert_eq!(probe(&path, 1.0, 8.5), -0.75);
    }

    #[test]
    fn sampled_recurrence_visits_each_accepted_edge_once_without_smearing() {
        let filter =
            crate::zfilter::ZiFilter::new_with_timing(vec![1.0, 2.0], vec![1.0, -0.5], 1.0, 0.5)
                .unwrap();
        let mut path = path(&[Transfer::Zi(0, Box::new(filter)), Transfer::Delay(0.25)]);
        path.start_at(0.0).unwrap();
        // Each stage has one clock, together they exceed a one-clock limit.
        assert!(path.clocks(1.0, 1).is_err());
        assert_eq!(path.clocks(1.0, 2).unwrap(), vec![(0.5, 1.0), (0.75, 1.0)]);
        let _rejected = probe(&path, 0.5, 400.0);
        path.commit(0.5, 2.0).unwrap();
        assert_eq!(probe(&path, 0.6, 1.0), 0.0);
        assert_eq!(probe(&path, 0.75, 1.0), 2.0);
        let _rejected = probe(&path, 1.5, 100.0);
        path.commit(1.5, 3.0).unwrap();
        assert_eq!(probe(&path, 1.625, -1.0), 2.0);
        assert_eq!(probe(&path, 1.75, -1.0), 3.0 + 2.0 * 2.0 + 0.5 * 2.0);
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
