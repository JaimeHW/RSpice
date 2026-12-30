//! What the tests read of a part that another kind of part replaces.
//!
//! The new part gets a name of its own kind, and the tests follow it as they
//! follow any rename. Some of them then ask what the new part cannot answer:
//! a sweep of a resistor finds a diode, and a net inside a block is gone with
//! the block. The replacement says so before it is made.

use rspice_design::references::{DrawingRenames, PartRead, PathMappings, renamed_parts_read};
use rspice_simulation_contract::design_names::{DesignNameKind, listed_names};
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetState};
use rspice_simulation_contract::soa_draft::SoaDialogState;

use super::*;
use crate::state::workspace::ReferenceEdit;
use crate::state::{Component, ComponentType, InstancePath};

/// A name the tests give that the part replacing it cannot answer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostName {
    /// What gives it: a saved output by its name, or an analysis and its
    /// field.
    pub holder: String,
    /// What the holder is.
    pub kind: &'static str,
    /// The name, or the expression, as it stands.
    pub now: String,
    pub why: Misfit,
}

/// Why a part cannot be what a name asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Misfit {
    NotASource,
    NotAResistor,
    NotALoopProbe,
    NoSingleCurrent,
    /// A value only the old part has.
    OldPartsValue,
    /// Something inside the old part.
    InsideTheOldPart,
}

impl Misfit {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotASource => "Not a source",
            Self::NotAResistor => "Not a resistor",
            Self::NotALoopProbe => "Not a loop probe",
            Self::NoSingleCurrent => "No single current",
            Self::OldPartsValue => "Value of the old part",
            Self::InsideTheOldPart => "Inside the old part",
        }
    }
}

impl Model {
    /// What the tests name that means nothing once `edited`, the drawing in
    /// front with parts replaced by parts of another kind, is the drawing.
    pub fn names_lost_by_replacing(
        &self,
        edited: &SchematicState,
    ) -> Result<Vec<LostName>, String> {
        let before = &self.schematic;
        if !DrawingRenames::between(before.document(), edited.document()).rename_a_part() {
            return Ok(Vec::new());
        }
        let key = self.workspace.content.active_schematic_reference().key();
        let paths = self
            .prepare_schematic_reference_transaction(
                BTreeMap::from([(key.clone(), before.clone())]),
                BTreeMap::from([(key, edited.clone())]),
                ReferenceEdit::New,
            )?
            .simulation_paths;
        let mut lost = LostNames {
            paths: &paths,
            parts: &edited.document().components,
            found: Vec::new(),
        };
        let open = self.sim_setup.stable_analysis_plan()?;
        lost.read_test(
            open,
            &self.sim_setup.run_set,
            self.sim_setup.soa_checks.as_ref(),
        );
        for stored in self.sim_setup.inactive_plans() {
            let test = stored.to_document();
            lost.read_test(&test.analysis_plan, &test.run_set, test.soa_checks.as_ref());
        }
        for record in &self.workspace.content.simulation_plan_payloads {
            for output in &record.payload.saved_outputs {
                let why = lost.misread(&output.source_expression);
                lost.note(&output.name, "Saved output", &output.source_expression, why);
            }
        }
        Ok(lost.found)
    }
}

struct LostNames<'a> {
    paths: &'a PathMappings,
    /// The parts of the drawing with the replacements in it.
    parts: &'a [Component],
    found: Vec<LostName>,
}

impl LostNames<'_> {
    fn read_test(
        &mut self,
        plan: &SimulationPlan,
        run_set: &RunSetState,
        limits: Option<&SoaDialogState>,
    ) {
        for instance in plan.instances() {
            let mut draft = instance.draft().clone();
            let analysis = draft.kind().label();
            for field in draft.design_name_fields_mut() {
                if !field.read {
                    continue;
                }
                let names = if field.list {
                    listed_names(field.value)
                } else {
                    vec![0..field.value.len()]
                };
                let why = (names.into_iter())
                    .find_map(|name| self.misfit(field.kind, field.value[name].trim()));
                let holder = format!("{analysis}: {}", field.label);
                self.note(&holder, "Analysis", field.value, why);
            }
        }
        for dimension in &run_set.dimensions {
            let axis = &dimension.name;
            let sources = match &dimension.target {
                AxisTarget::InstanceParameter {
                    part: Some(part), ..
                } => {
                    let why = self.value_of(&part.to_string());
                    self.note(axis, "Run set", &dimension.target.names_text(), why);
                    continue;
                }
                AxisTarget::Source { name } => name.as_slice(),
                AxisTarget::Supply { sources } => sources.as_slice(),
                _ => continue,
            };
            for source in sources {
                let why = self.misfit(DesignNameKind::Source, source);
                self.note(axis, "Run set", source, why);
            }
        }
        let limits = limits.into_iter().flat_map(SoaDialogState::devices_checked);
        for device in limits {
            let why = self.value_of(&device.replace(':', "."));
            self.note("Safe operating area", "Analysis", device, why);
        }
    }

    fn note(&mut self, holder: &str, kind: &'static str, now: &str, why: Option<Misfit>) {
        let Some(why) = why else { return };
        let lost = LostName {
            holder: holder.to_owned(),
            kind,
            now: now.trim().to_owned(),
            why,
        };
        // Two tests may ask the same.
        if !self.found.contains(&lost) {
            self.found.push(lost);
        }
    }

    /// The part that has the new name `path` ends in.
    fn part(&self, path: &InstancePath) -> Option<&Component> {
        let name = path.segments().last()?;
        (self.parts.iter()).find(|part| part.written_element_name().eq_ignore_ascii_case(name))
    }

    /// Why a value of the part `name` is lost, when that is replaced.
    fn value_of(&self, name: &str) -> Option<Misfit> {
        let (_, inside) = self.paths.renamed_part(name)?;
        Some(if inside {
            Misfit::InsideTheOldPart
        } else {
            Misfit::OldPartsValue
        })
    }

    /// Why the part now there cannot be what a field of `kind` names `name`.
    fn misfit(&self, kind: DesignNameKind, name: &str) -> Option<Misfit> {
        if kind == DesignNameKind::Signal {
            return self.misread(name);
        }
        if kind == DesignNameKind::Swept
            && let Some((part, _)) = name.split_once(':')
        {
            return self.value_of(part);
        }
        let (path, inside) = self.paths.renamed_part(name)?;
        if inside {
            return Some(Misfit::InsideTheOldPart);
        }
        let part = self.part(path)?;
        let written = part.engine_element_name();
        let begins = |letters: &[char]| {
            let first = written.chars().next();
            first.is_some_and(|first| letters.contains(&first.to_ascii_uppercase()))
        };
        let loop_probe = matches!(
            part.kind,
            ComponentType::LoopProbe | ComponentType::DiffLoopProbe
        );
        match kind {
            // A net may have the name of a part.
            DesignNameKind::Net | DesignNameKind::Signal => None,
            DesignNameKind::Source | DesignNameKind::Swept => {
                (!begins(&['V', 'I'])).then_some(Misfit::NotASource)
            }
            DesignNameKind::Resistor => (!begins(&['R'])).then_some(Misfit::NotAResistor),
            DesignNameKind::Probe => {
                (!loop_probe && !begins(&['V'])).then_some(Misfit::NotALoopProbe)
            }
            DesignNameKind::Instance => {
                (!part.carries_one_current()).then_some(Misfit::NoSingleCurrent)
            }
        }
    }

    /// Why `expression` reads what the parts now there do not have.
    fn misread(&self, expression: &str) -> Option<Misfit> {
        renamed_parts_read(expression, self.paths)
            .into_iter()
            .find_map(|(path, read)| match read {
                PartRead::Inside => Some(Misfit::InsideTheOldPart),
                PartRead::Report => Some(Misfit::OldPartsValue),
                PartRead::Current => {
                    (!self.part(path)?.carries_one_current()).then_some(Misfit::NoSingleCurrent)
                }
            })
    }
}
