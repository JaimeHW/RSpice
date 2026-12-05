//! Sweep value: a part's value stepped over several values by the run set,
//! without editing the drawing, as Virtuoso's instance parameters leave the
//! schematic alone. The part's menu on the canvas opens a card beside the
//! part holding the values as a list, one to a row, the part's own value
//! first, or as a range, From and To in so many points, linear or a decade
//! at a time, with the values it runs listed under it; and the points the
//! run set then makes, counted as they are typed. Run adds the axis, or
//! changes the one already setting that value, and runs. While the sweep
//! is in force the part letters its values in the accent colour, the
//! pointer over them names each, and a click on them opens the card again,
//! where Remove takes the axis away. The run set is the one record of the
//! sweep: the Corners & sweeps page shows the same axis and edits it.

use super::parts::{CanvasFacts, CanvasParts, canvas_design_view};
use super::{DesignState, Model, SchematicSymbolContext, viewport::Viewport};
use crate::state::{Component, ComponentType};
use crate::ui::widgets::{CanvasEntry, CanvasEntryChoice, ValueList, value_rows};
use crate::workbench::framework::requests::{Drain, Request};
use rspice_design::schematic::label_position::InstanceText;
use rspice_schematic_editor::view::design_view::DesignView;
use rspice_schematic_editor::view::instance_text::{instance_texts_at, lettered_box, screen_rect};
use rspice_schematic_editor::view::pointer_target::PointerTarget;
use rspice_simulation_contract::run_set::{
    self, PRINCIPAL_VALUE, RangeSpacing, RunSetDimension, RunSetDimensionKind, RunSetState,
    RunSetTargets, RunSetValue, WrittenValues,
};
use rspice_vocabulary::hierarchy_path::InstancePath;
use std::collections::HashMap;

#[cfg(test)]
mod tests;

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

/// The open Sweep value card: the part it sweeps, by its id on the sheet
/// and its path from the design root, the parameter, what is typed, and the
/// row of the list that takes the caret next.
#[derive(Debug, Clone)]
pub struct PartSweepPopover {
    component: u64,
    part: InstancePath,
    parameter: String,
    draft: SweepDraft,
    caret: Option<usize>,
}

/// What the card holds: the values listed one to a row, or a range from
/// `from` to `to` in `points` points, evenly or `points` to a decade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SweepDraft {
    pub(crate) range: bool,
    pub(crate) values: Vec<String>,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) points: String,
    pub(crate) log: bool,
}

/// How many points a range the reader has not set yet runs.
const RANGE_POINTS: usize = 5;

impl SweepDraft {
    /// The card over the values an axis is written with, or, with none,
    /// over `own`, the part's value, the list's first row.
    pub(crate) fn of(written: Option<&WrittenValues>, own: &str) -> Self {
        let mut draft = Self {
            range: false,
            values: vec![own.to_owned()],
            from: own.to_owned(),
            to: String::new(),
            points: RANGE_POINTS.to_string(),
            log: false,
        };
        match written {
            None => {}
            Some(WrittenValues::List { values }) => draft.values.clone_from(values),
            Some(
                written @ WrittenValues::Range {
                    start,
                    stop,
                    spacing,
                },
            ) => {
                draft.range = true;
                draft.from.clone_from(start);
                draft.to.clone_from(stop);
                (draft.points, draft.log) = match spacing {
                    RangeSpacing::Count { count } => (count.to_string(), false),
                    RangeSpacing::PerDecade { points } => (points.to_string(), true),
                    // A fixed step is the points it makes, evenly spaced.
                    RangeSpacing::Step { .. } => (
                        written
                            .count(RunSetDimensionKind::InstanceParameter)
                            .map_or_else(|_| RANGE_POINTS.to_string(), |count| count.to_string()),
                        false,
                    ),
                };
            }
        }
        draft
    }

    /// The values the run set's axis is written with: the list's, the
    /// empty rows and those that do not read left out, or the range.
    pub(crate) fn text(&self) -> String {
        if self.range {
            let spacing = if self.log {
                format!("{}/dec", self.points.trim())
            } else {
                format!("n={}", self.points.trim())
            };
            format!("{}:{}:{spacing}", self.from.trim(), self.to.trim())
        } else {
            self.values
                .iter()
                .map(|value| value.trim())
                .filter(|value| {
                    run_set::read_value(value, RunSetDimensionKind::InstanceParameter).is_ok()
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// Why each row of the list does not read as a value, by row; an empty
    /// row reads as nothing and is left out.
    pub(crate) fn problems(&self) -> Vec<Option<String>> {
        self.values
            .iter()
            .map(|value| {
                let value = value.trim();
                (!value.is_empty())
                    .then(|| {
                        run_set::read_value(value, RunSetDimensionKind::InstanceParameter).err()
                    })
                    .flatten()
            })
            .collect()
    }

    /// Turn to a range, or back to the list. A range not set yet starts on
    /// the list's first and last values and as many points as it has.
    pub(crate) fn set_range(&mut self, range: bool) {
        if range && !self.range && self.to.trim().is_empty() {
            let listed: Vec<&str> = self
                .values
                .iter()
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .collect();
            if let [first, .., last] = listed[..] {
                self.from = first.to_owned();
                self.to = last.to_owned();
                self.points = listed.len().to_string();
            }
        }
        self.range = range;
    }
}

/// The unit `parameter` of `part` is written in, as the inspector states
/// it: its property sheet's, none where the sheet states none.
fn parameter_unit(design: &DesignState, part: &Component, parameter: &str) -> String {
    let name = if parameter == PRINCIPAL_VALUE {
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
/// the drawing gives it: its own value first, when that is a number.
pub(crate) fn sweepable(part: &Component) -> Vec<(String, String)> {
    rspice_design::parameters::numeric_parameters(&part.value, &part.params)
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
        .cloned()
    else {
        return;
    };
    let parameters = sweepable(&part);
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
    let draft = SweepDraft::of(
        axis_of(run_set, &path, &parameter).map(RunSetDimension::written),
        own,
    );
    state.design.interaction.text_entry = None;
    state.design.interaction.part_sweep = Some(PartSweepPopover {
        component: id,
        part: path,
        parameter,
        draft,
        caret: Some(0),
    });
}

/// A value the axis runs as a plot's legend names its point, `1.77828k`,
/// not in the seventeen digits the run reads it to.
fn shown_value(value: &RunSetValue) -> String {
    value.canonical.map_or_else(
        || value.lexical.clone(),
        |number| rspice_results::number_format::spice_coordinate(number, ""),
    )
}

/// The machine the run set is held on, which bounds how many points it may
/// make.
fn machine_here() -> run_set::RunSetMachine {
    rspice_simulation::execution::run_set_machine(
        rspice_simulation::execution::run_memory::machine_memory(),
    )
}

/// What the run set makes with `draft` on the axis setting `parameter` of
/// `part`: the line counting its points, with the other axes' when there
/// are any ("4 × 4 of C2 = 16 points", short enough for one line of the
/// card), and the values the axis runs; or why the run set would refuse
/// it, the machine's budget named when it is too large.
fn reckon(
    run_set: &RunSetState,
    part: &InstancePath,
    parameter: &str,
    draft: &str,
    machine: run_set::RunSetMachine,
) -> Result<(String, Vec<RunSetValue>), String> {
    let targets = RunSetTargets::unchecked().on(machine);
    let mut trial = run_set.clone();
    let held = trial
        .dimensions
        .iter()
        .position(|dimension| dimension.target.instance_parameter() == Some((part, parameter)));
    let at = held.unwrap_or_else(|| {
        trial.dimensions.push(RunSetDimension::new(
            "sweep-draft",
            RunSetDimensionKind::InstanceParameter,
            &[],
        ));
        trial.dimensions.len() - 1
    });
    let axis = &mut trial.dimensions[at];
    axis.set_values_for(draft, &targets)?;
    axis.enabled = true;
    let runs = axis.values().to_vec();
    let own = runs.len();
    if let Some(refusal) = run_set::space_refusal(&trial, &machine) {
        return Err(refusal);
    }
    let points = |count: usize| {
        if count == 1 {
            "1 point".to_owned()
        } else {
            format!("{count} points")
        }
    };
    let others: Vec<(usize, String)> = trial
        .dimensions
        .iter()
        .enumerate()
        .filter(|(index, dimension)| *index != at && dimension.enabled)
        .map(|(_, dimension)| {
            let name = dimension.target.instance_parameter().map_or_else(
                || dimension.name.clone(),
                |(part, parameter)| {
                    let shown = shown_path(part);
                    if parameter == PRINCIPAL_VALUE {
                        shown
                    } else {
                        format!("{shown}:{parameter}")
                    }
                },
            );
            (dimension.values().len(), name)
        })
        .collect();
    let total = run_set::forecast_point_count(&trial);
    let product = others.iter().map(|(count, _)| *count).product::<usize>() * own;
    let line = if others.is_empty() && total == own {
        points(own)
    } else if total == product {
        let mut line = own.to_string();
        for (count, name) in &others {
            line.push_str(&format!(" \u{d7} {count} of {name}"));
        }
        format!("{line} = {}", points(total))
    } else {
        format!("{}; the run set makes {}", points(own), points(total))
    };
    Ok((line, runs))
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
    let parameters = sweepable(&part);
    let noun = parameter_noun(&part, &open.parameter);
    let unit = parameter_unit(state.design, &part, &open.parameter);
    let shown = shown_path(&open.part);
    let title = format!("Sweep {shown} \u{b7} {noun}");
    let held = axis_of(&state.model.sim_setup.run_set, &open.part, &open.parameter).is_some();
    let problems = if open.draft.range {
        Vec::new()
    } else {
        open.draft.problems()
    };
    let unread = problems.iter().flatten().next().map(String::as_str);
    let written = open.draft.text();
    let reckoned = (!written.is_empty()).then(|| {
        reckon(
            &state.model.sim_setup.run_set,
            &open.part,
            &open.parameter,
            &written,
            machine_here(),
        )
    });
    // A row that does not read is marked in its own row, and the card says
    // why it does not run; the line counts the values that do read.
    let (derived, runs, refusal) = match &reckoned {
        Some(Ok((line, runs))) => (line.as_str(), runs.as_slice(), unread),
        Some(Err(reason)) => ("", &[][..], Some(unread.unwrap_or(reason))),
        None => ("", &[][..], unread),
    };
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
        .commit_enabled(matches!(reckoned, Some(Ok(_))) && unread.is_none())
        .status(refusal.map_or(Ok(None), Err))
        .buttons("Cancel", "Run")
        .show(ctx, |rows| {
            removed = rows.heading(&title, held.then_some("Remove"));
            if options.len() > 1 {
                picked = rows.select("Parameter", "part-sweep.parameter", &noun, &options);
            }
            let mut form = usize::from(entry.draft.range);
            if rows.segmented("part-sweep.form", &["List", "Range"], &mut form) {
                entry.draft.set_range(form == 1);
                entry.caret = (form == 0).then_some(0);
            }
            let (caret_field, typing) = if entry.draft.range {
                let draft = &mut entry.draft;
                let from = rows.quantity("From", &mut draft.from, &unit);
                let to = rows.quantity("To", &mut draft.to, &unit);
                let mut spacing = usize::from(draft.log);
                if rows.choice(
                    "Spacing",
                    "part-sweep.spacing",
                    &["Linear", "Log"],
                    &mut spacing,
                ) {
                    draft.log = spacing == 1;
                }
                let per = if draft.log { "per decade" } else { "" };
                let points = rows.quantity("Points", &mut draft.points, per);
                rows.block(|ui| {
                    value_rows(ui, "part-sweep.runs", runs.len(), &unit, 5, |index| {
                        shown_value(&runs[index])
                    });
                });
                let caret = from.id;
                (
                    Some(caret),
                    [from, to, points]
                        .into_iter()
                        .find(egui::Response::has_focus),
                )
            } else {
                let listed = rows.block(|ui| {
                    ValueList::new(
                        "part-sweep.values",
                        &format!("{shown} {noun}"),
                        &unit,
                        "+ Add value",
                    )
                    .problems(&problems)
                    .show(ui, &mut entry.draft.values, &mut entry.caret)
                });
                (None, listed.focused)
            };
            rows.derived_flush(derived);
            // Escape is the card's: it closes the card, and the selection
            // behind it stays as it was.
            if let Some(response) = &typing {
                ctx.memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        response.id,
                        egui::EventFilter {
                            horizontal_arrows: true,
                            escape: true,
                            ..Default::default()
                        },
                    );
                });
                crate::workbench::app_state::report_escape_owner(response);
            }
            caret_field
        });
    if let Some(index) = picked
        && let Some((parameter, own)) = parameters.get(index)
        && *parameter != entry.parameter
    {
        entry.parameter.clone_from(parameter);
        entry.draft = SweepDraft::of(
            axis_of(&state.model.sim_setup.run_set, &entry.part, parameter)
                .map(RunSetDimension::written),
            own,
        );
        entry.caret = Some(0);
        return;
    }
    let name = format!("{shown} {noun}");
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
        crate::workbench::app_state::request_engineering_canvas_focus(ctx);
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
            crate::workbench::app_state::request_engineering_canvas_focus(ctx);
        }
        CanvasEntryChoice::Cancelled => {
            state.design.interaction.part_sweep = None;
            crate::workbench::app_state::request_engineering_canvas_focus(ctx);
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
        let text = if parameter == PRINCIPAL_VALUE {
            summary
        } else {
            format!("{} {parameter}={summary}", part.value.trim())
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
