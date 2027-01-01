//! Sweep value: a part's value stepped over several values by the run set,
//! without editing the drawing, as Virtuoso's instance parameters leave the
//! schematic alone. The part's menu on the canvas opens a card beside the
//! part holding the run set's values editor, the part's own value the
//! list's first row. Run adds the axis, or changes the one already setting
//! that value, and runs. While the sweep is in force the part letters its
//! values in the accent colour, the pointer over them names each, and a
//! click on them opens the card again, where Remove takes the axis away.
//! The run set is the one record of the sweep: the Corners & sweeps page
//! shows the same axis, and its Values cell opens the same editor.

use super::parts::{CanvasFacts, CanvasParts, canvas_design_view};
use super::{DesignState, Model, SchematicSymbolContext, viewport::Viewport};
use crate::state::{Component, ComponentType};
use crate::ui::widgets::{CanvasEntry, CanvasEntryChoice};
use crate::workbench::framework::requests::{Drain, Request};
use crate::workbench::surfaces::axis_values::{self, Reading, ValuesDraft};
use rspice_design::schematic::label_position::InstanceText;
use rspice_schematic_editor::view::design_view::DesignView;
use rspice_schematic_editor::view::instance_text::{instance_texts_at, lettered_box, screen_rect};
use rspice_schematic_editor::view::pointer_target::PointerTarget;
use rspice_simulation_contract::run_set::{
    self, PRINCIPAL_VALUE, RunSetDimension, RunSetDimensionKind, RunSetState, RunSetTargets,
    WrittenValues,
};
use rspice_vocabulary::hierarchy_path::InstancePath;
use rspice_vocabulary::quantity::UiNumberLocale;
use std::collections::HashMap;

/// What Sweep value asks of the run set, for the simulate feature to make
/// one step of Undo of: `parameter` of the part `part` swept over what
/// `values` writes, on the axis already setting it or on a new one named
/// `name`, or that axis removed when `values` is `None`; then a run, when
/// `run` says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartSweepRequest {
    pub part: InstancePath,
    pub parameter: String,
    pub name: String,
    pub values: Option<String>,
    pub run: bool,
}

impl Request for PartSweepRequest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// How what is typed in the card is read: with the reader's own units and
/// decimal mark.
fn reading(model: &Model, locale: UiNumberLocale) -> Reading {
    Reading {
        policy: model.preferences.quantity_presentation_policy(),
        locale,
        supply: None,
    }
}

/// The open Sweep value card: the part it sweeps, by its id on the sheet
/// and its path from the design root, the parameter, what is typed, and the
/// row of the list that takes the caret next.
#[derive(Debug, Clone)]
pub struct PartSweepPopover {
    component: u64,
    part: InstancePath,
    parameter: String,
    draft: ValuesDraft,
    caret: Option<usize>,
}

/// The unit `parameter` of `part` is written in, as the inspector states
/// it: its property sheet's, none where the sheet states none.
fn parameter_unit(design: &DesignState, part: &Component, parameter: &str) -> String {
    let name = if parameter == PRINCIPAL_VALUE && part.kind != ComponentType::CellInstance {
        rspice_design::properties::component::get_primary_property_name(part.kind)
    } else {
        parameter
    };
    design
        .property_registry
        .get(part.kind)
        .and_then(|sheet| sheet.get(name))
        .and_then(|definition| definition.unit.clone())
        .unwrap_or_default()
}

/// The numeric parameters of `part` a sweep may set, each with the value
/// the drawing gives it: its own value first, when that is a number, then
/// each of its module's parameters it leaves at a number the module gives as
/// its default, at that default.
pub(crate) fn sweepable(model: &Model, part: &Component) -> Vec<(String, String)> {
    // A cell's own text is a caption. Only an actual value= assignment
    // gives such an instance a numeric parameter called value.
    let primary = if part.kind == ComponentType::CellInstance {
        ""
    } else {
        &part.value
    };
    let mut parameters = rspice_design::parameters::numeric_parameters(primary, &part.params);
    let written = crate::state::parse_params_string(&part.params);
    for (name, default) in model.module_parameter_defaults(part) {
        if !written.contains_key(&name)
            && !parameters
                .iter()
                .any(|(listed, _)| listed.eq_ignore_ascii_case(&name))
        {
            parameters.push((name, default));
        }
    }
    parameters
}

/// What the part's own value is called: its resistance, capacitance,
/// inductance, or a source's voltage or current.
fn value_noun(kind: ComponentType) -> &'static str {
    match kind {
        ComponentType::Resistor => "resistance",
        ComponentType::Capacitor => "capacitance",
        ComponentType::Inductor => "inductance",
        kind if kind.is_source() && kind.spice_prefix() == "V" => "voltage",
        kind if kind.is_source() && kind.spice_prefix() == "I" => "current",
        _ => "value",
    }
}

/// What `parameter` of `part` is called on the card and the axis.
fn parameter_noun(part: &Component, parameter: &str) -> String {
    if parameter == PRINCIPAL_VALUE {
        value_noun(part.kind).to_owned()
    } else {
        parameter.to_owned()
    }
}

/// The part's path below the design root, as the plot labels its points:
/// `R1`, or `amp1/R3` for the R3 of the copy `amp1`.
fn shown_path(part: &InstancePath) -> String {
    part.segments().join("/")
}

/// The axis that sets `parameter` of `part`, switched on or not.
fn axis_of<'a>(
    run_set: &'a RunSetState,
    part: &InstancePath,
    parameter: &str,
) -> Option<&'a RunSetDimension> {
    run_set
        .dimensions
        .iter()
        .find(|dimension| dimension.target.instance_parameter() == Some((part, parameter)))
}

/// Open the card on the part `id` of the open drawing, on `parameter` when
/// one is named (an inspector row's), else on the parameter a sweep already
/// sets, else its own value. A part with no number to sweep opens nothing.
pub(crate) fn open(state: &mut CanvasParts<'_>, id: u64, parameter: Option<&str>) {
    let Some(part) = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.id == id)
        // A follower's numbers are its stimulus's.
        .map(|part| {
            state
                .model
                .workspace
                .content
                .stimulus_library
                .driven(part)
                .into_owned()
        })
    else {
        return;
    };
    let parameters = sweepable(state.model, &part);
    let Ok(path) = state
        .model
        .workspace
        .content
        .occurrence_path()
        .child(&part.name)
    else {
        return;
    };
    let run_set = &state.model.sim_setup.run_set;
    let named = parameter.map(|wanted| {
        parameters
            .iter()
            .map(|(name, _)| name)
            .find(|name| name.eq_ignore_ascii_case(wanted))
    });
    let Some(parameter) = named
        .unwrap_or_else(|| {
            parameters
                .iter()
                .map(|(name, _)| name)
                .find(|name| axis_of(run_set, &path, name).is_some())
                .or_else(|| parameters.first().map(|(name, _)| name))
        })
        .cloned()
    else {
        return;
    };
    let own = parameters
        .iter()
        .find(|(name, _)| *name == parameter)
        .map_or("", |(_, value)| value.as_str());
    let draft = ValuesDraft::of(
        axis_of(run_set, &path, &parameter).map(RunSetDimension::written),
        own,
        RunSetDimensionKind::InstanceParameter,
    )
    .read_as(reading(state.model, state.workbench.number_locale));
    state.design.interaction.text_entry = None;
    state.design.interaction.part_sweep = Some(PartSweepPopover {
        component: id,
        part: path,
        parameter,
        draft,
        caret: Some(0),
    });
}

/// The machine the run set is held on, which bounds how many points it may
/// make.
fn machine_here() -> run_set::RunSetMachine {
    rspice_simulation::execution::run_set_machine(
        rspice_simulation::execution::run_memory::machine_memory(),
    )
}

/// What the card keeps clear of: the part's body with its name and value
/// as the canvas letters them, its swept values in its value's place, on
/// the screen wherever the view has moved since the card opened.
fn footprint(
    view: &DesignView<'_>,
    part: &Component,
    swept: Option<String>,
    viewport: &Viewport,
    symbols: &SchematicSymbolContext,
) -> egui::Rect {
    let (min, max) = symbols.component_bounds(part);
    let mut footprint = egui::Rect::from_two_pos(
        viewport.schematic_to_screen(min),
        viewport.schematic_to_screen(max),
    );
    let mut lettered = part.clone();
    if let Some(text) = swept {
        lettered.value = text;
        lettered.value_pieces.clear();
    }
    for text in [InstanceText::Name, InstanceText::Value] {
        if let Some((world, _)) = lettered_box(&lettered, symbols, view.parameter_labels, text) {
            footprint = footprint.union(screen_rect(viewport, world));
        }
    }
    footprint
}

/// Show the open card, if one is open, and act on what the reader did.
pub(crate) fn show(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbols: &SchematicSymbolContext,
) {
    let Some(open) = state.design.interaction.part_sweep.as_ref() else {
        return;
    };
    // The part went, or the drawing in front is another: the card goes too.
    let part = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.id == open.component)
        .cloned()
        .filter(|part| {
            state
                .model
                .workspace
                .content
                .occurrence_path()
                .child(&part.name)
                .is_ok_and(|path| path == open.part)
        });
    let Some(part) = part else {
        state.design.interaction.part_sweep = None;
        return;
    };
    let parameters = sweepable(state.model, &part);
    let noun = parameter_noun(&part, &open.parameter);
    let unit = parameter_unit(state.design, &part, &open.parameter);
    let shown = shown_path(&open.part);
    let title = format!("Sweep {shown} \u{b7} {noun}");
    let name = format!("{shown} {noun}");
    let mut letters = noun.chars();
    let quantity: String = letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default();
    let run_set = &state.model.sim_setup.run_set;
    let held = axis_of(run_set, &open.part, &open.parameter).is_some();
    // The axis the card writes, on a copy of the run set: the one setting
    // the parameter, or a new one, switched on as Run switches it.
    let mut trial = run_set.clone();
    let at = trial
        .dimensions
        .iter()
        .position(|dimension| {
            dimension.target.instance_parameter() == Some((&open.part, open.parameter.as_str()))
        })
        .unwrap_or_else(|| {
            trial.dimensions.push(RunSetDimension::new(
                "sweep-draft",
                RunSetDimensionKind::InstanceParameter,
                &[],
            ));
            trial.dimensions.len() - 1
        });
    trial.dimensions[at].enabled = true;
    let reckoning = open
        .draft
        .reckon(trial, at, &RunSetTargets::unchecked().on(machine_here()));
    let footprint = footprint(
        &state.design_view(),
        &part,
        swept_texts(state.model).remove(&part.id),
        viewport,
        symbols,
    );
    let anchor = footprint.right_top();
    let Some(entry) = state.design.interaction.part_sweep.as_mut() else {
        return;
    };
    let mut removed = false;
    let mut picked = None;
    let options: Vec<String> = parameters
        .iter()
        .map(|(name, _)| parameter_noun(&part, name))
        .collect();
    let choice = CanvasEntry::new("part-sweep", &title, anchor)
        .beside(footprint, viewport.bounds)
        .commit_enabled(reckoning.writes)
        .status(reckoning.refusal.as_deref().map_or(Ok(None), Err))
        .buttons("Cancel", "Run")
        .show(ctx, |rows| {
            removed = rows.heading(&title, held.then_some("Remove"));
            if options.len() > 1 {
                picked = rows.select("Parameter", "part-sweep.parameter", &noun, &options);
            }
            axis_values::edit(
                rows,
                &mut entry.draft,
                &mut entry.caret,
                &name,
                &quantity,
                &unit,
                &[],
                &reckoning,
            )
        });
    if let Some(index) = picked
        && let Some((parameter, own)) = parameters.get(index)
        && *parameter != entry.parameter
    {
        entry.parameter.clone_from(parameter);
        entry.draft = ValuesDraft::of(
            axis_of(&state.model.sim_setup.run_set, &entry.part, parameter)
                .map(RunSetDimension::written),
            own,
            RunSetDimensionKind::InstanceParameter,
        )
        .read_as(reading(state.model, state.workbench.number_locale));
        entry.caret = Some(0);
        return;
    }
    if removed {
        if let Some(entry) = state.design.interaction.part_sweep.take() {
            state.workbench.outbox.push(PartSweepRequest {
                part: entry.part,
                parameter: entry.parameter,
                name,
                values: None,
                run: false,
            });
        }
        return;
    }
    match choice {
        CanvasEntryChoice::Commit => {
            if let Some(entry) = state.design.interaction.part_sweep.take() {
                state.workbench.outbox.push(PartSweepRequest {
                    part: entry.part,
                    parameter: entry.parameter,
                    name,
                    values: Some(entry.draft.text()),
                    run: true,
                });
            }
        }
        CanvasEntryChoice::Cancelled => {
            state.design.interaction.part_sweep = None;
        }
        CanvasEntryChoice::None => {}
    }
}

/// What each swept part of the open drawing letters in its value's place
/// while the run set sweeps it: its first and last values and how many
/// (`1k…10k (4)`), after the part's own value when the sweep sets another
/// parameter (`nmos w=1u…4u (4)`). By part id.
pub(crate) fn swept_texts(model: &Model) -> HashMap<u64, String> {
    let run_set = &model.sim_setup.run_set;
    let here = model.workspace.content.occurrence_path();
    let mut texts = HashMap::new();
    for dimension in run_set.dimensions.iter().filter(|axis| axis.enabled) {
        let Some((path, parameter)) = dimension.target.instance_parameter() else {
            continue;
        };
        if path.parent().as_ref() != Some(&here) {
            continue;
        }
        let Some(name) = path.segments().last() else {
            continue;
        };
        let Some(part) = model
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.name.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        let summary = summary(dimension);
        let text = if parameter == PRINCIPAL_VALUE && part.kind != ComponentType::CellInstance {
            summary
        } else {
            // The part's value as the test drives it: a source the test
            // chooses a stimulus for reads the stimulus's.
            let driven = model.test_stimuli().driven(
                Some(&model.workspace.content.active_schematic_reference()),
                part,
            );
            format!("{} {parameter}={summary}", driven.value.trim())
        };
        texts.insert(part.id, text);
    }
    texts
}

/// An axis's values in a few characters: `1k…10k (4)`.
fn summary(dimension: &RunSetDimension) -> String {
    let (first, last) = match dimension.written() {
        WrittenValues::Range { start, stop, .. } => (start.clone(), stop.clone()),
        WrittenValues::List { values } => (
            values.first().cloned().unwrap_or_default(),
            values.last().cloned().unwrap_or_default(),
        ),
    };
    let count = dimension.values().len();
    if count == 1 {
        format!("{first} (1)")
    } else {
        format!("{first}\u{2026}{last} ({count})")
    }
}

/// What the pointer at `pointer` names when it is on the swept values part
/// `id` letters: the axis and each of its values, `R1 resistance: 1k, 2k,
/// 4k`. `None` off them, and for a part not swept.
pub(crate) fn swept_value_at(
    state: &CanvasFacts<'_>,
    symbols: &SchematicSymbolContext,
    viewport: &Viewport,
    ctx: &egui::Context,
    pointer: egui::Pos2,
    id: u64,
) -> Option<String> {
    let text = swept_texts(state.model).remove(&id)?;
    let view = state.design_view();
    let part = view.document.components.iter().find(|part| part.id == id)?;
    if !on_swept_values(&view, part, text, symbols, viewport, ctx, pointer) {
        return None;
    }
    let path = state
        .model
        .workspace
        .content
        .occurrence_path()
        .child(&part.name)
        .ok()?;
    let dimension = state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .find(|dimension| {
            dimension.enabled
                && dimension
                    .target
                    .instance_parameter()
                    .is_some_and(|(swept, _)| *swept == path)
        })?;
    let values = dimension
        .values()
        .iter()
        .map(|value| value.lexical.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("{}: {values}", dimension.name))
}

/// Whether `pointer` is on `text`, the values `part` letters in its value's
/// place while it is swept.
fn on_swept_values(
    view: &DesignView<'_>,
    part: &Component,
    text: String,
    symbols: &SchematicSymbolContext,
    viewport: &Viewport,
    ctx: &egui::Context,
    pointer: egui::Pos2,
) -> bool {
    // The part as the canvas letters it, so its value's box is the swept
    // text's.
    let mut lettered = part.clone();
    lettered.value = text;
    lettered.value_pieces.clear();
    instance_texts_at(
        view,
        &[lettered],
        symbols,
        viewport,
        ctx.pixels_per_point(),
        pointer,
        true,
    )
    .into_iter()
    .any(|hit| hit.text == InstanceText::Value)
}

/// `targets`, what a pick at `pointer` takes in pick order, with the swept
/// part whose values the pointer is on. The pick measures the part's drawn
/// value, which its swept values run past, so the part goes where a hit on
/// its value stands: after the objects above parts and the parts, before
/// the wiring.
pub(super) fn with_swept_part(
    mut targets: Vec<PointerTarget>,
    model: &Model,
    design: &DesignState,
    symbols: &SchematicSymbolContext,
    viewport: &Viewport,
    ctx: &egui::Context,
    pointer: egui::Pos2,
) -> Vec<PointerTarget> {
    if !design.schematic_selection_filter.instances {
        return targets;
    }
    let texts = swept_texts(model);
    if texts.is_empty() {
        return targets;
    }
    let view = canvas_design_view(model, design);
    let swept = texts.into_iter().find_map(|(id, text)| {
        let part = view.document.components.iter().find(|part| part.id == id)?;
        on_swept_values(&view, part, text, symbols, viewport, ctx, pointer)
            .then_some(PointerTarget::Component(id))
    });
    let Some(part) = swept.filter(|part| !targets.contains(part)) else {
        return targets;
    };
    let at = targets
        .iter()
        .rposition(|target| {
            matches!(
                target,
                PointerTarget::Probe(_)
                    | PointerTarget::DesignNote(_)
                    | PointerTarget::NetLabel(_)
                    | PointerTarget::Component(_)
            )
        })
        .map_or(0, |last| last + 1);
    targets.insert(at, part);
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::stimulus_library::definition::StimulusDefinition;
    use crate::workbench::design::test_host::DesignTestHost;
    use rspice_simulation_contract::run_set::AxisTarget;

    /// A swept parameter of a source the test drives with a stimulus of its
    /// own choosing is lettered after the chosen stimulus's value, not the
    /// drawn one: the sweep sets that source as the test drives it.
    #[test]
    fn a_swept_chosen_source_letters_the_chosen_value() {
        let mut host = DesignTestHost::default();
        let model = &mut host.model;
        let mut vin = Component::new(
            41,
            ComponentType::VoltageSource,
            rspice_design_model::Point::new(0, 0),
        );
        vin.name = "VIN".to_owned();
        vin.value = "1".to_owned();
        model.schematic.document_mut_for_test().components.push(vin);
        let mut bias =
            StimulusDefinition::new("vin_bias", ComponentType::VoltageSource).expect("a stimulus");
        bias.value = "2.5".to_owned();
        let id = bias.id();
        model
            .workspace
            .content
            .stimulus_library
            .insert(bias)
            .expect("the library takes it");
        model
            .choose_test_stimulus(41, id)
            .expect("the test chooses the bias");
        let mut axis =
            RunSetDimension::new("acmag", RunSetDimensionKind::InstanceParameter, &["1", "2"]);
        axis.target = AxisTarget::InstanceParameter {
            part: Some(InstancePath::root().child("VIN").expect("a name")),
            parameter: "acmag".to_owned(),
        };
        model.sim_setup.run_set.dimensions.push(axis);

        let text = swept_texts(model).remove(&41).expect("VIN is swept");
        assert!(text.starts_with("2.5 acmag="), "{text}");
    }
}
