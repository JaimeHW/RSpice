//! Frequency products introduced when differentiating an authored ddx.
//!
//! Each operand is affine in preceding operator outputs once inner products
//! have been cut. Keep those inputs separate, even if their product is zero
//! at the operating point. A single injection after the multiplication
//! measures its dependence in all later calls and matrix entries.

use super::{Calls, Cut, Phasor, Seed, SmallSignalTape, VmError, transfer_error};
use rspice_veriloga_runtime::arithmetic::{ScaledValue as Scalar, product_ratio, sum_products_div};

/// Stack layout of an arithmetic operation on two or more tangents.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Product {
    Multiply,
    Square,
    Ratio,
    Sum(usize),
}

impl Product {
    pub(crate) fn operands(self) -> usize {
        match self {
            Self::Multiply => 2,
            Self::Square => 1,
            Self::Ratio => 4,
            Self::Sum(n) => n.saturating_mul(2).saturating_add(1),
        }
    }

    #[inline]
    pub(crate) fn evaluate(self, args: &[f64]) -> f64 {
        match (self, args) {
            (Self::Multiply, &[a, b]) => a * b,
            (Self::Square, &[a]) => a * a,
            (Self::Ratio, &[a, b, c, d]) => product_ratio(a, b, c, d),
            (Self::Sum(n), [values @ .., divisor]) if n != 0 && args.len() == self.operands() => {
                let (terms, rest) = values.as_chunks::<2>();
                debug_assert!(rest.is_empty());
                sum_products_div(terms, *divisor)
            }
            _ => f64::NAN,
        }
    }
}

impl SmallSignalTape {
    /// Outside an isolated measurement use the regular scalar calculation.
    /// In the physical zero run this includes the constant a0*b0, which
    /// remains in G. The frequency graph adds only a0*db + b0*da + da*db.
    pub(crate) fn product(&mut self, op: Product, args: &[f64]) -> Option<f64> {
        if self.capturing_readbacks() {
            return None;
        }
        debug_assert_eq!(args.len(), op.operands());
        self.has_products = true;
        self.cuts
            .extend(args.iter().map(|&arg| (Cut::Operand, arg)));
        let value = self.cut(Cut::Product(op), 0.);
        (!matches!(self.seed, Seed::Zero)).then_some(value)
    }
}

impl Product {
    /// The operands immediately precede their product. A pair contributes
    /// a change through either cross term or the product of both changes,
    /// even when both factors vanish at the operating point.
    pub(super) fn is_driven(
        self,
        index: usize,
        inputs: &[f64],
        driven: impl Fn(usize) -> bool,
    ) -> bool {
        let base = index - self.operands();
        let pair = |j| {
            let a = base + 2 * j;
            let b = if self == Self::Square { a } else { a + 1 };
            (driven(a) && (driven(b) || inputs[b] != 0.)) || (driven(b) && inputs[a] != 0.)
        };
        match self {
            Self::Sum(n) => (0..n).any(pair),
            _ => pair(0),
        }
    }

    /// Only the changing parts are present in outputs. The unperturbed
    /// factors are the affine offsets collected in the physical zero run.
    pub(super) fn change(
        self,
        inputs: &[f64],
        outputs: &[Phasor],
        linear_only: bool,
    ) -> Result<Phasor, VmError> {
        let n = self.operands();
        let end = outputs.len();
        let dc = &inputs[end - n..end];
        let delta = &outputs[end - n..end];
        let one = Scalar::new(1.);
        let zero = Scalar::new(0.);
        let (terms, divisor) = match self {
            Self::Multiply | Self::Square => (1, [one, one, one]),
            Self::Sum(count) => (count, [Scalar::new(dc[n - 1]), one, one]),
            Self::Ratio => (1, [Scalar::new(dc[2]), Scalar::new(dc[3]), one]),
        };
        if terms == 1 && matches!(self, Self::Multiply | Self::Square) {
            let last = n - 1;
            if delta[0].is_zero() {
                return Ok(delta[last].scaled(Scalar::new(dc[0])));
            }
            if delta[last].is_zero() {
                return Ok(delta[0].scaled(Scalar::new(dc[last])));
            }
            if !linear_only && dc[0] == 0. && dc[last] == 0. {
                return Ok(delta[0].multiply(delta[last]));
            }
        }
        // Accumulate both cross terms and the complex product before
        // division. In particular, neither c*d nor a*b has to fit in f64.
        let component = |imaginary| {
            let products = (0..terms).flat_map(|pair| {
                let i = 2 * pair;
                let j = if self == Self::Square { i } else { i + 1 };
                let (a, b) = (delta[i], delta[j]);
                let (x, y) = (Scalar::new(dc[i]), Scalar::new(dc[j]));
                let (ar, ai) = if linear_only {
                    (zero, zero)
                } else {
                    (a.re, a.im)
                };
                if imaginary {
                    [
                        [x, b.im, one],
                        [y, a.im, one],
                        [ar, b.im, one],
                        [ai, b.re, one],
                    ]
                } else {
                    [
                        [x, b.re, one],
                        [y, a.re, one],
                        [ar, b.re, one],
                        [ai.negated(), b.im, one],
                    ]
                }
            });
            Scalar::sum_triple_products_ratio(products, std::iter::once(divisor))
                .map_err(transfer_error)
        };
        Ok(Phasor {
            re: component(false)?,
            im: component(true)?,
        })
    }
}

impl Calls {
    /// Drop arithmetic that cannot reach a matrix entry or a transfer.
    /// Keep every operator call, including those whose transfer must be
    /// checked even when its result is discarded. This runs only when
    /// freezing an AC sweep, after measuring all edges in tape order.
    pub(super) fn trim_products(&mut self, factors: &mut Vec<f64>) {
        const UNUSED: usize = usize::MAX;
        let mut slots = vec![UNUSED; self.cuts.len()];
        for &(_, call, _) in &self.entries {
            slots[call] = 0;
        }
        for i in (0..slots.len()).rev() {
            match self.cuts[i].0 {
                Cut::Operand | Cut::Product(_) if slots[i] == UNUSED => continue,
                Cut::Product(op) => slots[i - op.operands()..i].fill(0),
                _ => slots[i] = 0,
            }
            for &(source, _) in &self.feeds[i] {
                slots[source] = 0;
            }
        }

        let mut next = 0;
        for i in 0..slots.len() {
            if slots[i] == UNUSED {
                continue;
            }
            slots[i] = next;
            for (source, _) in &mut self.feeds[i] {
                *source = slots[*source];
            }
            self.feeds.swap(next, i);
            self.inputs[next] = self.inputs[i];
            self.cuts[next] = self.cuts[i];
            if !factors.is_empty() {
                factors[next] = factors[i];
            }
            next += 1;
        }
        self.feeds.truncate(next);
        self.inputs.truncate(next);
        self.cuts.truncate(next);
        factors.truncate(next);
        for (_, call, _) in &mut self.entries {
            *call = slots[*call];
        }
        for (call, _, _) in &mut self.zi_timing {
            *call = slots[*call];
        }
        for (call, _) in &mut self.circular {
            *call = slots[*call];
        }
    }

    /// Coefficient of a single direct ddt. Terms in which two changing
    /// operands meet have degree at least two and do not enter this API.
    pub(super) fn product_reactive(
        mut self,
        factors: &[f64],
        scaled_inputs: &[Scalar],
    ) -> Result<Vec<(usize, f64)>, VmError> {
        let mut outputs = Vec::with_capacity(self.cuts.len());
        for (i, &(cut, _)) in self.cuts.iter().enumerate() {
            let signal = match cut {
                Cut::Operand => Phasor::sum(0., self.feeds[i].iter().copied(), &outputs)
                    .map_err(transfer_error)?,
                Cut::Product(op) => op.change(&self.inputs, &outputs, true)?,
                Cut::Derivative(_) => Phasor {
                    re: scaled_inputs
                        .get(i)
                        .copied()
                        .unwrap_or_else(|| Scalar::new(self.inputs[i])),
                    im: Scalar::new(0.),
                },
                _ => Phasor::new(0., 0.),
            };
            let scale = factors.get(i).copied().unwrap_or(1.);
            outputs.push(signal.scaled(Scalar::new(scale)));
        }
        self.entries.sort_unstable_by_key(|term| (term.0, term.1));
        let mut entries = Vec::new();
        for group in self.entries.chunk_by(|a, b| a.0 == b.0) {
            let terms = group.iter().map(|&(_, call, gain)| (call, gain));
            let total = Phasor::sum(0., terms, &outputs).map_err(transfer_error)?;
            if !total.is_zero() {
                entries.push((group[0].0, total.finish(1.).re));
            }
        }
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::small_signal::{ProbeOrigin, Replay, Run, Transfer};

    #[test]
    fn replay_only_products_with_a_changing_term() {
        let run = |seed| {
            let a = if matches!(seed, Seed::Zero) { 2. } else { 0. };
            let mut tape = *Replay::default().begin(seed);
            let x = tape.cut(Cut::Derivative(0), a);
            let fixed = tape.product(Product::Square, &[a]).unwrap_or(a * a);
            let zero = tape.product(Product::Multiply, &[x, 0.]).unwrap_or(0.);
            let second = tape.product(Product::Multiply, &[x, x]).unwrap_or(x * x);
            let first = tape
                .product(Product::Multiply, &[fixed, x])
                .unwrap_or(fixed * x);
            tape.cut(Cut::Derivative(1), 0.);
            Run {
                entries: vec![fixed + zero + second + first],
                tape,
                probe_origin: ProbeOrigin::Zero,
                scalable_inputs: None,
            }
        };
        let base = run(Seed::Zero);
        assert_eq!(base.entries, [4.]);
        let mut probes = Vec::new();
        let mut calls = Calls::measure_with_probes(
            &base,
            |seed| {
                if let Seed::Call { index, .. } = seed {
                    probes.push(index);
                }
                Ok(run(seed))
            },
            |cut| Transfer::freeze(cut, &[], &[]),
            Some(&mut Vec::new()),
        )
        .unwrap();
        // ddt, ddt*ddt (both DC factors zero), and the scaled ddt.
        assert_eq!(probes, [0, 8, 11]);
        assert_eq!(calls.entries, [(0, 8, 1.), (0, 11, 1.)]);
        let mut factors: Vec<_> = (0..13).map(f64::from).collect();
        calls.trim_products(&mut factors);
        assert_eq!(factors, [0., 6., 7., 8., 9., 10., 11., 12.]);
        assert_eq!(calls.entries, [(0, 3, 1.), (0, 6, 1.)]);
        assert_eq!(calls.feeds[1], [(0, 1.)]);
        assert_eq!(calls.inputs[4], 4.);
    }
}
