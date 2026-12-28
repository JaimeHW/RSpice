//! Public currents of composite passive devices. The solved branch remains
//! the physical winding (or plate) current for flux, energy, IC and coupling.

use super::CircuitData;
use crate::netlist::{Element, ElementProvenance, GeneratedPassiveHelperRole as Role};
use crate::{Complex64, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, Default)]
struct Lead {
    resistance: Option<usize>,
    resistor_branch: Option<usize>,
    capacitance: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct PassiveLeads {
    branches: BTreeMap<usize, Lead>,
    capacitors: BTreeMap<usize, Lead>,
    resistor_meters: HashMap<String, usize>,
}

impl CircuitData {
    /// Resolve helper ownership once from the flattened provenance rather
    /// than parsing private suffixes or looking up names at every sample.
    pub(crate) fn bind_passive_leads(&mut self, elements: &[Element]) {
        let mut owners = HashMap::<&str, Lead>::new();
        let mut helpers = HashMap::new();
        for element in elements {
            if let ElementProvenance::GeneratedPassiveHelper { owner, role } = &element.provenance {
                owners.entry(owner).or_default();
                if matches!(role, Role::ParallelResistance | Role::ParallelCapacitance) {
                    helpers.insert(element.name.as_str(), owner.as_str());
                }
            }
        }
        for (i, name) in self.resistors.names.iter().enumerate() {
            if let Some(&owner) = helpers.get(name.as_str()) {
                owners.get_mut(owner).unwrap().resistance = Some(i);
            }
        }
        for (i, name) in self.resistor_branches.names.iter().enumerate() {
            if let Some(&owner) = helpers.get(name.as_str()) {
                owners.get_mut(owner).unwrap().resistor_branch =
                    Some(self.resistor_branches.branch_indices[i] - 1);
            }
        }
        for (i, name) in self.capacitors.names.iter().enumerate() {
            if let Some(&owner) = helpers.get(name.as_str()) {
                owners.get_mut(owner).unwrap().capacitance = Some(i);
            }
        }
        let mut leads = PassiveLeads::default();
        for (i, name) in self.inductors.names.iter().enumerate() {
            if let Some(&lead) = owners.get(name.as_str())
                && (lead.resistance.is_some()
                    || lead.resistor_branch.is_some()
                    || lead.capacitance.is_some())
                && self.get_branch_by_name(name) == Some(self.inductors.branch_indices[i])
            {
                leads
                    .branches
                    .insert(self.inductors.branch_indices[i] - 1, lead);
            }
        }
        for (i, name) in self.capacitors.names.iter().enumerate() {
            if let Some(&lead) = owners.get(name.as_str())
                && self.get_branch_by_name(name) == self.capacitors.ic_branch_indices[i]
            {
                if let Some(ordinal) = self.capacitors.ic_branch_indices[i] {
                    leads.branches.insert(ordinal - 1, lead);
                } else {
                    leads.capacitors.insert(i, lead);
                }
            }
        }
        // A shunted R has an external meter in the native dialect. Its
        // internal branch keeps the authored device name in storage, so
        // model, noise and dissipation still describe the intrinsic part.
        for (index, name) in self.resistor_branches.names.iter().enumerate() {
            if owners.contains_key(name.as_str())
                && let Some(ordinal) = self.get_branch_by_name(name)
                && ordinal != self.resistor_branches.branch_indices[index]
            {
                leads.resistor_meters.insert(name.clone(), ordinal - 1);
            }
        }
        // A solution-dependent resistor installs a behavioral current
        // source, so its accepted DC current needs the same projection.
        let behavioral = self
            .behavioral_sources
            .current_sources
            .iter()
            .filter(|source| source.has_two_terminal_observables())
            .map(|source| &source.name);
        for name in self.resistors.names.iter().chain(behavioral) {
            if owners.contains_key(name.as_str())
                && let Some(ordinal) = self.get_branch_by_name(name)
            {
                leads.resistor_meters.insert(name.clone(), ordinal - 1);
            }
        }
        if !leads.branches.is_empty()
            || !leads.capacitors.is_empty()
            || !leads.resistor_meters.is_empty()
        {
            self.passive_leads = Some(Box::new(leads));
        }
    }

    pub(crate) fn dc_resistor_lead_current(
        &self,
        name: &str,
        solution: &[Value],
        intrinsic: Value,
    ) -> Value {
        self.passive_leads
            .as_ref()
            .and_then(|leads| leads.resistor_meters.get(name))
            .map_or(intrinsic, |&index| solution[self.num_nodes() + index])
    }

    pub(crate) fn append_passive_names(&self, names: &mut Vec<String>) {
        if let Some(leads) = &self.passive_leads {
            names.extend(
                leads
                    .capacitors
                    .keys()
                    .map(|&i| self.capacitors.names[i].clone()),
            );
        }
    }

    /// Does the reported current combine several solution entries rather
    /// than exposing one solved branch (possibly a series meter)?
    pub(crate) fn has_projected_lead(&self, name: &str) -> bool {
        self.projected_lead(name).is_some()
    }

    fn projected_lead(&self, name: &str) -> Option<Lead> {
        let leads = self.passive_leads.as_ref()?;
        match self.get_branch_by_name(name) {
            Some(ordinal) => leads.branches.get(&(ordinal - 1)).copied(),
            None => leads.capacitors.iter().find_map(|(&i, &lead)| {
                self.capacitors.names[i]
                    .eq_ignore_ascii_case(name)
                    .then_some(lead)
            }),
        }
    }

    /// A unit voltage inserted in the external lead drives every parallel
    /// path. A nodal shunt then carries G·(Vp - Vn - 1), so return the
    /// direct -G term as well as stamping the RHS. Capacitors are open at DC.
    pub(crate) fn drive_dc_lead_probe(&self, name: &str, rhs: &mut [Complex64]) -> Option<Value> {
        let lead = self.projected_lead(name)?;
        if let Some(branch) = self.get_branch_by_name(name)
            && !self.capacitors.ic_branch_indices.contains(&Some(branch))
        {
            rhs[self.get_branch_matrix_index(branch) - 1].re = 1.;
        }
        if let Some(branch) = lead.resistor_branch {
            rhs[self.num_nodes() + branch].re = 1.;
        }
        if let Some(i) = lead.resistance {
            let stamp = self.resistors.stamps[i];
            let g = self.resistors.small_signal_conductance(i);
            if stamp.pp.row > 0 {
                rhs[stamp.pp.row - 1].re += g;
            }
            if stamp.nn.row > 0 {
                rhs[stamp.nn.row - 1].re -= g;
            }
            return Some(-g);
        }
        Some(0.)
    }

    pub(crate) fn project_dc_passive_currents(
        &self,
        solution: &[Value],
        currents: &mut Vec<Value>,
    ) {
        let Some(leads) = &self.passive_leads else {
            return;
        };
        for (&branch, &lead) in &leads.branches {
            currents[branch] = self.real_lead(lead, solution, currents[branch], None);
        }
        currents.extend(
            leads
                .capacitors
                .values()
                .map(|&lead| self.real_lead(lead, solution, 0., None)),
        );
    }

    /// Output-only capacitor leads occupy columns, never matrix rows.
    pub(crate) fn ac_output_size(&self) -> usize {
        self.matrix_size().saturating_add(
            self.passive_leads
                .as_ref()
                .map_or(0, |p| p.capacitors.len()),
        )
    }

    pub(crate) fn ac_branch_names(&self) -> Vec<String> {
        let mut names = self.branch_names_sorted();
        self.append_passive_names(&mut names);
        names
    }

    /// The same reported phasors accompany AC, noise and distortion.
    /// Call only after the frequency solution and all transfer calculations.
    pub(crate) fn ac_branch_currents(
        &self,
        solution: &[Complex64],
        omega: Value,
    ) -> Vec<Complex64> {
        let voltage = |node: usize| {
            node.checked_sub(1)
                .map_or_else(Complex64::default, |i| solution[i])
        };
        self.ac_branch_currents_with_voltage(solution, omega, |[p, n]| voltage(p) - voltage(n))
    }

    pub(crate) fn ac_branch_currents_with_voltage(
        &self,
        solution: &[Complex64],
        omega: Value,
        drop: impl Fn([usize; 2]) -> Complex64 + Copy,
    ) -> Vec<Complex64> {
        let mut currents =
            solution[self.num_nodes()..self.num_nodes() + self.num_branches()].to_vec();
        self.capacitors
            .project_complex_ic_branch_currents_with_voltage(solution, &mut currents, omega, drop);
        let Some(leads) = &self.passive_leads else {
            return currents;
        };
        let cap = |i| self.capacitors.ac_lead_current(i, solution, omega, drop);
        let terminal = |lead: Lead, mut current: Complex64| {
            if let Some(i) = lead.resistance {
                let stamp = self.resistors.stamps[i];
                current +=
                    self.resistors.small_signal_conductance(i) * drop([stamp.pp.row, stamp.nn.row]);
            }
            if let Some(i) = lead.resistor_branch {
                current += solution[self.num_nodes() + i];
            }
            if let Some(i) = lead.capacitance {
                current += cap(i);
            }
            current
        };
        for (&branch, &lead) in &leads.branches {
            currents[branch] = terminal(lead, currents[branch]);
        }
        currents.extend(
            leads
                .capacitors
                .iter()
                .map(|(&i, &lead)| terminal(lead, cap(i))),
        );
        currents
    }

    fn real_lead(
        &self,
        lead: Lead,
        solution: &[Value],
        mut base: Value,
        capacitor_currents: Option<&[Value]>,
    ) -> Value {
        let voltage = |node: usize| node.checked_sub(1).map_or(0., |i| solution[i]);
        if let Some(index) = lead.resistance {
            let stamp = self.resistors.stamps[index];
            base += self.resistors.output_conductance(index)
                * (voltage(stamp.pp.row) - voltage(stamp.nn.row));
        }
        if let Some(index) = lead.resistor_branch {
            base += solution[self.num_nodes() + index];
        }
        if let (Some(currents), Some(index)) = (capacitor_currents, lead.capacitance) {
            base += currents[index];
        }
        base
    }

    /// The lead of the device that solved branch `branch` belongs to carries more than the
    /// branch's own current.
    pub(crate) fn branch_shares_its_lead(&self, branch: usize) -> bool {
        let leads = self.passive_leads.as_ref();
        leads.is_some_and(|leads| leads.branches.contains_key(&branch))
    }

    /// The lead of capacitor `index` carries more than its plate current.
    pub(crate) fn capacitor_shares_its_lead(&self, index: usize) -> bool {
        let leads = self.passive_leads.as_ref();
        leads.is_some_and(|leads| leads.capacitors.contains_key(&index))
    }

    #[inline]
    pub(crate) fn transient_lead_current(
        &self,
        branch: usize,
        solution: &[Value],
        base: Value,
    ) -> Value {
        self.transient_lead_current_with_capacitors(branch, solution, base, &self.capacitors.i_prev)
    }

    /// At an ordinary finite jump the outgoing capacitor currents belong
    /// only to the measurement. Never replace the accepted history with them.
    #[inline]
    pub(crate) fn transient_lead_current_with_capacitors(
        &self,
        branch: usize,
        solution: &[Value],
        base: Value,
        currents: &[Value],
    ) -> Value {
        match self
            .passive_leads
            .as_ref()
            .and_then(|p| p.branches.get(&branch))
        {
            None => base,
            Some(&lead) => self.real_lead(lead, solution, base, Some(currents)),
        }
    }

    #[inline]
    pub(crate) fn capacitor_lead_current(&self, index: usize, solution: &[Value]) -> Value {
        self.capacitor_lead_current_with_capacitors(index, solution, &self.capacitors.i_prev)
    }

    #[inline]
    pub(crate) fn capacitor_lead_current_with_capacitors(
        &self,
        index: usize,
        solution: &[Value],
        currents: &[Value],
    ) -> Value {
        let base = currents[index];
        match self
            .passive_leads
            .as_ref()
            .and_then(|p| p.capacitors.get(&index))
        {
            None => base,
            Some(&lead) => self.real_lead(lead, solution, base, Some(currents)),
        }
    }
}
