//! Charges that nothing in the circuit fills or drains over a period.
//!
//! The period map moves such a charge by what the sources give it and by
//! nothing else, so a direction of `M - I` is zero to rounding, and shooting
//! has no equation for it. The charge keeps, but for its sources, the value it
//! starts from, and that is the equation. Differences cannot tell the zero of
//! such a direction from a slow mode, so the balances of the circuit say how
//! many there are, and the Jacobian only where they lie.
//!
//! What a period adds to such a charge cannot be solved away. It is the error
//! of the grid the period is integrated on, or a mean in what feeds it: the
//! first goes as the grid is refined, the second stays, and is refused.

use super::*;
use std::cell::RefCell;
use std::sync::OnceLock;

/// The part of the largest direction of a Jacobian under which the smallest
/// may be nothing but noise.
const NEARLY_SINGULAR: Value = 1e-6;
/// The times of the period at which the circuit's balances are read.
const SAMPLES: usize = 16;

/// How many charges a circuit keeps, and what they start from.
#[derive(Debug, Clone, Default)]
pub(super) struct PssKeptCharges {
    /// The reactive state a transient starts from, if the circuit has one.
    start: Option<Vec<Value>>,
    solutions: Vec<(Value, Vec<Value>)>,
    integrals: Vec<Value>,
    found: OnceLock<Option<KeptCharges>>,
    /// What each coordinate of the last step adds to the charges.
    directions: RefCell<Vec<Vec<Value>>>,
    /// What a period on the present grid adds to the state along them.
    gap: Vec<Value>,
}

#[derive(Debug, Clone)]
struct KeptCharges {
    counts: Vec<usize>,
    names: Vec<String>,
    unstated: Option<String>,
}

/// A Jacobian whose directions along the kept `charges` are ones, and how far
/// each charge is `away` from its start, all in units of `scales`.
pub(super) struct KeptChargeEquations {
    matrix: Vec<Vec<Value>>,
    scales: Vec<Value>,
    charges: Vec<Vec<Value>>,
    away: Vec<Value>,
}

impl PssKeptCharges {
    pub(super) fn starting_from(start: Option<Vec<Value>>) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }

    /// Keep some solutions of the first period, to read the balances in.
    pub(super) fn observe(&mut self, waveform: &TransientResult, integrals: &[Value]) {
        if !self.solutions.is_empty() {
            return;
        }
        let points = waveform.time.len();
        let step = points.div_ceil(SAMPLES).max(1);
        self.solutions = (0..points)
            .step_by(step)
            .map(|point| {
                (
                    waveform.time[point],
                    waveform
                        .voltages
                        .iter()
                        .chain(&waveform.branch_currents)
                        .map(|trace| trace.get(point).copied().unwrap_or(0.0))
                        .collect(),
                )
            })
            .collect();
        self.integrals = integrals.to_vec();
    }

    /// Whether the circuit is known to keep a charge.
    pub(super) fn is_empty(&self) -> bool {
        !matches!(self.found.get(), Some(Some(found)) if !found.counts.is_empty())
    }

    /// Take what a period adds to the charges off the state it ended in.
    pub(super) fn close(&self, end: &mut [Value]) {
        for (value, gap) in end.iter_mut().zip(&self.gap) {
            *value -= gap;
        }
    }

    /// Take what `state` leaves open of its charges as their gap on this
    /// grid, and whether it left any open. For a state that its Newton
    /// correction would not move.
    pub(super) fn take_gaps(&mut self, state: &ShootingState, config: &PssConfig) -> bool {
        let mut added = vec![0.0; state.dimension()];
        for charge in self.directions.get_mut().chunks_exact(2) {
            let growth = pss_dot(&charge[0], &state.residual);
            for (total, along) in added.iter_mut().zip(&charge[1]) {
                *total += growth * along;
            }
        }
        let open =
            (0..added.len()).any(|index| added[index].abs() > tolerance(state, config, index));
        if open {
            self.gap.resize(added.len(), 0.0);
            for (gap, added) in self.gap.iter_mut().zip(added) {
                *gap += added;
            }
        }
        open
    }

    /// Forget the gap of another grid.
    pub(super) fn clear_gaps(&mut self) {
        self.gap.clear();
    }

    /// The refusal of a gap on this grid that the grid does not explain. One
    /// that is only the grid's error shrinks at least twofold from the grid
    /// `coarse` was found on, of half as many steps, so it is no larger than
    /// what the refinement changed.
    pub(super) fn refusal(
        &self,
        coarse: &Self,
        state: &ShootingState,
        config: &PssConfig,
    ) -> Option<SimulationError> {
        let at = |gap: &[Value], index: usize| gap.get(index).copied().unwrap_or(0.0);
        let grows = (0..self.gap.len()).any(|index| {
            let gap = at(&self.gap, index);
            let explained = 2.0 * (gap - at(&coarse.gap, index)).abs();
            gap.abs() > explained + tolerance(state, config, index)
        });
        let names = &self.found.get()?.as_ref()?.names;
        grows.then(|| {
            let advice = if names.iter().any(|name| name.contains("behavioral source")) {
                "Take the mean out of what sdt() or idt() integrates, or count a phase with \
                 idtmod(), which repeats after whole turns."
            } else {
                "Take the mean out of what feeds it, or give it a DC path."
            };
            SimulationError::Circuit(format!(
                "{} does not repeat: every period of the {} fundamental changes it by the same \
                 amount, and nothing in the circuit brings it back. {advice}",
                names.join(" or "),
                crate::analysis::whole_turns::hertz(state.period.recip()),
            ))
        })
    }
}

fn tolerance(state: &ShootingState, config: &PssConfig, index: usize) -> Value {
    let size = state.x0[index].abs().max(state.x_t[index].abs());
    config.tolerance.mul_add(size, config.abstol)
}

/// An orthonormal basis of the `rank` columns of `matrix`, in rows, that lie
/// furthest from each other, and the length of what the next one adds.
fn leading_columns(matrix: &[Vec<Value>], rank: usize) -> (Vec<Vec<Value>>, Value) {
    let n = matrix.len();
    let mut columns: Vec<Vec<Value>> = (0..n)
        .map(|column| matrix.iter().map(|row| row[column]).collect())
        .collect();
    let mut basis: Vec<Vec<Value>> = Vec::with_capacity(rank);
    loop {
        let next = columns
            .iter()
            .map(|column| pss_dot(column, column).sqrt())
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let Some((index, length)) = next else {
            return (basis, 0.0);
        };
        if basis.len() == rank || length == 0.0 {
            return (basis, length);
        }
        let mut direction = columns.swap_remove(index);
        project_out(&basis, &mut direction);
        let length = pss_dot(&direction, &direction).sqrt();
        if length == 0.0 {
            continue;
        }
        for value in &mut direction {
            *value /= length;
        }
        for column in &mut columns {
            project_out(std::slice::from_ref(&direction), column);
        }
        basis.push(direction);
    }
}

fn project_out(basis: &[Vec<Value>], vector: &mut [Value]) {
    for direction in basis {
        let along = pss_dot(direction, vector);
        for (value, part) in vector.iter_mut().zip(direction) {
            *value -= along * part;
        }
    }
}

/// An orthonormal basis of what `basis` leaves of `n` dimensions.
fn complement(basis: &[Vec<Value>], n: usize) -> Vec<Vec<Value>> {
    let mut rest: Vec<Vec<Value>> = Vec::with_capacity(n - basis.len());
    while basis.len() + rest.len() < n {
        let direction = (0..n)
            .map(|axis| {
                let mut unit = vec![0.0; n];
                unit[axis] = 1.0;
                project_out(basis, &mut unit);
                project_out(&rest, &mut unit);
                let length = pss_dot(&unit, &unit).sqrt();
                (length, unit)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        let Some((length, mut direction)) = direction else {
            break;
        };
        for value in &mut direction {
            *value /= length;
        }
        project_out(basis, &mut direction);
        project_out(&rest, &mut direction);
        rest.push(direction);
    }
    rest
}

impl Engine {
    /// The reactive state a transient of `circuit` starts from, where its
    /// start differs from `circuit`'s own operating point.
    pub(super) fn pss_transient_start(
        &self,
        netlist: &Netlist,
        circuit: &PssCircuit,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let own = circuit.dc_floating_component_nodes.is_empty()
            && circuit.voltage_sources.max_dc_to_transient_delta(0.0) == 0.0
            && circuit.current_sources.max_dc_to_transient_delta(0.0) == 0.0;
        if own {
            return Ok(Some(circuit.extract_state()));
        }
        let mut start = circuit.clone();
        let mut solve = || -> Result<Vec<Value>, SimulationError> {
            let mut matrix = self.build_matrix(&start)?;
            start.link_indices(&matrix);
            let solution = self.transient_start(netlist, &mut start, &mut matrix, abort)?;
            self.pss_initialize_reactive_state(&mut start, &solution)?;
            start.initialize_prescribed_currents()?;
            Ok(start.extract_state())
        };
        match solve() {
            Ok(state) => Ok(Some(state)),
            Err(SimulationError::Aborted) => Err(SimulationError::Aborted),
            Err(error) => {
                log::debug!("no transient start for the charges a circuit keeps: {error}");
                Ok(None)
            }
        }
    }

    /// The equations of a shooting step in `coordinates`, in ascending order,
    /// that takes each charge the circuit keeps to the value it starts from.
    /// None for a circuit that keeps none.
    pub(super) fn pss_kept_charge_equations(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        coordinates: &[usize],
        jacobian: &[Vec<Value>],
        config: &PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<Option<KeptChargeEquations>, SimulationError> {
        let n = coordinates.len();
        let kept = &circuit.kept_charges;
        if n == 0
            || config.is_autonomous()
            || jacobian.len() != n
            || jacobian.iter().flatten().any(|value| !value.is_finite())
        {
            return Ok(None);
        }
        let scales = coordinates
            .iter()
            .map(|&index| {
                circuit.perturbation_scale(
                    index,
                    state.x0[index],
                    self.current_abstol() / self.voltage_abstol(),
                    self.config.convergence_config.charge_abstol / self.voltage_abstol(),
                )
            })
            .collect::<Vec<_>>();
        let scaled = jacobian
            .iter()
            .zip(&scales)
            .map(|(row, own)| {
                row.iter()
                    .zip(&scales)
                    .map(|(value, scale)| value * scale / own)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let largest = leading_columns(&scaled, 0).1;
        let nearly_singular =
            |tail: Value| largest == 0.0 || tail <= NEARLY_SINGULAR * largest.max(1.0);
        if !nearly_singular(leading_columns(&scaled, n - 1).1) {
            return Ok(None);
        }
        let found = kept.found.get_or_init(|| {
            self.open_charges_of(
                circuit,
                // A source can hold every harmonic that the grid can.
                (state.period.recip(), circuit.grid_steps(config) / 2),
                &kept.solutions,
                &kept.integrals,
                abort,
            )
            .map(|report| KeptCharges {
                counts: report.counts,
                names: report.names,
                unstated: report.unstated,
            })
        });
        let Some(found) = found.as_ref().filter(|found| !found.counts.is_empty()) else {
            return Ok(None);
        };
        if let Some(name) = &found.unstated {
            return Err(SimulationError::Circuit(format!(
                "nothing in the circuit settles {name}, and shooting cannot tell what value it \
                 keeps. Give it a DC path, for example a large resistor to ground."
            )));
        }
        let Some(start) = kept
            .start
            .as_ref()
            .filter(|start| start.len() == state.dimension())
        else {
            return Err(SimulationError::Circuit(format!(
                "nothing in the circuit settles {}, and its value at the start of a transient is \
                 not known to shooting. Give it a DC path, for example a large resistor to ground.",
                found.names.join(" or "),
            )));
        };
        // A held phase can leave directions that the Jacobian cannot tell from
        // the charges.
        let count = found.counts.last().copied().unwrap_or(0);
        if n < state.dimension()
            && count < n
            && nearly_singular(leading_columns(&scaled, n - count - 1).1)
        {
            return Ok(None);
        }
        let mut charges: Vec<Vec<Value>> = Vec::new();
        for &count in &found.counts {
            if count > n {
                return Ok(None);
            }
            let rest = scaled
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    project_out(&charges, &mut row);
                    row
                })
                .collect::<Vec<_>>();
            let (reached, tail) = leading_columns(&rest, n - count);
            if !nearly_singular(tail) {
                return Ok(None);
            }
            charges = complement(&reached, n);
        }
        let away = charges
            .iter()
            .map(|charge| {
                charge
                    .iter()
                    .zip(coordinates)
                    .zip(&scales)
                    .map(|((part, &index), scale)| part * (state.x0[index] - start[index]) / scale)
                    .sum()
            })
            .collect::<Vec<Value>>();
        let spread = |parts: &mut dyn Iterator<Item = Value>| {
            let mut all = vec![0.0; state.dimension()];
            for (&index, part) in coordinates.iter().zip(parts) {
                all[index] = part;
            }
            all
        };
        *kept.directions.borrow_mut() = charges
            .iter()
            .flat_map(|charge| {
                let along = charge.iter().zip(&scales);
                [
                    spread(&mut along.clone().map(|(part, scale)| part / scale)),
                    spread(&mut along.map(|(part, scale)| part * scale)),
                ]
            })
            .collect();
        let mut matrix = scaled;
        for charge in &charges {
            for row in 0..n {
                for column in 0..n {
                    matrix[row][column] += charge[row] * charge[column];
                }
            }
        }
        Ok(Some(KeptChargeEquations {
            matrix,
            scales,
            charges,
            away,
        }))
    }

    /// The step of `equations` that closes `rhs`. It takes the charges back to
    /// their start, or leaves them where they are.
    pub(super) fn pss_solve_kept_charges(
        &self,
        equations: &KeptChargeEquations,
        rhs: &[Value],
        to_start: bool,
    ) -> Result<Vec<Value>, SimulationError> {
        let scales = &equations.scales;
        let mut wanted = rhs
            .iter()
            .zip(scales)
            .map(|(value, scale)| value / scale)
            .collect::<Vec<_>>();
        let turned = equations
            .charges
            .iter()
            .zip(&equations.away)
            .map(|(charge, away)| {
                let away = if to_start { *away } else { 0.0 };
                away - pss_dot(charge, &wanted)
            })
            .collect::<Vec<_>>();
        for (charge, turned) in equations.charges.iter().zip(turned) {
            for (value, part) in wanted.iter_mut().zip(charge) {
                *value += part * turned;
            }
        }
        let step = self.pss_solve_linear_system(&equations.matrix, &wanted)?;
        Ok(step
            .iter()
            .zip(scales)
            .map(|(value, scale)| value * scale)
            .collect())
    }
}
