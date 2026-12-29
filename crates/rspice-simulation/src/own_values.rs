//! What the open test uses of each thing its run set's rows vary: the values
//! that decide which point of the run set is the nominal one.
//!
//! Each is read where the run reads it, so the point the setup marks is the
//! point the run marks: a variable from the test's variables, a source and a
//! part from the drawing the test simulates as the test drives it, a model
//! file from the sections the test chooses.

use rspice_design::hierarchy::HierarchySource;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::stimulus_library::test_choice::TestStimuli;
use rspice_design_model::cell_view::CellViewRef;
use rspice_model_library::{ModelCatalog, ModelFileChoice, corners_read};
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;
use rspice_simulation_contract::run_set::{
    AxisTarget, OwnValue, OwnValues, ReferencePoint, RunSetDimension, RunSetDimensionKind,
    RunSetState, part_sweeps, read_value,
};

use crate::netlist_gen::{PartSweepRoutes, source_card_dc_level, supply_card_scales};

/// The drawing a test simulates, as the test drives it.
#[derive(Clone, Copy)]
pub struct TestDrawing<'a, 'd> {
    pub root: &'a SchematicDocument,
    pub root_view: &'a CellViewRef,
    pub hierarchy: &'a HierarchySource<'d>,
    pub stimuli: &'a TestStimuli<'d>,
}

impl TestDrawing<'_, '_> {
    /// The source the deck calls `name`, as the test drives it.
    fn source(&self, name: &str) -> Option<Component> {
        self.root
            .components
            .iter()
            .find(|component| component.spice_instance_name().eq_ignore_ascii_case(name))
            .map(|component| {
                self.stimuli
                    .driven(Some(self.root_view), component)
                    .into_owned()
            })
    }
}

/// The value a test uses for each switched-on row of `run_set`: `drawing` is
/// `None` where the design does not resolve, and a source or a part then has
/// no value of its own.
#[must_use]
pub fn own_values(
    run_set: &RunSetState,
    reference: ReferencePoint,
    variables: &EffectiveDesignVariables,
    models: &ModelCatalog,
    choices: &[ModelFileChoice],
    drawing: Option<TestDrawing<'_, '_>>,
) -> OwnValues {
    // Read as a row's own values are, so one text is one number in both. An
    // expression may use a variable another row varies, which holds its own
    // value here like any other.
    let number = |text: &str| {
        read_value(text, RunSetDimensionKind::Source)
            .ok()
            .or_else(|| variables.voltage(text, |_| false))
    };
    let own = |row: &RunSetDimension| match &row.target {
        AxisTarget::Temperature => Some(OwnValue::Number(reference.temperature_celsius)),
        AxisTarget::Variable { name } => {
            let (at, _) = variables.named(name.as_deref()?)?;
            let value = variables.resolve().value(at)?.as_ref().ok().copied()?;
            Some(OwnValue::Number(value))
        }
        AxisTarget::Source { name } => {
            let source = drawing?.source(name.as_deref()?)?;
            number(&source_card_dc_level(&source)?).map(OwnValue::Number)
        }
        // A listed voltage is what the first source is set to, without its
        // sign; the others keep their ratio to it.
        AxisTarget::Supply { sources } => {
            let source = drawing?.source(sources.first()?)?;
            if !supply_card_scales(&source) {
                return None;
            }
            let volts = number(&source_card_dc_level(&source)?)?;
            Some(OwnValue::Number(volts.abs()))
        }
        AxisTarget::InstanceParameter { .. } => {
            let drawing = drawing?;
            let sweep = part_sweeps(run_set)
                .into_iter()
                .find(|sweep| sweep.dimension_id == row.id)?;
            let routes = PartSweepRoutes::resolve(
                std::slice::from_ref(&sweep),
                drawing.root,
                drawing.root_view,
                drawing.hierarchy,
                drawing.stimuli,
            )
            .ok()?;
            number(routes.own_value(&sweep.deck_name)?).map(OwnValue::Number)
        }
        AxisTarget::ModelFile { file } => {
            let file = file.as_deref()?;
            let library = models
                .libraries()
                .find(|library| library.name.eq_ignore_ascii_case(file))?;
            let sections = corners_read(library, choices)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            (!sections.is_empty()).then_some(OwnValue::Sections(sections))
        }
    };
    run_set
        .enabled_dimensions()
        .filter_map(|row| Some((row.id.clone(), own(row)?)))
        .collect()
}

#[cfg(test)]
mod tests;
