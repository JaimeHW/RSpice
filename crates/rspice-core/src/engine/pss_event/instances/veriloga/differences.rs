//! Partials by central differences, for what no derivative program evaluates:
//! those in a variable the instance keeps, and those of a filter whose input
//! runs along no unknown.

use super::{Instance, Moved};
use crate::Value;
use crate::device::veriloga::framed::{FramedError, FramedInstance, OutputPartials};

/// What a module's equations and its operators' inputs come to at a point, or
/// their slopes between two.
pub(super) struct Read {
    /// Of every row's residual, and of its companion's.
    pub(super) current: Vec<Value>,
    pub(super) companion: Vec<Value>,
    /// Of every operator's input.
    pub(super) inputs: Vec<Value>,
}

impl Read {
    fn at(
        framed: &mut FramedInstance,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<Self, FramedError> {
        framed.set_outputs(outputs, None);
        let current = framed.current(solution)?.residual;
        let inputs = framed.record()?.inputs;
        Ok(Self {
            current,
            companion: framed.companion(solution)?.residual,
            inputs: inputs.into_iter().map(|u| u.unwrap_or(0.0)).collect(),
        })
    }

    /// The slopes from `lowered`, a `step` below a point, to `self`, a `step`
    /// above it.
    fn slope(self, lowered: Self, step: Value) -> Self {
        let slope = |raised: Vec<Value>, lowered: Vec<Value>| -> Vec<Value> {
            raised
                .into_iter()
                .zip(lowered)
                .map(|(raised, lowered)| (raised - lowered) / (2.0 * step))
                .collect()
        };
        Self {
            current: slope(self.current, lowered.current),
            companion: slope(self.companion, lowered.companion),
            inputs: slope(self.inputs, lowered.inputs),
        }
    }
}

impl Moved {
    /// The partials in the variable at `solution` and `outputs`.
    pub(super) fn derivative(
        &mut self,
        solution: &[Value],
        outputs: &[Value],
    ) -> Result<Read, FramedError> {
        let raised = Read::at(&mut self.raised, solution, outputs)?;
        let lowered = Read::at(&mut self.lowered, solution, outputs)?;
        Ok(raised.slope(lowered, self.step))
    }
}

impl Instance {
    /// Fill in `partials` those in the output of every filter that runs and
    /// has none, and give the partials of such a filter's input: the filter's
    /// place, the unknown, the value.
    ///
    /// A filter in a branch that a parameter switches off still runs, on the
    /// input it would have, while the branch's derivatives are not evaluated.
    pub(super) fn difference_filters(
        &mut self,
        solution: &[Value],
        outputs: &[Value],
        partials: &mut [Option<OutputPartials>],
    ) -> Result<Vec<(usize, usize, Value)>, FramedError> {
        let still: Vec<usize> = self
            .sites
            .iter()
            .zip(&*partials)
            .enumerate()
            .filter(|(_, (site, partials))| {
                partials.is_none() && site.filter.as_ref().is_some_and(|filter| filter.runs)
            })
            .map(|(place, _)| place)
            .collect();
        let mut entries = Vec::new();
        if still.is_empty() {
            return Ok(entries);
        }
        let framed = &mut self.framed;
        let step = |centre: Value| Value::EPSILON.cbrt() * centre.abs().max(1.0);
        for &column in &self.columns {
            let step = step(solution[column]);
            let mut at = |moved: Value| {
                let mut solution = solution.to_vec();
                solution[column] += moved;
                Read::at(framed, &solution, outputs)
            };
            let slope = at(step)?.slope(at(-step)?, step);
            entries.extend(
                still
                    .iter()
                    .map(|&place| (place, column, slope.inputs[place])),
            );
        }
        for (reader, site) in self.sites.iter().enumerate() {
            let step = step(outputs[reader]);
            let mut at = |moved: Value| {
                let mut outputs = outputs.to_vec();
                outputs[reader] += moved;
                Read::at(framed, solution, &outputs)
            };
            let slope = at(step)?.slope(at(-step)?, step);
            if !still.contains(&reader) {
                let inputs = still.iter().map(|&place| slope.inputs[place]);
                entries.extend(
                    still
                        .iter()
                        .zip(inputs)
                        .map(|(&place, u)| (place, site.unknown, u)),
                );
                continue;
            }
            partials[reader] = Some(OutputPartials {
                equations: framed
                    .equation_rows()
                    .iter()
                    .map(|&row| (slope.current[row], slope.companion[row]))
                    .collect(),
                inputs: slope.inputs.into_iter().enumerate().collect(),
            });
        }
        framed.set_outputs(outputs, None);
        Ok(entries)
    }
}
