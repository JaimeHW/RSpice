//! The charges that the balances of a circuit leave open.
//!
//! In a steady state the mean current into a node, the mean voltage of a
//! winding and the mean input of an integral are zero. Some sums of these
//! balances hold whatever the state is: that of a capacitor nothing
//! discharges, of an integral nothing answers, of two integrals of one input.
//! Such a sum fixes no value. It says that the same sum of charges, fluxes
//! and integrals keeps the value it starts from, but for what the sources
//! give it in between, so that value takes the place of the balance.

use super::integrals::prescribed::PrescribedIntegral;
use super::*;
use crate::analysis::quasi_periodic::QuasiPeriodicGrid;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f64::consts::{PI, TAU};

mod independent_phases;
pub(super) use independent_phases::{PhaseSolve, growth_refusal};

/// What terms that cancel may leave, against their size.
const ROUNDING: Value = 1e-13;
/// How often a solution may change which charges the circuit holds.
const MAX_PASSES: usize = 4;

/// Rows of the balances that a sum adds, each with its weight.
type WeightedBalances = Vec<(usize, Value)>;

/// What an orbit repeats over.
#[derive(Clone, Copy)]
enum Basis<'a> {
    /// The period of the solver's fundamental.
    Period,
    /// The phases of independent tones, all zero where a transient starts.
    Phases(&'a QuasiPeriodicGrid),
}

/// The spectrum of every unknown from DC on, with half of each other line,
/// whose conjugate is the other half.
type Lines<'a> = Vec<&'a [Complex64]>;

/// A sum of charges that the circuit neither fills nor drains.
#[derive(Debug, Clone)]
pub(super) struct HeldCharge {
    /// The balance the held value stands in for.
    row: usize,
    /// The balance that stores the charge, which names it.
    stores: usize,
    /// The balances whose sum holds whatever the state is.
    balances: WeightedBalances,
    /// The charge that is linear in the unknowns: a coefficient for every
    /// line of the spectrum, or one for all of them.
    linear: Vec<(usize, Vec<Complex64>)>,
    /// Whether devices add charge that has to be sampled.
    sampled: bool,
    /// Whether every unknown cancels in the sum. In the others, equations that
    /// store nothing settle some unknowns at every instant.
    exact: bool,
    start: Value,
}

impl HeldCharge {
    /// Whether the charge is made of `phases` alone, and whether it has one.
    fn phases(&self, phases: &BTreeSet<usize>) -> (bool, bool) {
        let mut stored = self
            .linear
            .iter()
            .map(|(column, _)| phases.contains(column));
        (
            !self.sampled && stored.clone().all(|phase| phase),
            stored.any(|phase| phase),
        )
    }

    /// The balance that names the charge, and what fills it, where that is
    /// more than rounding. `balance` gives the mean that each row leaves of an
    /// orbit sampled at so many `points`, and the size of all its terms: the
    /// mean of a wave carries the rounding of the wave.
    fn growth(
        &self,
        balance: impl Fn(usize) -> (Value, Value),
        tolerance: Value,
        points: usize,
    ) -> Option<(usize, Value)> {
        let mut mean = 0.0;
        let mut size = 0.0;
        for &(row, weight) in &self.balances {
            let (value, terms) = balance(row);
            mean += weight * value;
            size += weight.abs() * terms;
        }
        // A sum that is not exact reads unknowns that the solve settled to its
        // tolerance.
        let least = if self.exact { 0.0 } else { tolerance * size };
        (mean.abs() > least && grows(mean, size, points)).then_some((self.stores, mean))
    }

    fn replaces(&self, other: &Self) -> bool {
        self.row == other.row
            && self.balances.len() == other.balances.len()
            && self
                .balances
                .iter()
                .zip(&other.balances)
                .all(|(a, b)| a.0 == b.0 && (a.1 - b.1).abs() <= 1e-6 * a.1.abs())
    }
}

/// One balance's coefficient of one unknown over the period.
#[derive(Clone, Default)]
struct Coefficient {
    spectrum: Vec<Complex64>,
    size: Value,
}

impl Coefficient {
    fn add(&mut self, harmonic: usize, value: Complex64) {
        if self.spectrum.len() <= harmonic {
            self.spectrum.resize(harmonic + 1, Complex64::ZERO);
        }
        self.spectrum[harmonic] += value;
        self.size = self.size.max(value.norm());
    }

    fn at(&self, harmonic: usize) -> Complex64 {
        self.spectrum
            .get(harmonic)
            .copied()
            .filter(|value| value.norm() > ROUNDING * self.size)
            .unwrap_or(Complex64::ZERO)
    }

    /// Whether the coefficient moves over the period, whichever way its
    /// spectrum counts it.
    fn moves(&self) -> bool {
        let rest = || (1..self.spectrum.len()).map(|harmonic| self.at(harmonic));
        rest().any(|value| value != Complex64::ZERO) && rest().any(|value| value != self.at(0))
    }
}

type Balances = BTreeMap<(usize, usize), Coefficient>;

/// What each balance stores.
#[derive(Default)]
struct Storage {
    linear: BTreeMap<(usize, usize), Vec<Complex64>>,
    /// The device charge of each balance at the start of the period, by
    /// unknown.
    sampled: BTreeMap<(usize, usize), Value>,
    /// Balances whose storage has no such form.
    beyond: BTreeSet<usize>,
}

impl Storage {
    fn add(&mut self, row: usize, column: usize, value: Value) {
        if value != 0.0 {
            let entry = self
                .linear
                .entry((row, column))
                .or_insert_with(|| vec![Complex64::ZERO]);
            for term in entry {
                *term += value;
            }
        }
    }

    fn row<T>(map: &BTreeMap<(usize, usize), T>, row: usize) -> impl Iterator<Item = (usize, &T)> {
        map.range((row, 0)..=(row, usize::MAX))
            .map(|(&(_, column), value)| (column, value))
    }
}

/// Leave out the integrals of rates that are known before the solve: they are
/// no unknowns.
fn forget_known(known: &BTreeSet<usize>, balances: &mut Balances, storage: &mut Storage) {
    if !known.is_empty() {
        balances.retain(|(row, column), _| !known.contains(row) && !known.contains(column));
        storage.linear.retain(|(row, _), _| !known.contains(row));
    }
}

/// How a solve starts to hold charges.
pub(super) struct Opening {
    /// Whether the solution has to be asked which charges it leaves open.
    pub(super) unsettled: bool,
    /// The primitives of integrals that are solved for instead.
    primitives: Vec<(usize, PrescribedIntegral)>,
}

/// The charges that a circuit leaves open over given states.
pub(crate) struct OpenChargeReport {
    /// How many are open, and how many once those keep their values, and so
    /// on until none is added.
    pub(crate) counts: Vec<usize>,
    pub(crate) names: Vec<String>,
    /// The first one that is no fixed sum over the unknowns.
    pub(crate) unstated: Option<String>,
}

#[derive(Default)]
struct OpenCharges {
    held: Vec<HeldCharge>,
    counts: Vec<usize>,
    /// A balance of a sum whose charge cannot be stated.
    beyond: Option<usize>,
}

/// Whether a mean of terms of this size is more than the rounding of a wave
/// of so many points. A tolerance of the solve is no licence for a value that
/// grows.
fn grows(mean: Value, size: Value, points: usize) -> bool {
    mean.abs() > 64.0 * Value::EPSILON * (points as Value).log2().max(1.0) * size
}

fn check_abort(abort: &dyn AbortSignal) -> Result<(), HbError> {
    if abort.is_aborted() {
        Err(HbError::Aborted)
    } else {
        Ok(())
    }
}

/// The sums of balances in which every unknown cancels, each with a balance
/// of its own, which no other sum has and which it counts once. `late` ranks
/// the balances: a higher one is rather a sum's own.
fn cancelling_sums(
    rows: usize,
    balances: &Balances,
    late: &[u8],
    abort: &dyn AbortSignal,
) -> Result<Vec<(usize, WeightedBalances)>, HbError> {
    // Every unknown says, once for each harmonic of its coefficients, that
    // the weighted sum of its coefficients is zero.
    type Equation = Vec<(usize, Value, Value)>;
    let mut equations: BTreeMap<(usize, usize, bool), Equation> = BTreeMap::new();
    for (&(row, column), coefficient) in balances {
        for harmonic in 0..coefficient.spectrum.len() {
            let value = coefficient.at(harmonic);
            for (imaginary, value) in [(false, value.re), (true, value.im)] {
                if value.abs() > ROUNDING * coefficient.size {
                    equations
                        .entry((harmonic, column, imaginary))
                        .or_default()
                        .push((row, value, coefficient.size));
                }
            }
        }
    }
    let equations: Vec<_> = equations.into_values().collect();
    // A balance that alone has an unknown is in no sum, and so in turn.
    let mut uses = vec![Vec::new(); rows];
    let mut left: Vec<usize> = equations.iter().map(Vec::len).collect();
    for (index, equation) in equations.iter().enumerate() {
        for &(row, _, _) in equation {
            uses[row].push(index);
        }
    }
    let mut open = vec![true; rows];
    let mut single: VecDeque<usize> = (0..equations.len()).filter(|&i| left[i] == 1).collect();
    while let Some(index) = single.pop_front() {
        let Some(&(row, _, _)) = equations[index].iter().find(|&&(row, _, _)| open[row]) else {
            continue;
        };
        open[row] = false;
        for &other in &uses[row] {
            left[other] -= 1;
            if left[other] == 1 {
                single.push_back(other);
            }
        }
    }
    let mut order: Vec<usize> = (0..equations.len()).filter(|&i| left[i] > 0).collect();
    order.sort_by_key(|&index| left[index]);
    // Each settled balance's weight, from those of the balances still open.
    let mut settled: Vec<Option<BTreeMap<usize, Value>>> = vec![None; rows];
    let mut readers: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); rows];
    for index in order {
        check_abort(abort)?;
        let mut line: BTreeMap<usize, (Value, Value)> = BTreeMap::new();
        for &(row, value, size) in equations[index].iter().filter(|term| open[term.0]) {
            let mut add = |row: usize, value: Value, size: Value| {
                let (total, largest) = line.entry(row).or_default();
                *total += value;
                *largest = largest.max(size);
            };
            match &settled[row] {
                None => add(row, value, size),
                Some(known) => {
                    for (&free, &weight) in known {
                        add(free, value * weight, (size * weight).abs());
                    }
                }
            }
        }
        line.retain(|_, (value, size)| value.abs() > ROUNDING * *size);
        let largest = line
            .values()
            .fold(0.0, |most: Value, (value, _)| most.max(value.abs()));
        let Some((&pivot, &(divisor, _))) = line
            .iter()
            .filter(|(_, (value, _))| value.abs() > 1e-6 * largest)
            .min_by(|(a, (left, _)), (b, (right, _))| {
                late[**a]
                    .cmp(&late[**b])
                    .then(right.abs().total_cmp(&left.abs()))
            })
        else {
            continue;
        };
        line.remove(&pivot);
        let known: BTreeMap<usize, Value> = line
            .into_iter()
            .map(|(row, (value, _))| (row, -value / divisor))
            .collect();
        for reader in std::mem::take(&mut readers[pivot]) {
            let Some(other) = settled[reader].as_mut() else {
                continue;
            };
            let Some(factor) = other.remove(&pivot) else {
                continue;
            };
            for (&free, &weight) in &known {
                let term = factor * weight;
                let entry = other.entry(free).or_insert(0.0);
                let size = entry.abs().max(term.abs());
                *entry += term;
                if entry.abs() <= ROUNDING * size {
                    other.remove(&free);
                    readers[free].remove(&reader);
                } else {
                    readers[free].insert(reader);
                }
            }
        }
        for &free in known.keys() {
            readers[free].insert(pivot);
        }
        settled[pivot] = Some(known);
    }
    Ok((0..rows)
        .filter(|&own| open[own] && settled[own].is_none())
        .map(|own| {
            let mut sum: WeightedBalances = readers[own]
                .iter()
                .filter_map(|&row| Some((row, *settled[row].as_ref()?.get(&own)?)))
                .chain(std::iter::once((own, 1.0)))
                .collect();
            sum.sort_by_key(|&(row, _)| row);
            (own, sum)
        })
        .collect())
}

/// Name each charge after a balance whose unknown nothing settles, or that
/// stores one: an unknown that can shift, alone or with others, and change
/// nothing that any balance reads.
fn name_unsettled(
    charges: &mut [HeldCharge],
    balances: &Balances,
    storage: &Storage,
    late: &[u8],
    abort: &dyn AbortSignal,
) -> Result<(), HbError> {
    let stores = |held: &HeldCharge| {
        let stores = held.balances.iter().map(|term| term.0);
        stores.filter(|&row| late[row] > 0).collect::<Vec<_>>()
    };
    if charges.iter().all(|held| stores(held).len() < 2) {
        return Ok(());
    }
    let readers = balances
        .iter()
        .map(|(&(row, column), coefficient)| ((column, row), coefficient.clone()))
        .collect();
    let shifts: BTreeSet<usize> =
        cancelling_sums(late.len(), &readers, &vec![0; late.len()], abort)?
            .into_iter()
            .flat_map(|(_, sum)| sum)
            .map(|(unknown, _)| unknown)
            .collect();
    let free = |row: usize| {
        let linear = Storage::row(&storage.linear, row).map(|(column, _)| column);
        let mut stored =
            linear.chain(Storage::row(&storage.sampled, row).map(|(column, _)| column));
        (
            shifts.contains(&row),
            stored.any(|column| shifts.contains(&column)),
        )
    };
    for held in charges {
        let named = stores(held)
            .into_iter()
            .max_by_key(|&row| (free(row), late[row], row == held.row));
        held.stores = named.unwrap_or(held.stores);
    }
    Ok(())
}

/// The unknowns that the equations without storage settle at every instant,
/// whatever the others are, as sources settle the nodes they drive.
fn settled_at_once(rows: usize, balances: &Balances, storage: &Storage) -> BTreeSet<usize> {
    let stores: BTreeSet<usize> = storage
        .linear
        .keys()
        .chain(storage.sampled.keys())
        .map(|&(row, _)| row)
        .chain(storage.beyond.iter().copied())
        .collect();
    let mut reads = vec![Vec::new(); rows];
    let mut readers = vec![Vec::new(); rows];
    for (&(row, column), coefficient) in balances {
        if !stores.contains(&row) && coefficient.size > 0.0 {
            reads[row].push(column);
            readers[column].push(row);
        }
    }
    // Give each equation an unknown of its own, as far as they go.
    let mut owner: Vec<Option<usize>> = vec![None; rows];
    let mut own: Vec<Option<usize>> = vec![None; rows];
    for root in 0..rows {
        let mut from: BTreeMap<usize, usize> = BTreeMap::new();
        let mut pending = vec![root];
        let mut free = None;
        'search: while let Some(row) = pending.pop() {
            for &column in &reads[row] {
                if from.contains_key(&column) {
                    continue;
                }
                from.insert(column, row);
                match owner[column] {
                    Some(other) => pending.push(other),
                    None => {
                        free = Some(column);
                        break 'search;
                    }
                }
            }
        }
        while let Some(column) = free {
            let row = from[&column];
            owner[column] = Some(row);
            free = own[row].replace(column);
        }
    }
    // An unknown without an equation leaves open every one that its
    // equations have to settle.
    let mut open: Vec<bool> = owner.iter().map(Option::is_none).collect();
    let mut pending: Vec<usize> = (0..rows).filter(|&column| open[column]).collect();
    while let Some(column) = pending.pop() {
        for &row in &readers[column] {
            if let Some(other) = own[row]
                && !std::mem::replace(&mut open[other], true)
            {
                pending.push(other);
            }
        }
    }
    (0..rows).filter(|&column| !open[column]).collect()
}

/// A charge's pivot unknown, its terms as parts of that one's, and whether
/// they are the same at every frequency.
type Independent = (usize, WeightedBalances, bool);

impl HbSolver {
    /// The circuit's nodes and physical branches where a transient starts. A
    /// charge that nothing fills or drains keeps its value there. An unknown
    /// value is not a number.
    pub(crate) fn set_start_solution(&mut self, solution: Vec<Value>) {
        self.start_solution = Some(solution);
        self.start_is_missing = false;
    }

    /// Whether the last solve ended because a charge keeps the value it
    /// starts from and [`Self::set_start_solution`] did not give the start.
    pub(crate) fn start_is_missing(&self) -> bool {
        self.start_is_missing
    }

    fn circuit_unknowns(&self) -> usize {
        self.num_nodes + self.exact_mna_branches().len()
    }

    fn lines(state: &HbSolverState) -> Lines<'_> {
        state
            .x
            .iter()
            .chain(&state.mna_branch_currents)
            .map(Vec::as_slice)
            .collect()
    }

    /// The angular frequency of every line of a spectrum from DC on.
    fn line_rates(&self, basis: Basis<'_>) -> Vec<Value> {
        let fundamental = 2.0 * PI * self.config.fundamental_freq;
        match basis {
            Basis::Period => (0..=self.num_harmonics)
                .map(|harmonic| harmonic as Value * fundamental)
                .collect(),
            Basis::Phases(grid) => grid.frequencies_hz()[grid.dc_index()..]
                .iter()
                .map(|frequency| TAU * frequency)
                .collect(),
        }
    }

    /// What the linear part of every balance reads at DC and stores.
    fn linear_balances(&self, basis: Basis<'_>) -> Result<(Balances, Storage), HbError> {
        let n = self.circuit_unknowns();
        let rates = self.line_rates(basis);
        let mut balances = Balances::new();
        self.visit_periodic_linear_entries(0.0, false, |row, column, value| {
            if value != Complex64::ZERO {
                balances.entry((row, column)).or_default().add(0, value);
            }
            Ok(())
        })
        .map_err(|error| HbError::InvalidCircuit(error.to_string()))?;
        let mut storage = Storage::default();
        for &(row, column, value) in &self.c_matrix {
            storage.add(row, column, value);
        }
        for (index, branch) in self.exact_mna_branches().iter().enumerate() {
            if let ExactMnaBranch::Inductor { inductance, .. } = branch {
                let row = self.num_nodes + index;
                storage.add(row, row, -*inductance);
            }
        }
        for &(row, column, inductance) in &self.exact_mna_inductance_entries {
            storage.add(row, column, -inductance);
        }
        let omega0 = 2.0 * PI * self.config.fundamental_freq;
        for network in &self.exact_periodic_networks {
            if let ExactPeriodicNetwork::StatefulOperator {
                output,
                transfer: HbOperatorTransfer::MeanFreeIntegral,
                ..
            } = network
            {
                storage.add(*output, *output, -1.0);
                continue;
            }
            let mut stored: BTreeMap<(usize, usize), Vec<Complex64>> = BTreeMap::new();
            let mut linear = !matches!(network, ExactPeriodicNetwork::ScalarLtra { .. });
            for (line, &rate) in rates.iter().enumerate() {
                let visit = |row, column, value| {
                    let spectrum = stored
                        .entry((row, column))
                        .or_insert_with(|| vec![Complex64::ZERO; rates.len()]);
                    spectrum[line] += value;
                };
                linear &= if line == 0 {
                    network.try_visit_frequency_derivative_entries(0.0, n, visit)
                } else {
                    network.try_visit_frequency_difference_entries(0.0, rate, n, visit)
                }
                .is_ok();
            }
            if !linear {
                network.try_visit_direct_entries(omega0, n, |row, _, _| {
                    storage.beyond.insert(row);
                })?;
                continue;
            }
            for ((row, column), spectrum) in stored {
                if spectrum.iter().all(|value| *value == spectrum[0]) {
                    storage.add(row, column, spectrum[0].re);
                    continue;
                }
                let entry = storage
                    .linear
                    .entry((row, column))
                    .or_insert_with(|| vec![Complex64::ZERO]);
                let constant = if entry.len() == 1 {
                    entry[0]
                } else {
                    Complex64::ZERO
                };
                if entry.len() == 1 {
                    *entry = vec![constant; rates.len()];
                }
                for (total, value) in entry.iter_mut().zip(spectrum) {
                    *total += value;
                }
            }
        }
        Ok((balances, storage))
    }

    /// The unknowns where a transient starts.
    fn state_at_origin(lines: &Lines<'_>) -> Vec<Value> {
        lines
            .iter()
            .map(|spectrum| {
                spectrum.first().map_or(0.0, |dc| dc.re)
                    + 2.0 * spectrum.iter().skip(1).map(|value| value.re).sum::<Value>()
            })
            .collect()
    }

    /// The columns of the expression integrals.
    pub(super) fn integral_columns(&self) -> std::ops::Range<usize> {
        self.num_nodes + self.physical_branch_count()..self.num_nodes + self.capacitor_rate_start()
    }

    /// Every charge that the balances leave open at `state`.
    fn open_charges(
        &mut self,
        state: &HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<OpenCharges, HbError> {
        let retained = self
            .prescribed_integrals
            .iter()
            .flatten()
            .any(|row| matches!(row, PrescribedIntegral::Retained));
        if !self.l_matrix.is_empty() || retained {
            return Ok(OpenCharges::default());
        }
        let (mut balances, mut storage) = self.linear_balances(Basis::Period)?;
        if self.has_nonlinear_devices() {
            // An integral of a rate that is known beforehand is no unknown.
            // One that the circuit drives is, however it is solved for.
            let prescribed = std::mem::take(&mut self.prescribed_integrals);
            let origin = Self::state_at_origin(&Self::lines(state));
            let spectra = self.conductance_spectra(state, self.num_harmonics, false);
            let sample = self.periodic_sample_selected(&origin, 0.0, &[], true, None, false);
            self.prescribed_integrals = prescribed;
            for (row, column, spectrum) in spectra? {
                let own = balances.entry((row, column)).or_default();
                for (harmonic, value) in spectrum.into_iter().enumerate() {
                    own.add(harmonic, value);
                }
            }
            let sample = sample.map_err(|error| HbError::InvalidCircuit(error.to_string()))?;
            let integrals = self.integral_columns();
            for (row, column, value) in sample.capacitance {
                if integrals.contains(&row) {
                    storage.add(row, column, value);
                } else if value != 0.0 {
                    *storage.sampled.entry((row, column)).or_insert(0.0) += value;
                }
            }
            let known = integrals
                .zip(&self.prescribed_integrals)
                .filter(|(_, row)| matches!(row, Some(PrescribedIntegral::Primitive(_))))
                .map(|(column, _)| column)
                .collect();
            forget_known(&known, &mut balances, &mut storage);
        }
        self.charges_left_open(balances, &storage, abort)
    }

    /// The charges that the circuit leaves open in every one of `states`,
    /// the unknowns of the solver at their times.
    pub(crate) fn open_charge_report(
        &mut self,
        states: &[(Value, Vec<Value>)],
        abort: &dyn AbortSignal,
    ) -> Result<OpenChargeReport, HbError> {
        let prescribed = std::mem::take(&mut self.prescribed_integrals);
        let read = self.sampled_balances(
            Basis::Period,
            states
                .iter()
                .map(|(time, state)| (*time, &[][..], state.as_slice())),
            abort,
        );
        self.prescribed_integrals = prescribed;
        let (balances, storage) = read?;
        let open = self.charges_left_open(balances, &storage, abort)?;
        let unstated = open
            .beyond
            .or_else(|| {
                open.held
                    .iter()
                    .find(|held| held.sampled)
                    .map(|held| held.stores)
            })
            .map(|row| self.charge_name(row));
        Ok(OpenChargeReport {
            counts: open.counts,
            names: open
                .held
                .iter()
                .map(|held| self.charge_name(held.stores))
                .collect(),
            unstated,
        })
    }

    /// What every balance reads at each of `states`, the unknowns at a time
    /// or at some phases, and stores at the first one.
    fn sampled_balances<'a>(
        &mut self,
        basis: Basis<'_>,
        states: impl ExactSizeIterator<Item = (Value, &'a [Value], &'a [Value])>,
        abort: &dyn AbortSignal,
    ) -> Result<(Balances, Storage), HbError> {
        let (mut balances, mut storage) = self.linear_balances(basis)?;
        for coefficient in balances.values_mut() {
            coefficient.spectrum = vec![coefficient.at(0); states.len()];
        }
        if self.has_nonlinear_devices() {
            let integrals = self.integral_columns();
            for (index, (time, phases, state)) in states.enumerate() {
                check_abort(abort)?;
                let sample = self
                    .periodic_sample_selected(state, time, phases, true, None, false)
                    .map_err(|error| HbError::InvalidCircuit(error.to_string()))?;
                for (row, column, value) in sample.conductance {
                    balances
                        .entry((row, column))
                        .or_default()
                        .add(index, Complex64::new(value, 0.0));
                }
                if index == 0 {
                    for (row, column, value) in sample.capacitance {
                        if integrals.contains(&row) {
                            storage.add(row, column, value);
                        } else if value != 0.0 {
                            *storage.sampled.entry((row, column)).or_insert(0.0) += value;
                        }
                    }
                }
            }
        }
        Ok((balances, storage))
    }

    fn charges_left_open(
        &self,
        physical_balances: Balances,
        storage: &Storage,
        abort: &dyn AbortSignal,
    ) -> Result<OpenCharges, HbError> {
        let n = self.circuit_unknowns();
        let auxiliary = self.num_nodes + self.physical_branch_count();
        let mut late = vec![0u8; n];
        for &(row, column) in storage.linear.keys().chain(storage.sampled.keys()) {
            let rank = match (row >= auxiliary, row == column) {
                (true, _) => 3,
                (false, true) => 2,
                (false, false) => 1,
            };
            late[row] = late[row].max(rank);
        }
        let mut balances = physical_balances.clone();
        // What nothing answers of an `idtmod` phase is for the solve of the
        // phases to hold.
        let phases: BTreeSet<usize> = self
            .wrapped_phases()
            .iter()
            .map(|phase| phase.output)
            .collect();
        let mut counts = Vec::new();
        let mut known = 0;
        // A charge that keeps its value is known at every instant, and a
        // balance that reads nothing else leaves another charge open.
        loop {
            let sums = cancelling_sums(n, &balances, &late, abort)?;
            let (mut open, mut independent) = Self::charges_of(sums, storage, &late, true);
            if balances.values().any(Coefficient::moves) {
                // A coefficient that moves cancels against no other, but it
                // does not matter where its unknown is settled anyway.
                let settled = settled_at_once(n, &balances, storage);
                let mut others = balances.clone();
                others.retain(|(_, column), _| !settled.contains(column));
                let sums = cancelling_sums(n, &others, &late, abort)?;
                let more = Self::charges_of(sums, storage, &late, false);
                if more.0.held.len() > open.held.len()
                    || more.0.beyond.is_some() && open.beyond.is_none()
                {
                    (open, independent) = more;
                }
            }
            open.held.retain(|held| !held.phases(&phases).0);
            if let Some(mixed) = open.held.iter().find(|held| held.phases(&phases).1) {
                open.beyond = Some(mixed.stores);
            }
            if counts.last().is_none_or(|&count| count < open.held.len()) && !open.held.is_empty() {
                counts.push(open.held.len());
            }
            independent.retain(|(_, _, constant)| *constant);
            if independent.len() <= known {
                open.counts = counts;
                name_unsettled(&mut open.held, &physical_balances, storage, &late, abort)?;
                return Ok(open);
            }
            known = independent.len();
            balances = physical_balances.clone();
            for (pivot, charge, _) in &independent {
                let readers: Vec<_> = balances
                    .keys()
                    .filter(|entry| entry.1 == *pivot)
                    .copied()
                    .collect();
                for reader in readers {
                    let Some(read) = balances.remove(&reader) else {
                        continue;
                    };
                    for &(column, weight) in charge.iter().filter(|term| term.0 != *pivot) {
                        let entry = balances.entry((reader.0, column)).or_default();
                        for harmonic in 0..read.spectrum.len() {
                            entry.add(harmonic, -weight * read.at(harmonic));
                        }
                    }
                }
            }
        }
    }

    /// The charge of each sum of balances that has one of its own.
    fn charges_of(
        sums: Vec<(usize, WeightedBalances)>,
        storage: &Storage,
        late: &[u8],
        exact: bool,
    ) -> (OpenCharges, Vec<Independent>) {
        let mut open = OpenCharges::default();
        let mut independent: Vec<Independent> = Vec::new();
        for (row, sum) in sums {
            if let Some(&(row, _)) = sum.iter().find(|term| storage.beyond.contains(&term.0)) {
                open.beyond = Some(row);
                continue;
            }
            let mut linear: BTreeMap<usize, (Vec<Complex64>, Value)> = BTreeMap::new();
            let mut sampled = false;
            let mut totals: BTreeMap<usize, (Value, Value)> = BTreeMap::new();
            for &(balance, weight) in &sum {
                for (column, spectrum) in Storage::row(&storage.linear, balance) {
                    let (total, size) = linear.entry(column).or_default();
                    if total.len() == 1 && spectrum.len() > 1 {
                        *total = vec![total[0]; spectrum.len()];
                    } else if total.is_empty() {
                        total.resize(spectrum.len(), Complex64::ZERO);
                    }
                    for (harmonic, value) in total.iter_mut().enumerate() {
                        let term = weight * spectrum[harmonic.min(spectrum.len() - 1)];
                        *value += term;
                        *size = size.max(term.norm());
                    }
                    let (total, size) = totals.entry(column).or_default();
                    *total += weight * spectrum[0].re;
                    *size = size.max((weight * spectrum[0].re).abs());
                }
                for (column, value) in Storage::row(&storage.sampled, balance) {
                    sampled = true;
                    let (total, size) = totals.entry(column).or_default();
                    *total += weight * value;
                    *size = size.max((weight * value).abs());
                }
            }
            // A sum without a charge of its own is a loop of sources or
            // says what another one says: nothing here settles it.
            for (pivot, other, _) in &independent {
                let value = totals.get(pivot).map_or(0.0, |term| term.0);
                if value != 0.0 {
                    for &(column, weight) in other {
                        let (total, size) = totals.entry(column).or_default();
                        *total -= value * weight;
                        *size = size.max((value * weight).abs());
                    }
                    totals.remove(pivot);
                }
            }
            totals.retain(|_, (total, size)| total.abs() > ROUNDING * *size);
            let Some((&pivot, &(divisor, _))) = totals
                .iter()
                .max_by(|a, b| a.1.0.abs().total_cmp(&b.1.0.abs()))
            else {
                continue;
            };
            let constant = !sampled && linear.values().all(|(value, _)| value.len() == 1);
            independent.push((
                pivot,
                totals
                    .iter()
                    .map(|(&column, &(value, _))| (column, value / divisor))
                    .collect(),
                constant,
            ));
            let stores = sum
                .iter()
                .map(|term| term.0)
                .max_by_key(|&balance| (late[balance], balance == row))
                .unwrap_or(row);
            open.held.push(HeldCharge {
                row,
                stores,
                balances: sum,
                linear: linear
                    .into_iter()
                    .filter(|(_, (value, size))| {
                        value.iter().any(|term| term.norm() > ROUNDING * size)
                    })
                    .map(|(column, (value, _))| (column, value))
                    .collect(),
                sampled,
                exact,
                start: 0.0,
            });
        }
        (open, independent)
    }

    /// Give each charge the value it starts from.
    fn give_starts(&mut self, charges: &mut [HeldCharge]) -> Result<(), HbError> {
        let physical = self.num_nodes + self.physical_branch_count();
        let integrals = self.integral_columns();
        let needed = charges.iter().find(|held| {
            held.sampled
                || held
                    .linear
                    .iter()
                    .any(|(column, _)| !integrals.contains(column))
        });
        let Some(needed) = needed else {
            return Ok(());
        };
        let Some(start) = self.start_solution.clone() else {
            self.start_is_missing = true;
            return Err(HbError::InvalidCircuit(format!(
                "nothing in the circuit settles {}, and there is no operating point to take its \
                 value from",
                self.charge_name(needed.stores)
            )));
        };
        let mut origin: Vec<Value> = start
            .iter()
            .copied()
            .chain(std::iter::repeat(0.0))
            .take(self.circuit_unknowns())
            .collect();
        let read: Vec<Value> = origin
            .iter()
            .map(|value| if value.is_finite() { *value } else { 0.0 })
            .collect();
        let operators: Vec<usize> = self
            .exact_periodic_networks
            .iter()
            .filter_map(|network| match network {
                ExactPeriodicNetwork::StatefulOperator { output, .. } => Some(*output),
                _ => None,
            })
            .collect();
        for value in origin
            .iter_mut()
            .enumerate()
            .filter(|(column, _)| *column >= physical && !integrals.contains(column))
            .map(|(_, value)| value)
        {
            *value = Value::NAN;
        }
        if charges
            .iter()
            .flat_map(|held| &held.linear)
            .any(|(column, _)| operators.contains(column))
        {
            // At the operating point each `idt` states its initial condition.
            self.set_operating_point_integrals(true);
            let sample = self.sample_at_origin(&read, false);
            self.set_operating_point_integrals(false);
            let sample = sample?;
            for &output in &operators {
                origin[output] = sample
                    .current
                    .iter()
                    .filter(|(row, _)| *row == output)
                    .map(|(_, value)| value)
                    .sum();
            }
        }
        for held in charges {
            let (value, _) = self.charge_at(held, &origin, &read)?;
            if !value.is_finite() {
                return Err(HbError::InvalidCircuit(format!(
                    "nothing in the circuit settles {}, and its value at the start of a \
                     transient is not known",
                    self.charge_name(held.stores)
                )));
            }
            held.start = value;
        }
        Ok(())
    }

    /// The charge in a state that stands still, and the size of its terms.
    fn charge_at(
        &mut self,
        held: &HeldCharge,
        unknowns: &[Value],
        read: &[Value],
    ) -> Result<(Value, Value), HbError> {
        let mut value = 0.0;
        let mut size = 0.0;
        for (column, coefficient) in &held.linear {
            let term = coefficient[0].re * unknowns[*column];
            value += term;
            size += term.abs();
        }
        if held.sampled {
            for term in self.device_charge(held, read)? {
                value += term;
                size += term.abs();
            }
        }
        Ok((value, size))
    }

    /// The devices at `unknowns` where a transient starts.
    fn sample_at_origin(
        &mut self,
        unknowns: &[Value],
        jacobian: bool,
    ) -> Result<crate::analysis::quasi_periodic::solve::Sample, HbError> {
        let phases = vec![0.0; self.behavioral_phase_dimensions];
        self.periodic_sample_selected(unknowns, 0.0, &phases, jacobian, None, false)
            .map_err(|error| HbError::InvalidCircuit(error.to_string()))
    }

    fn device_charge(
        &mut self,
        held: &HeldCharge,
        unknowns: &[Value],
    ) -> Result<Vec<Value>, HbError> {
        let integrals = self.integral_columns();
        let sample = self.sample_at_origin(unknowns, false)?;
        // The sample delivers charge, so it has the sign of what leaves.
        Ok(sample
            .charge
            .into_iter()
            .filter(|(row, _)| !integrals.contains(row))
            .filter_map(|(row, charge)| {
                let place = held
                    .balances
                    .binary_search_by_key(&row, |term| term.0)
                    .ok()?;
                Some(-held.balances[place].1 * charge)
            })
            .collect())
    }

    /// The charge where a transient of an orbit starts, and the size of its
    /// terms.
    fn charge_at_origin(
        &mut self,
        held: &HeldCharge,
        lines: &Lines<'_>,
    ) -> Result<(Value, Value), HbError> {
        let mut value = 0.0;
        let mut size = 0.0;
        for (column, coefficient) in &held.linear {
            for (harmonic, line) in lines[*column].iter().enumerate() {
                let peak = if harmonic == 0 { 1.0 } else { 2.0 };
                let term = peak * coefficient[harmonic.min(coefficient.len() - 1)] * line;
                value += term.re;
                size += term.norm();
            }
        }
        if held.sampled {
            let origin = Self::state_at_origin(lines);
            for term in self.device_charge(held, &origin)? {
                value += term;
                size += term.abs();
            }
        }
        Ok((value, size))
    }

    /// Put each held charge beside the balance that leaves it open.
    pub(super) fn add_held_charge_residual(
        &mut self,
        state: &mut HbSolverState,
        source_scale: Value,
    ) -> Result<(), HbError> {
        if self.held_charges.is_empty() {
            return Ok(());
        }
        for (row, away, size) in self.held_charge_terms(&Self::lines(state), source_scale)? {
            let (residual, scale) = if row < self.num_nodes {
                (
                    &mut state.residual[row][0],
                    &mut state.residual_scale[row][0],
                )
            } else {
                let branch = row - self.num_nodes;
                (
                    &mut state.mna_branch_residual[branch][0],
                    &mut state.mna_branch_residual_scale[branch][0],
                )
            };
            *residual += away;
            *scale += size;
        }
        state.compute_residual_norm();
        Ok(())
    }

    /// How far each held charge is from the value it starts from, and the size
    /// of its terms, both as what the balance that it stands beside sums.
    fn held_charge_terms(
        &mut self,
        lines: &Lines<'_>,
        source_scale: Value,
    ) -> Result<Vec<(usize, Value, Value)>, HbError> {
        let held = std::mem::take(&mut self.held_charges);
        let rate = 2.0 * PI * self.config.fundamental_freq;
        let terms = held
            .iter()
            .map(|held| {
                let (value, size) = self.charge_at_origin(held, lines)?;
                let start = source_scale * held.start;
                Ok((
                    held.row,
                    rate * (start - value),
                    rate * (start.abs() + size),
                ))
            })
            .collect();
        self.held_charges = held;
        terms
    }

    /// The held charges' entries in the Jacobian: the balance, the unknown,
    /// its harmonic and the coefficient of that phasor's real part.
    pub(super) fn held_charge_entries(
        &mut self,
        state: &HbSolverState,
    ) -> Result<Vec<(usize, usize, usize, Complex64)>, HbError> {
        let held = std::mem::take(&mut self.held_charges);
        let entries = self.entries_of(&held, &Self::lines(state));
        self.held_charges = held;
        entries
    }

    fn entries_of(
        &mut self,
        charges: &[HeldCharge],
        lines: &Lines<'_>,
    ) -> Result<Vec<(usize, usize, usize, Complex64)>, HbError> {
        let rate = 2.0 * PI * self.config.fundamental_freq;
        let count = lines.first().map_or(0, |spectrum| spectrum.len());
        let mut entries = Vec::new();
        for held in charges {
            let mut add = |column: usize, coefficient: &[Complex64]| {
                for harmonic in 0..count {
                    let peak = if harmonic == 0 { 1.0 } else { 2.0 };
                    let value = coefficient[harmonic.min(coefficient.len() - 1)];
                    if value != Complex64::ZERO {
                        entries.push((held.row, column, harmonic, -rate * peak * value));
                    }
                }
            };
            for (column, coefficient) in &held.linear {
                add(*column, coefficient);
            }
            if held.sampled {
                let integrals = self.integral_columns();
                let sample = self.sample_at_origin(&Self::state_at_origin(lines), true)?;
                let mut totals: BTreeMap<usize, Value> = BTreeMap::new();
                for (row, column, value) in sample.capacitance {
                    if !integrals.contains(&row)
                        && let Ok(place) = held.balances.binary_search_by_key(&row, |term| term.0)
                    {
                        *totals.entry(column).or_insert(0.0) += held.balances[place].1 * value;
                    }
                }
                for (column, value) in totals {
                    add(column, &[Complex64::new(value, 0.0)]);
                }
            }
        }
        Ok(entries)
    }

    /// Hold each charge that `state` leaves open.
    pub(super) fn hold_open_charges(
        &mut self,
        state: &HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<Opening, HbError> {
        let open = self.open_charges(state, abort)?;
        let unsettled = open.beyond.is_some();
        let primitives = self.hold(open.held)?;
        Ok(Opening {
            unsettled,
            primitives,
        })
    }

    /// Let go of every charge that `opening` held.
    pub(super) fn release_held_charges(&mut self, opening: &mut Opening) {
        self.held_charges.clear();
        for (index, primitive) in opening.primitives.drain(..) {
            self.prescribed_integrals[index] = Some(primitive);
        }
        opening.unsettled = true;
    }

    fn hold(
        &mut self,
        mut charges: Vec<HeldCharge>,
    ) -> Result<Vec<(usize, PrescribedIntegral)>, HbError> {
        self.give_starts(&mut charges)?;
        // A primitive that starts at zero where the orbit does is such a
        // charge already.
        let integrals = self.integral_columns();
        let prescribed = |solver: &Self, column: usize| {
            integrals.contains(&column) && solver.is_prescribed(column - integrals.start)
        };
        charges.retain(|held| {
            !held
                .linear
                .iter()
                .all(|(column, _)| prescribed(self, *column))
                || held.sampled
        });
        let mut primitives = Vec::new();
        for &(row, _) in charges.iter().flat_map(|held| &held.balances) {
            if integrals.contains(&row) {
                let index = row - integrals.start;
                if let Some(primitives) = &mut self.quasi_prescribed_integrals {
                    primitives.solve_for(index);
                } else if let Some(primitive) = self
                    .prescribed_integrals
                    .get_mut(index)
                    .and_then(Option::take)
                {
                    primitives.push((index, primitive));
                }
            }
        }
        self.held_charges = charges;
        Ok(primitives)
    }

    /// Whether the rate of an integral is known before the solve.
    fn is_prescribed(&self, index: usize) -> bool {
        match &self.quasi_prescribed_integrals {
            Some(primitives) => primitives.known_input(index),
            None => matches!(self.prescribed_integrals.get(index), Some(Some(_))),
        }
    }

    /// Whether the charges held for the solution `state` are those it leaves
    /// open, and nothing makes them grow. The others are held in their place
    /// and the answer is no.
    pub(super) fn held_charges_fit(
        &mut self,
        state: &mut HbSolverState,
        pass: usize,
        abort: &dyn AbortSignal,
    ) -> Result<bool, HbError> {
        let open = self.open_charges(state, abort)?;
        if let Some(row) = open.beyond {
            return Err(self.unsettled_refusal(row));
        }
        if self.hold_again(open.held, pass)? {
            self.refuse_growing_charges(state)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Hold `charges`, and tell whether they are the ones held before.
    fn hold_again(&mut self, charges: Vec<HeldCharge>, pass: usize) -> Result<bool, HbError> {
        let before = std::mem::take(&mut self.held_charges);
        self.hold(charges)?;
        let same = before.len() == self.held_charges.len()
            && before
                .iter()
                .zip(&self.held_charges)
                .all(|(a, b)| a.replaces(b));
        if !same && pass >= MAX_PASSES {
            let row = before
                .iter()
                .chain(&self.held_charges)
                .map(|held| held.stores)
                .next()
                .unwrap_or(0);
            return Err(HbError::InvalidCircuit(format!(
                "the circuit settles {} over a part of its orbit only, so nothing tells what \
                 value it takes. Run a transient until it repeats instead.",
                self.charge_name(row)
            )));
        }
        Ok(same)
    }

    /// Refuse a charge that the sources fill or drain in every period.
    fn refuse_growing_charges(&mut self, state: &mut HbSolverState) -> Result<(), HbError> {
        if self.held_charges.is_empty() {
            return Ok(());
        }
        let growth = self.growing(state)?;
        self.compute_full_residual_with_gmin(state, 0.0, 1.0)?;
        match growth {
            Some((row, _)) => Err(self.growth_refusal(row)),
            None => Ok(()),
        }
    }

    /// The held charge that grows at `state`, and what feeds it. The residual of
    /// `state` is left without the values the charges are held at.
    fn growing(&mut self, state: &mut HbSolverState) -> Result<Option<(usize, Value)>, HbError> {
        let held = std::mem::take(&mut self.held_charges);
        let balance = self.compute_full_residual_with_gmin(state, 0.0, 1.0);
        let growing = held.iter().find_map(|held| {
            let balance = |row: usize| {
                let (residual, scale) = if row < self.num_nodes {
                    (&state.residual[row], &state.residual_scale[row])
                } else {
                    let branch = row - self.num_nodes;
                    (
                        &state.mna_branch_residual[branch],
                        &state.mna_branch_residual_scale[branch],
                    )
                };
                (residual[0].re, scale.iter().sum())
            };
            held.growth(balance, self.config.tolerance, self.fft.size())
        });
        self.held_charges = held;
        balance?;
        Ok(growing)
    }

    /// Why the circuit has no steady state, if a charge grows whatever the
    /// state is. This holds though no state was found.
    pub(crate) fn growing_charge(&mut self, abort: &dyn AbortSignal) -> Option<HbError> {
        // Other integrals can read one that is known beforehand, and the
        // states below do not have its values.
        if self
            .prescribed_integrals
            .iter()
            .flatten()
            .any(|row| matches!(row, PrescribedIntegral::Primitive(_)))
        {
            return None;
        }
        // A square is flat at zero, and a clamp to one side of it: only what
        // grows alike at both of these states depends on neither.
        let (row, first) = self.growth_at(0.37, abort)?;
        let (other, second) = self.growth_at(-0.53, abort)?;
        (row == other && (first - second).abs() <= 1e-9 * first.abs())
            .then(|| self.growth_refusal(row))
    }

    /// The charge that grows, and what feeds it, where the unknowns stand near
    /// `level`, each at a value of its own.
    fn growth_at(&mut self, level: Value, abort: &dyn AbortSignal) -> Option<(usize, Value)> {
        let mut state = HbSolverState::new(self.num_nodes, self.num_harmonics);
        state
            .try_prepare_mna_branches(self.exact_mna_branches().len(), self.num_harmonics)
            .ok()?;
        let unknowns = state.x.iter_mut().chain(&mut state.mna_branch_currents);
        for (index, spectrum) in unknowns.enumerate() {
            let own = (index as Value * std::f64::consts::E).fract();
            spectrum[0].re = level * (1.0 + 0.25 * own);
        }
        let mut open = self.open_charges(&state, abort).ok()?;
        open.held.retain(|held| held.exact);
        let prescribed = std::mem::take(&mut self.prescribed_integrals);
        let held = std::mem::replace(&mut self.held_charges, open.held);
        self.prescribed_integrals = prescribed.iter().map(|_| None).collect();
        let growing = self.growing(&mut state);
        self.prescribed_integrals = prescribed;
        self.held_charges = held;
        growing.ok()?
    }

    fn growth_refusal(&self, row: usize) -> HbError {
        HbError::InvalidCircuit(format!(
            "{} does not repeat: every period of the {} fundamental changes it by the same \
             amount, and nothing in the circuit brings it back. Take the mean out of what feeds \
             it, or give it a DC path.",
            self.charge_name(row),
            crate::analysis::whole_turns::hertz(self.config.fundamental_freq),
        ))
    }

    /// The charge of a balance, as the author of the circuit knows it.
    pub(super) fn charge_name(&self, row: usize) -> String {
        if row < self.num_nodes {
            let node = self.node_names.get(row).map_or("", String::as_str);
            return match node.split_once(".__") {
                Some((element, _)) => format!("the integral in '{element}'"),
                None => format!("the charge on node '{node}'"),
            };
        }
        let branch = row - self.num_nodes;
        let integral = row.checked_sub(self.integral_columns().start);
        if let Some(source) =
            integral.and_then(|index| self.behavioral_sources.integral_sources().nth(index))
        {
            return format!("an integral in behavioral source '{source}'");
        }
        let name = self
            .exact_mna_branch_names()
            .get(branch)
            .map_or("", String::as_str);
        // A module's operators follow its instance after a colon.
        if let Some((element, _)) = name.split_once(".__").or_else(|| name.split_once(':')) {
            format!("the integral in '{element}'")
        } else if branch < self.physical_branch_count() {
            format!("the flux of '{name}'")
        } else {
            format!("the integral '{name}'")
        }
    }

    /// Hold the charges that a circuit without nonlinear devices leaves open.
    pub(super) fn hold_linear_charges(&mut self) -> Result<(), HbError> {
        self.held_charges.clear();
        if self.exact_mna_branches().is_empty() && self.num_branches != 0
            || !self.l_matrix.is_empty()
        {
            return Ok(());
        }
        let (balances, storage) = self.linear_balances(Basis::Period)?;
        let open = self.charges_left_open(balances, &storage, &crate::abort_signal::NoAbort)?;
        if let Some(row) = open.beyond {
            return Err(self.unsettled_refusal(row));
        }
        self.hold(open.held).map(drop)
    }

    /// Put each held charge into the DC equations of a circuit without
    /// nonlinear devices, once its harmonics are solved.
    pub(super) fn stamp_held_charges(
        &self,
        voltages: &[Vec<Complex64>],
        currents: &[Vec<Complex64>],
        matrix: &mut [Vec<Complex64>],
        rhs: &mut [Complex64],
    ) -> Result<(), HbError> {
        let rate = 2.0 * PI * self.config.fundamental_freq;
        for held in &self.held_charges {
            let (mean, size) = held.balances.iter().fold((0.0, 0.0), |(mean, size), term| {
                let given = term.1 * rhs[term.0].re;
                (mean + given, size + given.abs())
            });
            if grows(mean, size, self.fft.size()) {
                return Err(self.growth_refusal(held.stores));
            }
        }
        for held in &self.held_charges {
            let mut others = 0.0;
            for (column, coefficient) in &held.linear {
                matrix[held.row][*column] += rate * coefficient[0];
                let spectrum = if *column < self.num_nodes {
                    &voltages[*column]
                } else {
                    &currents[*column - self.num_nodes]
                };
                for (harmonic, line) in spectrum.iter().enumerate().skip(1) {
                    others += 2.0 * (coefficient[harmonic.min(coefficient.len() - 1)] * line).re;
                }
            }
            rhs[held.row] += rate * (held.start - others);
        }
        Ok(())
    }

    fn unsettled_refusal(&self, row: usize) -> HbError {
        HbError::InvalidCircuit(format!(
            "nothing in the circuit settles {}, and nothing tells what value it keeps. Give it a \
             DC path, for example a large resistor to ground.",
            self.charge_name(row)
        ))
    }
}
