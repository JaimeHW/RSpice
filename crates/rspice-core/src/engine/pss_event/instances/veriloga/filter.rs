//! A `laplace_*` or `zi_*` filter between its input and its output.

use super::sampler::Sampler;
use crate::Value;
use crate::device::veriloga::VerilogADevice;
use crate::engine::pss_event::basis::FilterCoordinates;
use crate::engine::pss_event::instances::Stamped;
use std::ops::Range;

/// A filter's unknowns beside its output, its input `u` first, and how they
/// meet.
pub(super) struct Filter {
    pub(super) input: usize,
    /// Whether the module runs it. A filter in a branch that a parameter
    /// switches off keeps its states and reads no input.
    pub(super) runs: bool,
    pub(super) law: Law,
}

pub(super) enum Law {
    Laplace(Laplace),
    /// A `zi_*`; one the module has not run has nothing to hold.
    Sampled(Option<Sampler>),
}

/// A `laplace_*`'s states `s`, which are unknowns after its input:
/// `ds/dt = A·s + B·u`, `y = C·s + D·u`. They are the shooting coordinates'
/// own, each times its weight.
pub(super) struct Laplace {
    weights: Vec<Value>,
    /// The entries of `A` that are not zero.
    a: Vec<(usize, usize, Value)>,
    b: Vec<Value>,
    c: Vec<Value>,
    /// `D`.
    pub(super) direct: Value,
}

impl Filter {
    /// `zi_*` filter `slot` of `live`. `take` gives each unknown in turn, and
    /// `held` is how many values the filters before it hold.
    pub(super) fn sampled(
        live: &VerilogADevice,
        slot: usize,
        take: &mut impl FnMut() -> usize,
        held: usize,
    ) -> Option<Self> {
        let kept = live.zi_filter(slot)?.checkpoint();
        let (input, sample) = (take(), take());
        let sampler = kept
            .transient_active
            .then(|| Sampler::of(&kept, sample, held));
        Some(Self {
            input,
            runs: true,
            law: Law::Sampled(sampler),
        })
    }

    /// `laplace_*` filter `slot` of `live`, whose states `states` places in
    /// `z`; a filter that is a gain alone has none. `take` gives each unknown
    /// in turn.
    pub(super) fn laplace(
        live: &VerilogADevice,
        slot: usize,
        states: Option<&FilterCoordinates>,
        take: &mut impl FnMut() -> usize,
    ) -> Option<Self> {
        let realization = live.laplace_filter(slot)?.realization().ok()?;
        let weights = states.map_or_else(Vec::new, |states| states.weights.clone());
        if weights.len() != realization.c.len() {
            return None;
        }
        let input = take();
        for _ in &weights {
            take();
        }
        let mut a = Vec::new();
        for (row, values) in realization.a.iter().enumerate() {
            for (col, value) in values.iter().enumerate() {
                if *value != 0.0 {
                    a.push((row, col, value * weights[row] / weights[col]));
                }
            }
        }
        let scaled = |values: &[Value], by: fn(Value, Value) -> Value| -> Vec<Value> {
            values
                .iter()
                .zip(&weights)
                .map(|(v, w)| by(*v, *w))
                .collect()
        };
        Some(Self {
            input,
            runs: true,
            law: Law::Laplace(Laplace {
                a,
                b: scaled(realization.b, |b, w| b * w),
                c: scaled(realization.c, |c, w| c / w),
                direct: realization.d,
                weights,
            }),
        })
    }

    /// The unknowns of a `laplace_*`'s states.
    pub(super) fn states(&self) -> Range<usize> {
        let count = match &self.law {
            Law::Laplace(law) => law.weights.len(),
            Law::Sampled(_) => 0,
        };
        self.input + 1..self.input + 1 + count
    }

    /// How many unknowns it adds beside its output.
    pub(super) fn unknowns(&self) -> usize {
        match &self.law {
            Law::Laplace(law) => 1 + law.weights.len(),
            Law::Sampled(_) => 2,
        }
    }

    /// How many values it holds from one sample to the next.
    pub(super) fn held(&self) -> usize {
        match &self.law {
            Law::Sampled(Some(sampler)) => sampler.held(),
            _ => 0,
        }
    }

    /// Every entry its rows may fill beside its input's partials; `output` is
    /// its output's unknown.
    pub(super) fn positions(&self, output: usize, add: &mut dyn FnMut(usize, usize)) {
        add(self.input, self.input);
        match &self.law {
            Law::Laplace(law) => {
                let first = self.states().start;
                law.entries((self.input, first, output), |row, col, _| add(row, col));
                add(output, output);
                for state in self.states() {
                    add(state, state);
                }
            }
            Law::Sampled(sampler) => {
                // The sample of a filter that never ran is zero.
                add(output, output);
                add(self.input + 1, self.input + 1);
                if let Some(sampler) = sampler {
                    sampler.positions(self.input, output, add);
                }
            }
        }
    }
}

impl Laplace {
    /// Its states' unknowns where the filter itself holds `states`.
    pub(super) fn coordinates(&self, states: &[Value]) -> impl Iterator<Item = Value> {
        self.weights.iter().zip(states).map(|(w, x)| w * x)
    }

    /// The part of its output that `states`, as the filter holds them, give.
    pub(super) fn held(&self, states: &[Value]) -> Value {
        self.c
            .iter()
            .zip(self.coordinates(states))
            .map(|(c, s)| c * s)
            .sum()
    }

    /// Add the rows of the filter's output and of its states, whose unknowns
    /// start at `first`, to `stamped`. A filter that does not run holds its
    /// states, and nothing reads its output.
    pub(super) fn stamp(
        &self,
        (input, first, output): (usize, usize, usize),
        runs: bool,
        stamped: &mut Stamped,
    ) {
        stamped.g.push((output, output, 1.0));
        if runs {
            self.entries((input, first, output), |row, col, value| {
                stamped.g.push((row, col, value));
            });
        }
        let states = first..first + self.weights.len();
        stamped
            .integrals
            .extend(states.map(|state| (state, state, 1.0)));
    }

    /// The entries of `G` on the rows `ds/dt − A·s − B·u` and
    /// `y − C·s − D·u`, but for the output's own.
    fn entries(
        &self,
        (input, first, output): (usize, usize, usize),
        mut add: impl FnMut(usize, usize, Value),
    ) {
        for &(row, col, value) in &self.a {
            add(first + row, first + col, -value);
        }
        for (state, (b, c)) in (first..).zip(self.b.iter().zip(&self.c)) {
            add(state, input, -b);
            add(output, state, -c);
        }
        add(output, input, -self.direct);
    }
}
