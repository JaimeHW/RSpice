//! Emit the resolved project hierarchy into the deck.

use super::*;

impl<'a> NetlistGenerator<'a> {
    /// Emit one `.SUBCKT` definition per master this schematic (transitively)
    /// instantiates. Runs after includes and before instances, so a definition
    /// precedes its first use, and it publishes the master index the instance
    /// pass then names its X-lines from.
    pub(super) fn generate_subcircuit_definitions(&mut self) {
        let Some(hierarchy) = self.hierarchy else {
            return;
        };
        let index = std::rc::Rc::new(MasterIndex::build(
            hierarchy,
            self.schematic,
            &self.hierarchy_path,
        ));
        self.record_defects(index.defects().to_vec());
        self.emission_map = index.emission_map().clone();
        let emission = MasterIndex::emit(&index, hierarchy, self.source_data, self.part_sweeps);
        self.masters = Some(index);
        self.master_geometry = emission.geometry;
        self.tolerances = emission.tolerances;

        self.errors.extend(emission.errors);
        self.warnings.extend(emission.warnings);
        self.kept_parts.extend(emission.kept_parts);
        self.record_defects(emission.defects);
        if !emission.blocks.is_empty() {
            self.lines.push("* Cell definitions".to_owned());
            self.lines.append(emission.blocks);
            self.lines.push(String::new());
        }
    }

    /// Define each functional part a placement keeps older text of, once,
    /// under the name its X lines give it, outside every cell's body.
    pub(super) fn generate_kept_parts(&mut self) {
        if self.kept_parts.is_empty() {
            return;
        }
        self.lines.push(String::new());
        self.lines
            .push("* Functional parts as this project keeps them".to_owned());
        for block in std::mem::take(&mut self.kept_parts).into_values() {
            for line in block.lines() {
                self.lines.push(line.to_owned());
            }
        }
    }

    /// Retain each typed defect and its rendering. The string half is what
    /// every existing consumer reads; the typed half is what a repair action
    /// can be attached to.
    fn record_defects(&mut self, defects: Vec<NetlistDefect>) {
        for defect in defects {
            self.errors.push(defect.to_string());
            self.defects.push(defect);
        }
    }
}
