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
