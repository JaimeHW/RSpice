//! A `laplace_*` filter between its input and its output.

use crate::Value;
use crate::device::veriloga::VerilogADevice;
use crate::engine::pss_event::basis::FilterCoordinates;
use crate::engine::pss_event::instances::Stamped;
use std::ops::Range;

/// A filter's unknowns beside its output, its input `u` and then its states
/// `s`, and how they meet: `ds/dt = A·s + B·u`, `y = C·s + D·u`. The states
/// are the shooting coordinates' own, each times its weight.
pub(super) struct Filter {
    pub(super) input: usize,
    /// Whether the module runs it. A filter in a branch that a parameter
    /// switches off keeps its states and reads no input.
    pub(super) runs: bool,
    weights: Vec<Value>,
    /// The entries of `A` that are not zero.
    a: Vec<(usize, usize, Value)>,
    b: Vec<Value>,
    c: Vec<Value>,
    /// `D`.
    pub(super) direct: Value,
}

impl Filter {
    /// Filter `slot` of `live`, whose states `states` places in `z`; a filter
    /// that is a gain alone has none. `take` gives each unknown in turn.
    pub(super) fn of(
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
            a,
            b: scaled(realization.b, |b, w| b * w),
            c: scaled(realization.c, |c, w| c / w),
            direct: realization.d,
            weights,
        })
    }

    /// The unknowns of its states.
    pub(super) fn states(&self) -> Range<usize> {
        self.input + 1..self.input + self.unknowns()
    }

    /// How many unknowns it adds beside its output.
    pub(super) fn unknowns(&self) -> usize {
        1 + self.weights.len()
    }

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

    /// Every entry its rows may fill beside its input's partials; `output` is
    /// its output's unknown.
    pub(super) fn positions(&self, output: usize, add: &mut dyn FnMut(usize, usize)) {
        self.entries(output, |row, col, _| add(row, col));
        for state in self.states() {
            add(state, state);
        }
    }

    /// Add its rows beside its input's partials to `stamped`.
    pub(super) fn stamp(&self, output: usize, stamped: &mut Stamped) {
        self.entries(output, |row, col, value| stamped.g.push((row, col, value)));
        stamped
            .integrals
            .extend(self.states().map(|state| (state, state, 1.0)));
    }

    /// The entries of `G` on its rows: of `u − u(x, y)`, `ds/dt − A·s − B·u`
    /// and `y − C·s − D·u`, without the partials of `u(x, y)`. A filter that
    /// does not run holds its states, and nothing reads its output.
    fn entries(&self, output: usize, mut add: impl FnMut(usize, usize, Value)) {
        add(self.input, self.input, 1.0);
        add(output, output, 1.0);
        if !self.runs {
            return;
        }
        let first = self.states().start;
        for &(row, col, value) in &self.a {
            add(first + row, first + col, -value);
        }
        for (state, (b, c)) in self.states().zip(self.b.iter().zip(&self.c)) {
            add(state, self.input, -b);
            add(output, state, -c);
        }
        add(output, self.input, -self.direct);
    }
}
