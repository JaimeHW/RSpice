//! A product of scalar transfer functions is a cascade. Expand only the
//! descriptor and noise-history paths that need these cascades. AC evaluates
//! the factored expression directly at each frequency.

use super::{Calls, Cut, DescriptorIndex, Place, Product, VmError, transfer_error};
use rspice_veriloga_runtime::arithmetic::ScaledValue as Scalar;
use std::collections::BTreeMap;

// A word lists representative call indices, from input to output.
type Word = Vec<usize>;
type Polynomial = BTreeMap<Word, Scalar>;

/// Bound intermediate paths as well as the final realization. A short
/// program containing repeated squaring can describe an exponential order.
struct Expansion {
    remaining: usize,
    history: bool,
}

impl Expansion {
    fn spend(&mut self, cost: usize) -> Result<(), VmError> {
        self.remaining = self.remaining.checked_sub(cost).ok_or_else(|| {
            VmError::InvalidRuntimeConfiguration(
                "dynamic ddx cascade exceeds the descriptor expansion budget".into(),
            )
        })?;
        Ok(())
    }
}

/// Sum all paths to the same transfer before narrowing a coefficient.
#[derive(Default)]
struct Terms(BTreeMap<Word, Vec<[Scalar; 2]>>);

impl Terms {
    fn add(
        &mut self,
        left: &[usize],
        right: &[usize],
        factors: [Scalar; 2],
        budget: &mut Expansion,
    ) -> Result<(), VmError> {
        if factors.iter().any(|v| v.is_zero()) {
            return Ok(());
        }
        budget.spend(1 + left.len() + right.len())?;
        let mut path = [left, right].concat();
        // Frozen scalar transfers commute. A time-domain history retains
        // the source order and each sampled or circular call's timing.
        if !budget.history && !right.is_empty() {
            path.sort_unstable();
        }
        self.0.entry(path).or_default().push(factors);
        Ok(())
    }

    fn scaled(
        &mut self,
        signal: &Polynomial,
        gain: f64,
        budget: &mut Expansion,
    ) -> Result<(), VmError> {
        for (path, &value) in signal {
            self.add(path, &[], [value, Scalar::new(gain)], budget)?;
        }
        Ok(())
    }

    fn finish(self, divisor: [f64; 2]) -> Result<Polynomial, VmError> {
        let mut result = Polynomial::new();
        let one = Scalar::new(1.);
        for (path, terms) in self.0 {
            let gain = Scalar::sum_triple_products_ratio(
                terms.iter().map(|&[a, b]| [a, b, one]),
                std::iter::once([Scalar::new(divisor[0]), Scalar::new(divisor[1]), one]),
            )
            .map_err(transfer_error)?;
            if !gain.is_zero() {
                result.insert(path, gain);
            }
        }
        Ok(result)
    }
}

impl Product {
    fn cascade(
        self,
        dc: &[f64],
        changes: &[Polynomial],
        budget: &mut Expansion,
    ) -> Result<Polynomial, VmError> {
        let (pairs, divisor) = match self {
            Self::Multiply | Self::Square => (1, [1., 1.]),
            Self::Sum(n) => (n, [dc[2 * n], 1.]),
            Self::Ratio => (1, [dc[2], dc[3]]),
        };
        let mut terms = Terms::default();
        for pair in 0..pairs {
            let i = 2 * pair;
            let j = if self == Self::Square { i } else { i + 1 };
            // G already contains a0*b0. Each remaining path passes through
            // one operand with a constant gain, or through both in series.
            terms.scaled(&changes[i], dc[j], budget)?;
            terms.scaled(&changes[j], dc[i], budget)?;
            for (a, &x) in &changes[i] {
                for (b, &y) in &changes[j] {
                    terms.add(a, b, [x, y], budget)?;
                }
            }
        }
        terms.finish(divisor)
    }
}

impl Calls {
    pub(super) fn has_products(&self) -> bool {
        self.cuts
            .iter()
            .any(|(cut, _)| matches!(cut, Cut::Product(_)))
    }

    fn polynomials(
        &self,
        budget: &mut Expansion,
        used: &[bool],
    ) -> Result<Vec<Polynomial>, VmError> {
        let mut values = Vec::with_capacity(self.cuts.len());
        for (index, &(cut, class)) in self.cuts.iter().enumerate() {
            if budget.history && !used[index] {
                values.push(Polynomial::new());
                continue;
            }
            if budget.history && self.circular.iter().any(|&(i, _)| i == index) {
                // A wrap is nonlinear in its drive. Keep the complete
                // physical call, with all its inputs, as an indivisible source.
                values.push(Polynomial::from([(vec![index], Scalar::new(1.))]));
                continue;
            }
            if let Cut::Product(op) = cut {
                let start = index - op.operands();
                let output =
                    op.cascade(&self.inputs[start..index], &values[start..index], budget)?;
                values.push(output);
                continue;
            }
            let mut terms = Terms::default();
            // Differentiators have the same transfer and no physical state.
            // A filter or integral retains its original site identifier.
            let representative = if budget.history {
                index
            } else {
                self.cuts
                    .iter()
                    .position(|&(other, id)| {
                        id == class && (matches!(cut, Cut::Derivative(_)) || other == cut)
                    })
                    .expect("a cut represents itself")
            };
            let suffix = if cut == Cut::Operand {
                &[][..]
            } else {
                std::slice::from_ref(&representative)
            };
            if cut != Cut::Operand {
                terms.add(
                    &[],
                    suffix,
                    [Scalar::new(self.inputs[index]), Scalar::new(1.)],
                    budget,
                )?;
            }
            for &(source, weight) in &self.feeds[index] {
                for (word, &gain) in &values[source] {
                    terms.add(word, suffix, [gain, Scalar::new(weight)], budget)?;
                }
            }
            values.push(terms.finish([1., 1.])?);
        }
        Ok(values)
    }

    /// Collect each row's coefficient vector for each distinct transfer.
    /// Opposite rows of a branch use one chain, with opposite output signs.
    /// Different inputs and repeated stages of a chain need independent
    /// descriptor states even when the physical site is the same.
    pub(super) fn product_chains(
        &self,
        place: &impl Fn(usize) -> Option<Place>,
    ) -> Result<(Calls, Vec<usize>), VmError> {
        let mut budget = Expansion {
            remaining: 1 << 20,
            history: false,
        };
        let values = self.polynomials(&mut budget, &[])?;
        let mut cells = BTreeMap::new();
        for &(entry, call, gain) in &self.entries {
            if let Some(target) = place(entry) {
                let (_, terms) = cells
                    .entry((target.key, target.col))
                    .or_insert_with(|| (entry, Terms::default()));
                terms.scaled(&values[call], gain, &mut budget)?;
            }
        }
        let mut rows = BTreeMap::new();
        for ((key, col), (entry, terms)) in cells {
            for (path, gain) in terms.finish([1., 1.])? {
                let weight = coefficient(gain)?;
                rows.entry((key, path))
                    .or_insert_with(Vec::new)
                    .push((col, entry, weight));
            }
        }
        let mut linear = Calls {
            transfers: self.transfers.clone(),
            ..Calls::default()
        };
        let mut drives = BTreeMap::new();
        let mut stages = BTreeMap::new();
        let mut copies = Vec::new();
        for ((_, path), columns) in rows {
            // Most drives are a single node or an oriented branch. Factor
            // out their gain exactly to share the same prefix of H and H².
            let scale = if columns.iter().all(|v| v.2.abs() == columns[0].2.abs()) {
                columns[0].2
            } else {
                columns[0].2.signum()
            };
            let drive: Vec<(DescriptorIndex, u64)> = columns
                .iter()
                .map(|&(col, _, gain)| (col, (gain / scale).to_bits()))
                .collect();
            let next = drives.len();
            let drive = *drives.entry(drive).or_insert(next);
            for (_, entry, gain) in columns {
                // Repeated ddt may require one descriptor pass per stage.
                budget.spend(path.len().saturating_mul(path.len()))?;
                let first = linear.cuts.len();
                let mut prefix = None;
                for &call in &path {
                    let index = linear.cuts.len();
                    let copy = *stages.entry((drive, prefix, call)).or_insert(index);
                    copies.push(copy);
                    prefix = Some(copy);
                    linear.cuts.push(self.cuts[call]);
                    let input = gain / scale;
                    linear.inputs.push(if index == first { input } else { 0. });
                    linear.feeds.push(if index == first {
                        vec![]
                    } else {
                        vec![(index - 1, 1.)]
                    });
                }
                linear.entries.push((entry, linear.cuts.len() - 1, scale));
            }
        }
        Ok((linear, copies))
    }

    /// Render one history per noise source. Delays and sampled calls keep
    /// their original order and timing. A circular phase is driven by its
    /// actual sum of inputs, never by a unit source scaled after wrapping.
    pub(super) fn product_history(&self, used: &[bool]) -> Result<Calls, VmError> {
        let mut budget = Expansion {
            remaining: 1 << 20,
            history: true,
        };
        let values = self.polynomials(&mut budget, used)?;
        let mut linear = Calls {
            transfers: self.transfers.clone(),
            ..Calls::default()
        };
        let mut circular = BTreeMap::new();
        for &(call, branch) in &self.circular {
            if !used[call] {
                continue;
            }
            let mut terms = Terms::default();
            for &(source, gain) in &self.feeds[call] {
                terms.scaled(&values[source], gain, &mut budget)?;
            }
            let mut feeds = Vec::new();
            for (path, gain) in terms.finish([1., 1.])? {
                let stage = self.append_history_path(&mut linear, &circular, &path)?;
                feeds.push((stage, coefficient(gain)?));
            }
            let stage = linear.cuts.len();
            circular.insert(call, stage);
            linear.circular.push((stage, branch));
            linear.cuts.push(self.cuts[call]);
            linear.inputs.push(self.inputs[call]);
            linear.feeds.push(feeds);
        }
        let mut outputs = BTreeMap::<usize, Terms>::new();
        for &(entry, call, gain) in &self.entries {
            if used[call] {
                outputs
                    .entry(entry)
                    .or_default()
                    .scaled(&values[call], gain, &mut budget)?;
            }
        }
        for (entry, terms) in outputs {
            for (path, gain) in terms.finish([1., 1.])? {
                let stage = self.append_history_path(&mut linear, &circular, &path)?;
                linear.entries.push((entry, stage, coefficient(gain)?));
            }
        }
        Ok(linear)
    }

    fn append_history_path(
        &self,
        linear: &mut Calls,
        circular: &BTreeMap<usize, usize>,
        path: &[usize],
    ) -> Result<usize, VmError> {
        let mut sources = path.iter().filter_map(|call| circular.get(call).copied());
        let mut prior = sources.next();
        if sources.next().is_some() {
            // Neither physical wrap can be driven by the other without
            // changing its phase. Linear gains and filters are still legal.
            return Err(VmError::NonRationalOperator(
                "ddx product of two circular noise histories",
            ));
        }
        for &call in path {
            if circular.contains_key(&call) {
                continue;
            }
            let stage = linear.cuts.len();
            linear.cuts.push(self.cuts[call]);
            linear.inputs.push(f64::from(prior.is_none()));
            linear
                .feeds
                .push(prior.into_iter().map(|s| (s, 1.)).collect());
            if let Some(&(_, width, direct)) = self.zi_timing.iter().find(|&&(i, _, _)| i == call) {
                linear.zi_timing.push((stage, width, direct));
            }
            prior = Some(stage);
        }
        prior.ok_or(VmError::InvalidInstruction("empty ddx product history"))
    }
}

fn coefficient(gain: Scalar) -> Result<f64, VmError> {
    let weight = gain.binary64();
    if !weight.is_finite() || weight == 0. {
        return Err(VmError::InvalidNumericResult(
            "dynamic ddx cascade coefficient is outside binary64 range".into(),
        ));
    }
    Ok(weight)
}
