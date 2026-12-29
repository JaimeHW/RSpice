//! Where each saved value of a transient's rows comes from, worked out once for a run.
//!
//! A row is written at every accepted point, so on a small circuit what it takes to find a value
//! costs as much as solving for it. Most of a row is a copy: a saved voltage or branch current is
//! an entry of the solution, a capacitor's current an entry of its history. Those are copied a
//! stretch of neighbours at a time, a resistor's current is one product, and only what is left is
//! looked up by its kind at each point.

use super::result_rows::TransientRowLayout;
use super::{
    DerivedTransientBranchCurrent, DerivedTransientBranchCurrentKind, DiodeTransientHistory,
};
use crate::circuit::{CircuitData, SourceTimeSide};
use crate::{Engine, SimulationError, Value};

/// Neighbouring slots that take neighbouring values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stretch {
    slot: usize,
    from: usize,
    len: usize,
}

/// The slots of a row that are copied from one array.
#[derive(Debug, Default)]
struct Copied {
    /// `(slot, from)` of each value with no neighbour beside it, which is cheaper to move by
    /// itself.
    single: Vec<(usize, usize)>,
    stretches: Vec<Stretch>,
}

impl Copied {
    /// The slots that each take the value at `from`, as `(slot, from)` in slot order.
    fn new(slots: &[(usize, usize)]) -> Self {
        let mut copied = Self::default();
        for neighbours in slots.chunk_by(|a, b| (a.0 + 1, a.1 + 1) == *b) {
            match *neighbours {
                [lone] => copied.single.push(lone),
                _ => copied.stretches.push(Stretch {
                    slot: neighbours[0].0,
                    from: neighbours[0].1,
                    len: neighbours.len(),
                }),
            }
        }
        copied
    }

    #[inline]
    fn copy(&self, values: &[Value], row: &mut [Value]) {
        for &(slot, from) in &self.single {
            row[slot] = values[from];
        }
        for &Stretch { slot, from, len } in &self.stretches {
            row[slot..slot + len].copy_from_slice(&values[from..from + len]);
        }
    }
}

/// The current of a resistor whose conductance is its own at every point.
#[derive(Debug)]
struct ResistorSlot {
    slot: usize,
    index: usize,
    positive: usize,
    negative: usize,
}

/// A current looked up by its kind at each point.
#[derive(Debug, Clone, Copy)]
enum Current {
    /// A solved branch whose lead also carries what flows in the passives beside it.
    SharedLead {
        branch: usize,
        entry: usize,
    },
    /// A voltage-controlled current source, by its index.
    Vccs(usize),
    Derived(DerivedTransientBranchCurrent),
}

/// The source of every saved voltage and current, and of the step a sink's row carries.
#[derive(Debug)]
pub(super) struct RowSources {
    solution: Copied,
    capacitor_currents: Copied,
    resistors: Vec<ResistorSlot>,
    rest: Vec<(usize, Current)>,
    step: Option<usize>,
}

/// The point a row is written at.
#[derive(Clone, Copy)]
pub(super) struct RowPoint<'a> {
    pub(super) solution: &'a [Value],
    pub(super) time: Value,
    pub(super) source_side: SourceTimeSide,
    pub(super) step_size: Value,
    pub(super) diode_history: &'a DiodeTransientHistory,
}

impl RowSources {
    /// The sources of a row laid out as `layout`, whose branches past the solved ones are
    /// `derived`, at points whose solution has `entries` values.
    pub(super) fn new(
        layout: &TransientRowLayout,
        circuit: &CircuitData,
        derived: &[DerivedTransientBranchCurrent],
        entries: usize,
    ) -> Result<Self, SimulationError> {
        use DerivedTransientBranchCurrentKind as Kind;
        let mut solved: Vec<(usize, usize)> =
            layout.voltage_nodes().iter().copied().enumerate().collect();
        let mut capacitor_currents = Vec::new();
        let mut resistors = Vec::new();
        let mut rest = Vec::new();
        let first_current = solved.len();
        for (offset, &branch) in layout.current_branches().iter().enumerate() {
            let slot = first_current + offset;
            let Some(ordinal) = branch.checked_sub(circuit.num_branches()) else {
                let entry = circuit.num_nodes() + branch;
                if circuit.branch_shares_its_lead(branch) {
                    rest.push((slot, Current::SharedLead { branch, entry }));
                } else {
                    solved.push((slot, entry));
                }
                continue;
            };
            let current = *derived.get(ordinal).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "transient branch trace {branch} has no derived current"
                ))
            })?;
            let index = current.index;
            match current.kind {
                Kind::LinearCapacitor if !circuit.capacitor_shares_its_lead(index) => {
                    capacitor_currents.push((slot, index));
                }
                // One that heats itself reports a conductance of its thermal state's.
                Kind::LinearResistor
                    if circuit
                        .resistors
                        .thermal
                        .get(index)
                        .is_none_or(Option::is_none) =>
                {
                    let stamp = circuit.resistors.stamps[index];
                    resistors.push(ResistorSlot {
                        slot,
                        index,
                        positive: stamp.pp.row,
                        negative: stamp.nn.row,
                    });
                }
                Kind::VoltageControlledCurrentSource => rest.push((slot, Current::Vccs(index))),
                _ => rest.push((slot, Current::Derived(current))),
            }
        }
        // A value the solution has no entry for is the zero its slot starts at.
        solved.retain(|&(_, entry)| entry < entries);
        Ok(Self {
            solution: Copied::new(&solved),
            capacitor_currents: Copied::new(&capacitor_currents),
            resistors,
            rest,
            step: layout.step_slot(),
        })
    }

    /// Fill `row` with its values at `point`, where `circuit` has accepted its step.
    #[inline]
    pub(super) fn fill(
        &self,
        circuit: &mut CircuitData,
        point: RowPoint<'_>,
        row: &mut [Value],
    ) -> Result<(), SimulationError> {
        let solution = point.solution;
        self.solution.copy(solution, row);
        self.capacitor_currents
            .copy(&circuit.capacitors.i_prev, row);
        for resistor in &self.resistors {
            row[resistor.slot] = Engine::two_terminal_conductance_current(
                solution,
                resistor.positive,
                resistor.negative,
                circuit.resistors.conductances[resistor.index],
            );
        }
        if let Some(slot) = self.step {
            row[slot] = point.step_size;
        }
        for &(slot, current) in &self.rest {
            row[slot] = match current {
                Current::SharedLead { branch, entry } => {
                    let solved = solution.get(entry).copied().unwrap_or(0.0);
                    circuit.transient_lead_current(branch, solution, solved)
                }
                Current::Vccs(index) => Engine::vccs_output_current(circuit, solution, index)?,
                Current::Derived(current) => Engine::derived_transient_branch_current(
                    circuit,
                    solution,
                    (point.time, point.source_side),
                    Some(point.diode_history),
                    current,
                )?,
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_are_copied_together_and_a_lone_value_by_itself() {
        let copied = Copied::new(&[(0, 2), (1, 3), (2, 5), (4, 6), (5, 7), (6, 8)]);
        assert_eq!(copied.single, [(2, 5)]);
        let stretch = |slot, from, len| Stretch { slot, from, len };
        assert_eq!(copied.stretches, [stretch(0, 2, 2), stretch(4, 6, 3)]);

        let values: Vec<Value> = (0..9).map(f64::from).collect();
        let mut row = [-1.0; 7];
        copied.copy(&values, &mut row);
        assert_eq!(row, [2.0, 3.0, 5.0, -1.0, 6.0, 7.0, 8.0]);
    }

    /// Every kind of value a row holds is what its branch reports of itself: a solved entry, a
    /// capacitor's current, a resistor's with and without a temperature of its own, the lead of
    /// a part made of several, and the kinds that are looked up.
    #[test]
    fn a_row_holds_what_each_of_its_branches_reports() {
        let netlist = crate::Netlist::parse(
            "sources of a row\n\
             V1 a 0 1\n\
             R1 a b 1k\n\
             R2 0 b 3k\n\
             RT b c RMOD L=0.1 A=1e-6\n\
             C1 b c 1n\n\
             C2 c 0 2n Rpar=5k\n\
             L1 c d 1m Rser=1 Rpar=7k\n\
             L2 d 0 1m\n\
             I1 0 d 2m\n\
             G1 d 0 b c 1.3m\n\
             F1 d 0 V1 0.7\n\
             D1 c 0 DMOD\n\
             B1 d 0 I=1m*V(b)\n\
             .model RMOD R (LEVEL=2 RESISTIVITY=1e-3 HEATCAPACITY=1)\n\
             .model DMOD D\n\
             .end\n",
        )
        .unwrap();
        let mut circuit = Engine::default().build_circuit(&netlist).unwrap();
        assert!(circuit.resistors.thermal.iter().any(Option::is_some));
        for (index, current) in circuit.capacitors.i_prev.iter_mut().enumerate() {
            *current = 1e-6 / (index as Value + 3.0);
        }
        let solution: Vec<Value> = (0..circuit.matrix_size())
            .map(|entry| (entry as Value * 0.7).sin() / 3.0)
            .collect();
        let names = circuit.branch_names_sorted();
        let derived = Engine::derived_transient_branch_currents(
            &netlist,
            &circuit,
            &names,
            &Default::default(),
        );
        let (nodes, solved) = (circuit.num_nodes(), circuit.num_branches());
        let branches = solved + derived.len();
        assert!((0..solved).any(|branch| circuit.branch_shares_its_lead(branch)));
        assert!((0..2).any(|index| circuit.capacitor_shares_its_lead(index)));
        let diode_history = DiodeTransientHistory {
            cqd_prev: vec![2e-9; circuit.diodes.devices.len()],
            ..Default::default()
        };
        let point = RowPoint {
            solution: &solution,
            time: 0.0,
            source_side: SourceTimeSide::Published,
            step_size: 1e-9,
            diode_history: &diode_history,
        };
        let mut expected = solution[..nodes].to_vec();
        for branch in 0..branches {
            expected.push(match branch.checked_sub(solved) {
                None => circuit.transient_lead_current(branch, &solution, solution[nodes + branch]),
                Some(ordinal) => Engine::derived_transient_branch_current(
                    &mut circuit,
                    &solution,
                    (point.time, point.source_side),
                    Some(&diode_history),
                    derived[ordinal],
                )
                .unwrap(),
            });
        }

        // Every value, and then every other one, which leaves few of them neighbours.
        for every in [1, 2] {
            let saved = |count: usize| -> Vec<bool> {
                (0..count).map(|index| index % every == 0).collect()
            };
            let (voltages, currents) = (saved(nodes), saved(branches));
            let layout = TransientRowLayout::new(&voltages, &currents, nodes, branches)
                .with_step_and_stores(Vec::new());
            let sources = RowSources::new(&layout, &circuit, &derived, solution.len()).unwrap();
            let mut row = vec![0.0; layout.width()];
            sources.fill(&mut circuit, point, &mut row).unwrap();
            let kept: Vec<u64> = (voltages.iter().chain(&currents))
                .zip(&expected)
                .filter_map(|(&saved, value)| saved.then_some(value))
                .chain(&[point.step_size])
                .map(|value| value.to_bits())
                .collect();
            let row: Vec<u64> = row.iter().map(|value| value.to_bits()).collect();
            assert_eq!(row, kept, "every {every}");
        }
    }
}
