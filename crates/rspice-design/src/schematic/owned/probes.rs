//! Probe flags are durable document edits; editor selection remains above them.
use super::super::probe::{DifferenceEnd, SchematicProbe};
use super::{DocumentEdit, Schematic};
use rspice_design_model::Point;
use rspice_vocabulary::product::{SavedOutputId, SimulationPlanId};
impl Schematic {
    pub fn bind_probe_saved_output(
        &mut self,
        existing_id: u64,
        binding: Option<(SimulationPlanId, SavedOutputId)>,
    ) -> DocumentEdit<bool> {
        self.begin_operation("bind schematic probe output");
        let mut mutated = false;
        if let Some(probe) = self
            .document
            .probes
            .iter_mut()
            .find(|probe| probe.id == existing_id)
            && let Some((plan_id, output_id)) = binding
        {
            probe.bind_saved_output(plan_id, output_id);
            mutated = true;
        }
        DocumentEdit {
            value: mutated,
            committed: self.end_operation(),
        }
    }
    /// Place a probe flag whose dot is at `position` and whose stem ends
    /// `flag_stem` from it.
    pub fn place_schematic_probe(
        &mut self,
        position: Point,
        flag_stem: Point,
        label: Option<String>,
        source_expression: Option<String>,
        binding: Option<(SimulationPlanId, SavedOutputId)>,
    ) -> DocumentEdit<Option<u64>> {
        self.begin_operation("place schematic probe");
        let id = self.allocate_id();
        let reference = label.clone().unwrap_or_else(|| format!("P{id}"));
        let mut probe_id = None;
        if let Ok(mut probe) =
            SchematicProbe::new(id, position, reference, source_expression.clone())
        {
            if let Some((plan_id, output_id)) = binding {
                probe.bind_saved_output(plan_id, output_id);
            }
            probe.flag_stem = flag_stem;
            self.document.probes.push(probe);
            probe_id = Some(id);
        }
        DocumentEdit {
            value: probe_id,
            committed: self.end_operation(),
        }
    }
    pub fn edit_probe_intent(
        &mut self,
        id: u64,
        enabled: bool,
        plot_on_materialization: bool,
    ) -> DocumentEdit<bool> {
        self.begin_operation("edit schematic probe");
        let mut mutated = false;
        if let Some(live) = self.document.probes.iter_mut().find(|probe| probe.id == id) {
            live.enabled = enabled;
            live.plot_on_materialization = plot_on_materialization;
            mutated = true;
        }
        DocumentEdit {
            value: mutated,
            committed: self.end_operation(),
        }
    }
    /// Take the probe flags `ids` off the drawing, as one step.
    pub fn remove_probes(&mut self, ids: &[u64]) -> DocumentEdit<bool> {
        self.begin_operation("remove schematic probes");
        let before = self.document.probes.len();
        self.document
            .probes
            .retain(|probe| !ids.contains(&probe.id));
        DocumentEdit {
            value: self.document.probes.len() != before,
            committed: self.end_operation(),
        }
    }
    /// Make probe `id` the `end` of a two-net probe. Its net is saved for
    /// the voltage between the ends and is not plotted on its own.
    pub fn mark_probe_difference_end(&mut self, id: u64, end: DifferenceEnd) -> DocumentEdit<bool> {
        self.begin_operation("mark two-net probe end");
        let mut mutated = false;
        if let Some(live) = self.document.probes.iter_mut().find(|probe| probe.id == id) {
            live.difference_end = Some(end);
            live.plot_on_materialization = false;
            mutated = true;
        }
        DocumentEdit {
            value: mutated,
            committed: self.end_operation(),
        }
    }
}
