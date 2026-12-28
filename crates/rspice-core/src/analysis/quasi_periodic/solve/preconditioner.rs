//! Certified circuit-sized mean-derivative solves for each retained tone tuple.
use super::evaluation::Evaluation;
use super::*;
use crate::analysis::quasi_periodic::{check_abort, finite};
use crate::solver::{ComplexMatrix, SolverError, StaticMatrix};
use std::collections::BTreeMap;

pub(super) struct FrequencyBlocks {
    blocks: Vec<Option<ComplexMatrix>>,
    unknowns: usize,
    entries: usize,
    /// What the DC equations read of the other lines.
    origin: Vec<OriginEntry>,
    /// Constant derivatives make these blocks and `origin` the entire
    /// Jacobian.
    pub exact: bool,
}

impl FrequencyBlocks {
    pub fn build(
        work: &Workspace<'_>,
        evaluation: &Evaluation,
        abort: &dyn AbortSignal,
    ) -> Result<Self, Error> {
        check_abort(abort)?;
        let first = evaluation
            .jacobian
            .first()
            .ok_or_else(|| Error::InvalidConfig("missing QPSS derivative samples".into()))?;
        let exact = evaluation.jacobian.iter().all(|sample| {
            sample.conductance == first.conductance && sample.capacitance == first.capacitance
        });
        let mut means: BTreeMap<(usize, usize), (Value, Value)> = BTreeMap::new();
        let samples = if exact {
            &evaluation.jacobian[..1]
        } else {
            &evaluation.jacobian[..]
        };
        let divisor = samples.len() as Value;
        for sample in samples {
            check_abort(abort)?;
            for (is_charge, terms) in [(false, &sample.conductance), (true, &sample.capacitance)] {
                for &(row, col, value) in terms {
                    let pair = means.entry((row, col)).or_default();
                    if is_charge {
                        pair.1 += value / divisor;
                    } else {
                        pair.0 += value / divisor;
                    }
                }
            }
        }
        let n = work.unknowns;
        let entries = work.grid.len();
        let dc = entries / 2;
        let (at_dc, origin): (Vec<_>, Vec<_>) = evaluation
            .origin
            .iter()
            .copied()
            .partition(|&(_, _, line, _)| line == 0);
        let mut blocks = Vec::with_capacity(dc + 1);
        for k in dc..entries {
            check_abort(abort)?;
            let mut pattern: Vec<_> = (0..n).map(|i| (i, i, 0.0)).collect();
            pattern.extend(means.keys().map(|&(r, c)| (r, c, 0.0)));
            pattern.extend(work.linear[k].iter().map(|&(r, c, _)| (r, c, 0.0)));
            let at_origin = at_dc.iter().filter(|_| k == dc);
            pattern.extend(at_origin.clone().map(|&(r, c, _, _)| (r, c, 0.0)));
            let structure = StaticMatrix::from_triplets(n, n, &pattern)?;
            let mut matrix = ComplexMatrix::from_real_structure(&structure);
            let jw = Complex64::new(0.0, std::f64::consts::TAU * work.grid.frequencies_hz()[k]);
            for (&(row, col), &(g, c)) in &means {
                let value = Complex64::new(g, 0.0) + jw * c;
                if !finite(value) {
                    return Err(Error::Numerical("QPSS mean derivative overflowed".into()));
                }
                matrix.add(row, col, value);
            }
            for &(row, col, value) in &work.linear[k] {
                matrix.add(row, col, value);
            }
            for &(row, col, _, value) in at_origin {
                matrix.add(row, col, value);
            }
            // Factor even an unexcited block. No pivot regularization may
            // turn a floating linear circuit into a qualified zero solution.
            match matrix.solve(&vec![Complex64::ZERO; n]) {
                Ok(_) => blocks.push(Some(matrix)),
                Err(SolverError::SingularMatrix | SolverError::InaccurateSolution(_)) if !exact => {
                    // A singular mean block need not imply a singular coupled
                    // operator. Identity is a preconditioner only; the complete
                    // inverse certificate below still decides qualification.
                    blocks.push(None);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self {
            blocks,
            unknowns: n,
            entries,
            origin,
            exact,
        })
    }

    pub fn apply(
        &mut self,
        direction: &[Value],
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        check_abort(abort)?;
        if direction.len() != self.unknowns * self.entries {
            return Err(Error::InvalidConfig(
                "QPSS block vector has the wrong size".into(),
            ));
        }
        let mut spectra = coordinates::decode(direction, self.entries);
        let dc = self.entries / 2;
        let mut rhs = vec![Complex64::ZERO; self.unknowns];
        // The DC equations read the other lines, so DC comes last.
        for (offset, matrix) in self.blocks.iter_mut().enumerate().rev() {
            check_abort(abort)?;
            let k = dc + offset;
            for row in 0..self.unknowns {
                rhs[row] = spectra[row][k] * divisors[row];
            }
            if offset == 0 {
                for &(row, col, line, value) in &self.origin {
                    rhs[row].re -= (value * spectra[col][dc + line]).re;
                }
            }
            let solved = match matrix {
                Some(matrix) => matrix.solve(&rhs)?,
                None => rhs.clone(),
            };
            for (row, value) in solved.into_iter().enumerate() {
                if !finite(value) || (k == dc && value.im != 0.0) {
                    return Err(Error::Numerical(
                        "QPSS block solve returned invalid real coordinates".into(),
                    ));
                }
                spectra[row][k] = value;
                spectra[row][self.entries - 1 - k] = value.conj();
            }
        }
        Ok(coordinates::encode(&spectra))
    }

    /// The transpose of [`Self::apply`] in the same real coordinates. Each
    /// tone's block is solved in its conjugate-transposed form, then the
    /// equations are rescaled: the one-half weight of a conjugate pair in
    /// the real inner product is the same on both sides of a tone-diagonal
    /// operator, so it cancels.
    pub fn apply_transpose(
        &mut self,
        direction: &[Value],
        divisors: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        check_abort(abort)?;
        if direction.len() != self.unknowns * self.entries {
            return Err(Error::InvalidConfig(
                "QPSS block vector has the wrong size".into(),
            ));
        }
        let mut spectra = coordinates::decode(direction, self.entries);
        let dc = self.entries / 2;
        let mut rhs = vec![Complex64::ZERO; self.unknowns];
        let mut solved = Vec::with_capacity(self.unknowns);
        let mut read = vec![0.0; self.unknowns];
        for (offset, matrix) in self.blocks.iter_mut().enumerate() {
            check_abort(abort)?;
            let k = dc + offset;
            for row in 0..self.unknowns {
                rhs[row] = spectra[row][k].conj();
            }
            for &(row, col, line, value) in &self.origin {
                if line == offset {
                    rhs[col] -= value * read[row];
                }
            }
            // A^H y = v is A^T conj(y) = conj(v).
            match matrix {
                Some(matrix) => matrix.solve_transpose_into(&rhs, &mut solved)?,
                None => solved.clone_from(&rhs),
            }
            if offset == 0 {
                for (read, value) in read.iter_mut().zip(&solved) {
                    *read = value.re;
                }
            }
            for (row, value) in solved.iter().enumerate() {
                let value = value.conj() * divisors[row];
                if !finite(value) || (k == dc && value.im != 0.0) {
                    return Err(Error::Numerical(
                        "QPSS transposed block solve returned invalid real coordinates".into(),
                    ));
                }
                spectra[row][k] = value;
                spectra[row][self.entries - 1 - k] = value.conj();
            }
        }
        Ok(coordinates::encode(&spectra))
    }
}
