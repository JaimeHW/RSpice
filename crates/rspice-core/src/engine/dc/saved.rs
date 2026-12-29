//! DC output projection for a source sweep. Its lifetime is one built circuit:
//! a re-elaborated coordinate always resolves its own device indices.
use super::{CircuitData, DcSweepPointResult, SimulationResult, joined_name};
use crate::Value;
use crate::engine::transient::SavedDeviceOps;
use crate::netlist::{SaveSet, SaveSignal, flat_instance_path};
use std::collections::{HashMap, HashSet};

/// Resolve only once per built topology. Keep the full solution for model
/// state and continuation, copying just the requested operands for export.
pub(super) struct SavedVoltages {
    rows: Vec<usize>,
    template: SimulationResult,
    public_len: usize,
}

impl SavedVoltages {
    pub(super) fn resolve(
        circuit: &CircuitData,
        names: &[String],
        saves: &SaveSet,
    ) -> Option<Self> {
        let rows = names
            .iter()
            .enumerate()
            .filter_map(|(i, name)| saves.retains_voltage_operand(name).then_some(i))
            .collect::<Vec<_>>();
        // A module branch, thermal net or event-only signal needs its own
        // metadata and diagnostics. Keep the ordinary projection for these.
        let kinds = circuit.instance_unknown_kinds();
        let units = circuit.potential_units();
        if rows.is_empty()
            || rows.iter().any(|&i| {
                kinds[i + 1].is_some()
                    || units[i + 1].is_some()
                    || circuit.event_only_net_kind(i + 1).is_some()
            })
        {
            return None;
        }
        let mut template = SimulationResult::new(rows.len(), 0);
        for (dest, &row) in template.node_names[1..].iter_mut().zip(&rows) {
            dest.clone_from(&names[row]);
        }
        Some(Self {
            rows,
            template,
            public_len: circuit.num_nodes().checked_add(circuit.num_branches())?,
        })
    }

    pub(super) fn may_read_difference(&self, solution: &[Value]) -> bool {
        // A small export usually keeps just a few distinct voltages.
        // Check those before scanning every branch of a large circuit.
        if solution.len() < self.public_len {
            return false; // The projection reports the incomplete solution.
        }
        if self.rows.len() > 8 {
            return true;
        }
        self.rows.iter().enumerate().any(|(i, &row)| {
            self.rows[..i].iter().any(|&other| {
                super::DcVoltageDrops::needs_resolution(solution[row], solution[other])
            })
        })
    }

    pub(super) fn project(
        &self,
        solution: &[Value],
        drops: &super::DcVoltageDrops,
    ) -> Result<SimulationResult, super::SimulationError> {
        if solution.len() < self.public_len
            || !solution[..self.public_len].iter().all(|v| v.is_finite())
        {
            return Err(super::SimulationError::Circuit(
                "Incomplete or non-finite DC solution before voltage export".into(),
            ));
        }
        let mut result = self.template.clone();
        for (dest, &row) in result.node_voltages[1..].iter_mut().zip(&self.rows) {
            *dest = solution[row];
        }
        drops.publish(&mut result, |node| {
            self.rows.binary_search(&(node - 1)).ok().map(|i| i + 1)
        });
        Ok(result)
    }
}

// A difference may also be written V(a)-V(b), which retains the two
// operands but does not select the literal V(a,b) spelling.
pub(super) fn keeps_observable(saves: &SaveSet, name: &str) -> bool {
    saves.selects(name)
        || name
            .strip_prefix("V(")
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.split_once(','))
            .is_some_and(|(a, b)| {
                saves.retains_voltage_operand(a) && saves.retains_voltage_operand(b)
            })
}

pub(super) struct SavedLayout<'a> {
    pub nodal: ResistorFields,
    pub branch: ResistorFields,
    /// The saved ones of [`module_unknowns`].
    #[cfg(feature = "veriloga")]
    pub module_unknowns: Vec<(String, usize)>,
    /// The instances whose module reported values of which none is kept, by
    /// what the first point kept. A module reports the same ones everywhere.
    unread_modules: Option<HashSet<String>>,
    device_ops: SavedDeviceOps<'a>,
    saves: &'a SaveSet,
    selected: HashMap<String, bool>,
}

impl<'a> SavedLayout<'a> {
    pub fn new(circuit: &CircuitData, saves: &'a SaveSet) -> Self {
        // Large generated lists usually ask only for literal currents.
        // Index them by both accepted spellings. Mixed selections and
        // wildcards go through SaveSet's ordinary matcher once per field.
        let mut currents = HashSet::new();
        let exact = saves.signals.iter().all(|signal| match signal {
            SaveSignal::Current(name) if !name.contains('*') => {
                currents.insert(key(name));
                if let Some(path) = flat_instance_path(name) {
                    currents.insert(key(path));
                }
                true
            }
            _ => false,
        });
        let resolve = |names: &[String]| {
            let mut rows = Vec::new();
            for (index, name) in names.iter().enumerate() {
                if exact && !currents.contains(&key(name)) {
                    continue;
                }
                let mut labels = [None, None, None, None];
                if exact {
                    labels[1] = Some(joined_name("I(", name, ")"));
                } else {
                    for (slot, label) in labels.iter_mut().zip(labels_for(name)) {
                        if saves.selects(&label) {
                            *slot = Some(label);
                        }
                    }
                }
                if labels.iter().any(Option::is_some) {
                    rows.push((index, labels));
                }
            }
            ResistorFields(rows)
        };
        Self {
            nodal: resolve(&circuit.resistors.names),
            branch: resolve(&circuit.resistor_branches.names),
            #[cfg(feature = "veriloga")]
            module_unknowns: module_unknowns(circuit)
                .filter(|(name, _)| saves.selects(name))
                .collect(),
            unread_modules: None,
            device_ops: SavedDeviceOps::new(saves),
            saves,
            selected: HashMap::new(),
        }
    }

    /// Whether some value of what `instance`'s module reports is kept, as far
    /// as the points so far tell.
    pub fn reads_module(&self, instance: &str) -> bool {
        (self.unread_modules.as_ref()).is_none_or(|unread| !unread.contains(instance))
    }

    pub fn keep(&mut self, point: &mut DcSweepPointResult) {
        let modules = self.unread_modules.is_none().then(|| {
            (point.device_op_report.entries.iter())
                .filter(|entry| entry.module.is_some())
                .map(|entry| entry.name.clone())
                .collect::<HashSet<_>>()
        });
        point.result.retain_dc_observables(|name| {
            if let Some(&selected) = self.selected.get(name) {
                return selected;
            }
            let selected = keeps_observable(self.saves, name);
            self.selected.insert(name.to_owned(), selected);
            selected
        });
        point.device_op_report = SavedDeviceOps::keep(
            Some(&self.device_ops),
            std::mem::take(&mut point.device_op_report),
        );
        if let Some(mut unread) = modules {
            for entry in &point.device_op_report.entries {
                unread.remove(&entry.name);
            }
            for (name, _) in &point.result.dc_observables {
                if let Some((instance, _)) = name.rsplit_once(':') {
                    unread.remove(instance);
                }
            }
            self.unread_modules = Some(unread);
        }
    }
}

/// The unknowns the runtime-compiled modules of `circuit` own, each with the
/// name its observable has.
#[cfg(feature = "veriloga")]
pub(super) fn module_unknowns(circuit: &CircuitData) -> impl Iterator<Item = (String, usize)> {
    circuit.veriloga_devices.iter().flat_map(|device| {
        let nodes = device
            .internal_nodes()
            .map(|(name, node)| (format!("N({}_{name})", device.name), node));
        let branches = device
            .named_branch_unknowns()
            .map(|(name, node)| (format!("N({}_{name}_BRANCH)", device.name), node));
        nodes.chain(branches)
    })
}

fn key(name: &str) -> String {
    name.to_ascii_lowercase().replace(':', ".")
}

fn labels_for(name: &str) -> [String; 4] {
    [
        joined_name(name, ":R", ""),
        joined_name("I(", name, ")"),
        joined_name("P(", name, ")"),
        joined_name("W(", name, ")"),
    ]
}

pub(super) struct ResistorFields(Vec<(usize, [Option<String>; 4])>);

impl ResistorFields {
    /// Walk only retained devices in the circuit's order, emitting only the
    /// requested fields. The unrestricted path does not build an index.
    pub fn publish(
        selected: Option<&Self>,
        names: &[String],
        result: &mut SimulationResult,
        values: impl Fn(usize) -> [Value; 4],
    ) {
        if let Some(fields) = selected {
            for (index, labels) in &fields.0 {
                for (name, value) in labels.iter().zip(values(*index)) {
                    if let Some(name) = name {
                        result.push_dc_observable(name.clone(), value);
                    }
                }
            }
        } else {
            result.dc_observables.reserve(names.len().saturating_mul(4));
            for (index, name) in names.iter().enumerate() {
                for (label, value) in labels_for(name).into_iter().zip(values(index)) {
                    result.push_dc_observable(label, value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoAbort;
    use crate::engine::Engine;
    use crate::netlist::{DcSweepSpec, Netlist};

    #[test]
    fn flat_sweep_projects_only_voltage_operands_and_preserves_indexed_apis() {
        let netlist = Netlist::parse(
            "export\nV1 in 0 0\nR1 in mid 1k\nR2 mid out 2k\nR3 out 0 1k\n.save V(out,mid)\n.end\n",
        )
        .unwrap();
        let engine = Engine::default();
        let spec = DcSweepSpec::linear(-1., 1., 0.25);
        let full = engine
            .run_nested_dc_analysis_keeping_saves_with_abort(&netlist, "v1", &spec, &[], &NoAbort)
            .unwrap();
        let compact = engine
            .run_nested_dc_export_with_abort(&netlist, "v1", &spec, &[], &NoAbort)
            .unwrap();
        assert_eq!(full.axes, compact.axes);
        assert_eq!(compact.points.len(), 9);
        for (whole, saved) in full.points.iter().zip(&compact.points) {
            assert_eq!(whole.sweep_value, saved.sweep_value);
            assert_eq!(whole.result.node_names.len(), 4);
            assert_eq!(whole.result.branch_names.len(), 1);
            assert_eq!(saved.result.node_names, ["0", "MID", "OUT"]);
            assert!(saved.result.branch_names.is_empty());
            assert_eq!(
                &whole.result.node_voltages[2..],
                &saved.result.node_voltages[1..]
            );
        }
    }

    #[test]
    fn compact_dc_export_maps_corrected_pairs_to_the_saved_nodes() {
        let netlist = Netlist::parse(
            "compact\nVx unused 0 2\nV1 c d 1\nV2 d 0 1e18\nR1 c d 1\n.save V(d,c)\n.end\n",
        )
        .unwrap();
        let sweep = Engine::default()
            .run_nested_dc_export_with_abort(
                &netlist,
                "v1",
                &DcSweepSpec::linear(-1., 1., 1.),
                &[],
                &NoAbort,
            )
            .unwrap();
        let series = crate::execution::dc_sweep_observable_series(&sweep.points);
        let lookup = crate::execution::observable_lookup(&series);
        assert_eq!(lookup["V(D,C)"], [1., 0., -1.]);
        assert_eq!(sweep.points[0].result.node_names.len(), 3);
    }

    #[test]
    fn voltage_saves_do_not_hide_measurement_inputs() {
        let netlist = Netlist::parse("measure\nV1 in 0 0\nR1 in out 1k\nR2 out 0 1k\n.save V(out)\n.meas dc top MAX V(in)\n.end\n").unwrap();
        let result = Engine::default()
            .run_nested_dc_export_with_abort(
                &netlist,
                "v1",
                &DcSweepSpec::linear(0., 1., 0.5),
                &[],
                &NoAbort,
            )
            .unwrap();
        assert_eq!(result.points[2].result.node_voltages, [0., 1., 0.5]);
    }

    #[test]
    fn dc_saved_layout_matches_unrestricted_rows_in_circuit_order() {
        let mut netlist = Netlist::parse(
            "saved currents\nV1 in 0 1\nR1 in mid 1k\nR2 mid out 0\n\
             .subckt pair p\nR1 p 0 1k\nR2 p 0 2k\n.ends\nX1 out pair\n.end\n",
        )
        .unwrap();
        let engine = Engine::default();
        let spec = DcSweepSpec::linear(-1., 1., 1.);
        let all = engine
            .run_dc_sweep2_spec_with_report_and_abort(&netlist, "V1", &spec, None, &NoAbort)
            .unwrap();
        for selection in [
            vec![
                SaveSignal::Current("R.X1.R2".into()),
                SaveSignal::Current("r2".into()),
            ],
            vec![
                SaveSignal::Current("X1:R*".into()),
                SaveSignal::Raw("P(R1)".into()),
            ],
            vec![
                SaveSignal::Raw("r1:r".into()),
                SaveSignal::Raw("W(R2)".into()),
            ],
            vec![SaveSignal::Current("**".into())],
        ] {
            netlist.saves.signals = selection;
            let kept = engine
                .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                    &netlist, "V1", &spec, None, &NoAbort,
                )
                .unwrap();
            assert_eq!(all.len(), kept.len());
            for (full, row) in all.iter().zip(kept) {
                let mut expected = full.result.clone();
                expected.retain_dc_observables(|name| netlist.saves.selects(name));
                assert!(!expected.dc_observables.is_empty());
                assert_eq!(row.result.dc_observables, expected.dc_observables);
            }
        }
    }

    #[test]
    fn dc_saved_layout_formats_only_selected_resistor_quantities() {
        let mut netlist =
            Netlist::parse("save one\nV1 in 0 1\nR1 in 0 1k\nR2 in 0 2k\n.save I(R2)\n.end\n")
                .unwrap();
        let circuit = Engine::default().build_circuit(&netlist).unwrap();
        let fields = SavedLayout::new(&circuit, &netlist.saves).nodal;
        assert_eq!(
            fields.0,
            [(1, [None, Some("I(R2)".to_owned()), None, None])]
        );
        netlist.saves.signals = vec![SaveSignal::Current("R1".into())];
        let fields = SavedLayout::new(&circuit, &netlist.saves).nodal;
        assert_eq!(
            fields.0,
            [(0, [None, Some("I(R1)".to_owned()), None, None])]
        );

        let measured = Netlist::parse(
            "hidden dependency\nV1 in 0 1\nR1 in 0 1k\nR2 in 0 2k\n.save I(R2)\n\
             .dc V1 0 1 1\n.meas dc peak MAX I(R1)\n.end\n",
        )
        .unwrap();
        assert!(
            super::super::DcSweepKept::of(&measured, super::super::DcRetention::IndexedSaves)
                .is_none()
        );
    }
}
