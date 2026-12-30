//! App scene composition and project/run provenance for editor-owned painting.

use super::{
    super::symbols::SymbolLibrary,
    SchematicSymbolContext,
    drawing::ProbeVisualStatus,
    drawing_sheet::ActiveDrawingSheet,
    parts::{CanvasFacts, CanvasParts, canvas_design_view},
    sheet_visibility::drawing_has_objects,
    viewport::Viewport,
};
use crate::state::bus_notations;
use crate::state::operating_point_memo::ValuesKey;
use crate::state::{
    CrossProbeIndex, Point, SchematicAnnotationVisibility, SchematicBackAnnotationContent,
    SchematicNetHighlighting, SheetCatalog, SheetId, Tool,
};
use crate::workbench::app_state::Model;
use crate::workbench::slots::DesignState;
use egui::{Painter, Rect};
use rspice_design::connectivity::{
    open_terminals,
    summary::{DesignNet, projection_nets},
};
use rspice_design::schematic::off_sheet_references::PartnerReference;
use rspice_design::schematic::sheet_values::SheetValues;
use rspice_schematic_editor::view::{
    cross_probe::wrapped_signal_name,
    design_view::{self, DesignView},
    pointer_target::{self, PointerTarget},
    scene::{
        self, BadgeSubject, OperatingPointCanvasAnnotation, SolvedValues, badge_quantity,
        net_class_color, normalized_probe_expression,
    },
    tool_input::{ToolPointerAction, ToolPointerView},
};
use std::collections::HashMap;
use std::sync::Arc;

/// What a click at the hovered point would take, for the hover
/// pre-highlight: in the Select tool the pointer target a click resolves (or
/// the next one a repeat click cycles to), in the Probe tool the wire or
/// instance a probe click lands on, and the chooser's focused row while the
/// overlap chooser is open. Nothing while
/// a button is down (a drag or a band), a popup is open, or the canvas is
/// driven by touch, which has no hover.
pub(super) fn canvas_hover(
    ctx: &egui::Context,
    available: Rect,
    viewport: &Viewport,
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
) -> Option<PointerTarget> {
    // The chooser's focused row, while it is open; then the object a repeat
    // click would cycle to.
    if let Some(chooser) = super::pick_chooser::open_chooser(ctx) {
        return chooser.focused_target();
    }
    let cycled = super::pick_chooser::cycle_hover(ctx);
    let editor = &state.model.schematic.session.editor;
    if !matches!(editor.tool, Tool::Select | Tool::Probe) || !hover_shown(ctx, state) {
        return None;
    }
    let position = ctx
        .pointer_hover_pos()
        .filter(|position| available.contains(*position))?;
    let view = ToolPointerView {
        design: state.design_view(),
        snap_engine: &editor.snap_engine,
        can_edit: !state.schematic_edit_read_only(),
    };
    match view.action(editor.tool, viewport, symbol_context, position)? {
        ToolPointerAction::Select(_) if cycled.is_some() => cycled,
        ToolPointerAction::Select(query) => super::part_sweep::with_swept_part(
            pointer_target::pointer_target(
                &view.design,
                query,
                state.design.schematic_selection_filter,
                symbol_context,
                ctx,
                viewport,
                || state.model.sheet_text_variables(),
            )
            .into_iter()
            .collect(),
            state.model,
            state.design,
            symbol_context,
            viewport,
            ctx,
            position,
        )
        .first()
        .copied(),
        // What a probe click takes: a part's pin end before the wire ending
        // there, then a wire, then a part's body.
        ToolPointerAction::Probe(grid) => {
            let components = view
                .design
                .visible_objects(&state.model.schematic.document().components, |item| item.id);
            components
                .iter()
                .find(|component| {
                    super::interaction::exact_pin(component, grid, symbol_context).is_some()
                })
                .map(|component| PointerTarget::Component(component.id))
                .or_else(|| {
                    state
                        .design_view()
                        .active_wire_at(grid)
                        .map(PointerTarget::Wire)
                })
                .or_else(|| {
                    symbol_context
                        .component_at_resolved_symbol(&components, grid)
                        .map(PointerTarget::Component)
                })
        }
        _ => None,
    }
}

/// Whether the canvas shows what the pointer is over: not while a button is
/// down (a drag or a band), a popup is open, or the canvas is driven by
/// touch, which has no hover.
fn hover_shown(ctx: &egui::Context, state: &CanvasFacts<'_>) -> bool {
    let editor = &state.model.schematic.session.editor;
    !(editor.selection_rect.is_active()
        || egui::Popup::is_any_open(ctx)
        || ctx.input(|input| input.pointer.any_down())
        || pointer_target::canvas_touch_mode(ctx))
}

/// The title block under the pointer in the Select tool, where nothing else
/// is: a double-click on it edits the sheet, so it is outlined as a part is.
fn title_block_hover(
    ctx: &egui::Context,
    available: Rect,
    viewport: &Viewport,
    state: &CanvasFacts<'_>,
    sheet: &ActiveDrawingSheet,
) -> Option<Rect> {
    if state.model.schematic.session.editor.tool != Tool::Select || !hover_shown(ctx, state) {
        return None;
    }
    let position = ctx
        .pointer_hover_pos()
        .filter(|position| available.contains(*position))?;
    super::drawing_sheet::editable_title_block_under(state, sheet, viewport, position)
}

pub(super) fn draw_scene(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    state: &CanvasFacts<'_>,
    symbol_library: Option<&SymbolLibrary>,
    symbol_context: &SchematicSymbolContext,
    drawing_sheet: &ActiveDrawingSheet,
    hover: Option<PointerTarget>,
) {
    super::drawing_sheet::draw_base(painter, available, viewport, state, drawing_sheet);
    if hover.is_none()
        && let Some(block) =
            title_block_hover(painter.ctx(), available, viewport, state, drawing_sheet)
    {
        rspice_schematic_editor::view::drawing::draw_hover_outline(painter, block);
    }

    // First-run guidance: an empty drawing names the commands that start
    // one, with the keys bound to them now, in the middle of its paper.
    if !drawing_has_objects(state.model) {
        use crate::workbench::design::commands::DesignCommand;
        use crate::workbench::framework::command_registry::ids;
        let ctx = painter.ctx();
        let key = |command| {
            state.model.preferences.shortcuts().resolved_label(
                state.commands,
                command,
                crate::workbench::app_state::runtime_command_platform(ctx),
                ctx.os(),
            )
        };
        let command = |name, command| scene::HintCommand {
            name,
            key: key(command),
        };
        scene::draw_empty_hint(
            painter,
            drawing_sheet.geometry.drawing_area.screen_rect(viewport),
            &[
                command("Place instance", DesignCommand::PlaceInstance.key()),
                command("Draw wire", DesignCommand::PlaceWire.key()),
                command("Place ground", DesignCommand::PlaceGround.key()),
                command("Command palette", ids::COMMAND_PALETTE),
            ],
        );
    }

    let mut probe_statuses = probe_visual_statuses(state);
    probe_statuses.stranded = stranded_probes(painter.ctx(), state, symbol_context);
    let probe_status =
        |probe: &crate::state::SchematicProbe| probe_visual_status(probe, &probe_statuses);
    let selected_trace_expression = || state.selected_trace().map(|trace| trace.source_name());
    let trace_inks = plotted_trace_inks(painter.ctx(), state);
    let (wire_traces, probe_traces) = &*trace_inks;
    let class_colors = if state.design.schematic_visibility.net_highlighting
        == SchematicNetHighlighting::NetClassColors
    {
        net_class_colors(
            painter.ctx(),
            state,
            &crate::ui::tokens::Tokens::get(painter.ctx()).color,
        )
    } else {
        Arc::default()
    };
    let probe_trace = |probe: &crate::state::SchematicProbe| {
        let expression = probe.source_expression.as_deref()?;
        probe_traces
            .get(&scene::normalized_probe_expression(expression))
            .copied()
    };
    scene::draw_content(
        painter,
        available,
        viewport,
        &scene::SceneView {
            design: state.design_view(),
            editor: &state.model.schematic.session.editor,
            net_highlighting: state.design.schematic_visibility.net_highlighting,
            parameter_labels: state.design.schematic_visibility.parameter_labels,
            hover_wire_vertex: state.design.interaction.hover_wire_vertex,
            selection_filter: state.design.schematic_selection_filter,
            hover,
            drawn_elsewhere: None,
            net_name_motion: state.design.interaction.drag.net_name_motion(),
        },
        scene::SceneSymbols {
            library: symbol_library,
            context: symbol_context,
        },
        scene::SceneOverlays {
            net_class_colors: &class_colors,
            // Read by `refresh_solved_values` before this frame was painted.
            operating_point: (state.model.schematic.session.operating_point_badges)
                .shown()
                .cloned()
                .unwrap_or_default(),
            operating_point_layout: Some(
                state
                    .model
                    .schematic
                    .session
                    .operating_point_badges
                    .layout(),
            ),
            operating_point_stale: operating_point_is_stale(state.model),
            probe_status: &probe_status,
            selected_trace_expression: &selected_trace_expression,
            wire_traces,
            probe_trace: &probe_trace,
            open_pins: &open_pins(painter.ctx(), state, symbol_context),
            stale_instances: &stale_instances(painter.ctx(), state),
            off_sheet_references: &off_sheet_references(painter.ctx(), state.model, symbol_context),
            swept_values: &super::part_sweep::swept_texts(state.model),
            drives: &follower_drives(state.model),
        },
        || state.model.sheet_text_variables(),
    );
    show_probe_unavailable_reason(painter, state, hover, &probe_statuses);
    show_swept_values(painter, available, viewport, state, symbol_context, hover);

    super::drawing_sheet::draw_overflow_advisories(
        painter,
        available,
        viewport,
        state,
        symbol_context,
        drawing_sheet,
    );

    // Check results last — violation badges annotate everything below,
    // over whichever annotation layer is on, as KiCad's ERC markers and
    // Virtuoso's check markers stand apart from what the simulator shows.
    // Only Hidden hides them.
    if state.design.schematic_visibility.annotations != SchematicAnnotationVisibility::Hidden {
        super::violations::draw_violation_markers(painter, viewport, state);
    }

    scene::draw_keyboard_focus(
        painter,
        viewport,
        &state.design_view(),
        &state.model.schematic.session.editor.selection,
        state.design.interaction.schematic_keyboard_focus,
        symbol_context,
        &probe_status,
    );
}

/// Each wire's colour from its net's plotted trace, with whether it is lit,
/// and each plotted signal's colour by its expression.
type TraceInks = (
    HashMap<u64, (egui::Color32, bool)>,
    HashMap<String, egui::Color32>,
);

/// What the inks of the plotted traces are read from, besides the nets: the
/// traces with their colours, the one selected and the one pointed at, the
/// occurrence, and the drawing, whose buses take a colour too.
type TraceInksKey = (
    Vec<(String, egui::Color32)>,
    Option<String>,
    Option<String>,
    String,
    u64,
);

/// The ink the plot lends the drawing: each wire of a net whose voltage the
/// plot shows takes its trace's colour, raised while that trace is the one
/// selected in Results or the pointer is over its curve; and each plotted
/// signal's colour by its expression, for the probe flags. Nothing while the
/// shown run is not of this drawing as it stands, whose nets it might not
/// name alike. Kept while the wiring and the plotted traces stand still.
fn plotted_trace_inks(ctx: &egui::Context, state: &CanvasFacts<'_>) -> Arc<TraceInks> {
    if !state.design.schematic_visibility.match_plot_colors
        || !state.model.simulation.source.cross_probe.is_current_at(
            &state.model.workspace.content.active_view,
            state.model.workspace.content.occurrence_root(),
            &state.model.workspace.content.occurrence_path(),
            state.model.schematic.topology_version(),
        )
    {
        return Arc::default();
    }
    let traces = state.results.plotted_traces();
    if traces.is_empty() {
        return Arc::default();
    }
    let occurrence = state.model.workspace.content.occurrence_path();
    let key: TraceInksKey = (
        traces,
        (state.selected_trace()).map(|trace| trace.source_name().to_owned()),
        state.results.pointed_trace().map(str::to_owned),
        occurrence.fold_key(),
        state.model.schematic.content_version(),
    );
    let nets = super::interaction::live_design_nets(state.model);
    let id = egui::Id::new("rspice.schematic.trace_inks");
    type Held = (Arc<Vec<DesignNet>>, TraceInksKey, Arc<TraceInks>);
    if let Some((of, held, inks)) = ctx.data(|data| data.get_temp::<Held>(id))
        && Arc::ptr_eq(&of, &nets)
        && held == key
    {
        return inks;
    }
    let inks = Arc::new(trace_inks(state.model, &occurrence, &nets, &key));
    ctx.data_mut(|data| data.insert_temp(id, (nets, key, Arc::clone(&inks))));
    inks
}

/// The inks `traces` lend the wires of `nets` and the buses of the drawing;
/// see [`plotted_trace_inks`].
fn trace_inks(
    model: &Model,
    occurrence: &crate::state::InstancePath,
    nets: &[DesignNet],
    (traces, selected, pointed, ..): &TraceInksKey,
) -> TraceInks {
    let colours: HashMap<String, egui::Color32> = traces
        .iter()
        .map(|(name, colour)| (normalized_probe_expression(name), *colour))
        .collect();
    let selected = selected.as_deref().map(normalized_probe_expression);
    let pointed = pointed.as_deref().map(normalized_probe_expression);
    let mut wires = HashMap::new();
    let digital = colours
        .keys()
        .any(|name| name.starts_with("d(") || name.starts_with("e("));
    let lookup = |quantity, leaf: &str| {
        let spelling = crate::state::OccurrenceProbeSpelling::for_leaf(occurrence, quantity, leaf)?;
        let key = normalized_probe_expression(spelling.engine());
        let colour = *colours.get(&key)?;
        let lit = selected.as_ref() == Some(&key) || pointed.as_ref() == Some(&key);
        Some((colour, lit))
    };
    for net in nets {
        if net.wire_ids.is_empty() {
            continue;
        }
        let voltage = lookup('V', &net.name);
        let logic = if digital {
            lookup('D', &net.name).or_else(|| lookup('E', &net.name))
        } else {
            None
        };
        // For a mixed net, prefer the focused trace, then its logic lane.
        if let Some(ink) = voltage.filter(|(_, lit)| *lit).or(logic).or(voltage) {
            for wire in &net.wire_ids {
                wires.insert(*wire, ink);
            }
        }
    }
    if digital {
        for bus in &model.schematic.document().buses {
            let Some(vector) = &bus.declaration else {
                continue;
            };
            let name = format!("{}[{}:{}]", vector.name, vector.msb, vector.lsb);
            if let Some(ink) = lookup('D', &name) {
                wires.insert(bus.id, ink);
            }
        }
    }
    (wires, colours)
}

/// Each source of the open drawing that follows a stimulus, by part id, as
/// the stimulus drives it and with the stimulus's name: the canvas draws and
/// letters it from there.
fn follower_drives(model: &Model) -> HashMap<u64, scene::FollowerDrive> {
    let stimuli = &model.workspace.content.stimulus_library;
    model
        .schematic
        .document()
        .components
        .iter()
        .filter(|part| part.follows.is_some())
        .map(|part| {
            (
                part.id,
                scene::FollowerDrive {
                    driven: stimuli.driven(part).into_owned(),
                    stimulus: stimuli
                        .drive_of(part)
                        .stimulus()
                        .map(|held| held.name().to_owned()),
                },
            )
        })
        .collect()
}

/// The values of the swept part whose value the pointer is on, named in a
/// tooltip: `R1 resistance: 1k, 2k, 4k`.
fn show_swept_values(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
    hover: Option<PointerTarget>,
) {
    let Some(PointerTarget::Component(id)) = hover else {
        return;
    };
    let ctx = painter.ctx();
    let Some(pointer) = ctx
        .pointer_hover_pos()
        .filter(|pointer| available.contains(*pointer))
    else {
        return;
    };
    let Some(values) =
        super::part_sweep::swept_value_at(state, symbol_context, viewport, ctx, pointer, id)
    else {
        return;
    };
    egui::Tooltip::always_open(
        ctx.clone(),
        painter.layer_id(),
        egui::Id::new("rspice.schematic.swept-values"),
        egui::PopupAnchor::Pointer,
    )
    .show(|ui| ui.label(values));
}

/// While the pointer rests on a probe the last run could not produce, the
/// run's reason, beside the pointer.
fn show_probe_unavailable_reason(
    painter: &Painter,
    state: &CanvasFacts<'_>,
    hover: Option<PointerTarget>,
    statuses: &ProbeMaterializationStatuses,
) {
    let Some(PointerTarget::Probe(id)) = hover else {
        return;
    };
    let Some(probe) = state
        .model
        .schematic
        .document()
        .probes
        .iter()
        .find(|probe| probe.id == id)
    else {
        return;
    };
    if probe_visual_status(probe, statuses) != ProbeVisualStatus::Unavailable {
        return;
    }
    let Some(reason) = probe_unavailable_reason(probe, statuses) else {
        return;
    };
    egui::Tooltip::always_open(
        painter.ctx().clone(),
        painter.layer_id(),
        egui::Id::new("rspice.schematic.probe-unavailable"),
        egui::PopupAnchor::Pointer,
    )
    .show(|ui| ui.label(reason));
}

fn probe_visual_status(
    probe: &crate::state::SchematicProbe,
    statuses: &ProbeMaterializationStatuses,
) -> ProbeVisualStatus {
    if !probe.enabled {
        return ProbeVisualStatus::Disabled;
    }
    // On nothing that conducts, a probe measures nothing, whatever a run
    // before said of the signal it was placed on.
    if probe.source_expression.is_none() || statuses.stranded.contains(&probe.id) {
        return ProbeVisualStatus::NotConnected;
    }
    let status = probe
        .saved_output_id
        .and_then(|output_id| statuses.by_output_id.get(&output_id).copied())
        .or_else(|| {
            probe.source_expression.as_deref().and_then(|expression| {
                statuses
                    .by_expression
                    .get(&normalized_probe_expression(expression))
                    .copied()
            })
        })
        .unwrap_or(ProbeVisualStatus::Pending);
    // An end of a two-net probe saves its net for the voltage between the
    // ends, which is what is plotted: its net off the plot is no news.
    match status {
        ProbeVisualStatus::Hidden if probe.difference_end.is_some() => {
            ProbeVisualStatus::Materialized
        }
        status => status,
    }
}

/// Why the last run could not produce `probe`'s signal, as its receipt says.
fn probe_unavailable_reason<'a>(
    probe: &crate::state::SchematicProbe,
    statuses: &'a ProbeMaterializationStatuses,
) -> Option<&'a str> {
    probe
        .saved_output_id
        .and_then(|output_id| statuses.unavailable_by_output_id.get(&output_id))
        .or_else(|| {
            probe.source_expression.as_deref().and_then(|expression| {
                statuses
                    .unavailable_by_expression
                    .get(&normalized_probe_expression(expression))
            })
        })
        .map(String::as_str)
}

#[derive(Default)]
struct ProbeMaterializationStatuses {
    by_output_id: std::collections::HashMap<crate::product::SavedOutputId, ProbeVisualStatus>,
    by_expression: std::collections::HashMap<String, ProbeVisualStatus>,
    /// The run's reason for each signal it could not produce.
    unavailable_by_output_id: std::collections::HashMap<crate::product::SavedOutputId, String>,
    unavailable_by_expression: std::collections::HashMap<String, String>,
    /// The open sheet's probes that sit on no wire and no part.
    stranded: StrandedProbes,
}

type StrandedProbes = std::sync::Arc<std::collections::HashSet<u64>>;

/// The open sheet's probes that sit on no wire and no part (their wire was
/// deleted, or they were moved off it), so they measure no signal. Found
/// again only when the drawing's topology or a probe's place changes.
fn stranded_probes(
    ctx: &egui::Context,
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
) -> StrandedProbes {
    let document = state.model.schematic.document();
    let key: (OpenPinsKey, Vec<(u64, Point)>) = (
        (
            state.model.schematic.topology_version(),
            super::symbol_context_revision(state),
            super::sheet_visibility::active_sheet_id(state),
        ),
        document
            .probes
            .iter()
            .map(|probe| (probe.id, probe.position))
            .collect(),
    );
    let id = egui::Id::new("rspice.schematic.stranded_probes");
    if let Some((cached, stranded)) =
        ctx.data(|data| data.get_temp::<((OpenPinsKey, Vec<(u64, Point)>), StrandedProbes)>(id))
        && cached == key
    {
        return stranded;
    }
    let view = state.design_view();
    let components = view.visible_objects(&document.components, |item| item.id);
    let stranded = StrandedProbes::new(
        document
            .probes
            .iter()
            .filter(|probe| {
                view.object_is_visible(probe.id)
                    && view.active_wire_at(probe.position).is_none()
                    && symbol_context
                        .component_at_resolved_symbol(&components, probe.position)
                        .is_none()
            })
            .map(|probe| probe.id)
            .collect(),
    );
    ctx.data_mut(|data| data.insert_temp(id, (key, StrandedProbes::clone(&stranded))));
    stranded
}

fn probe_visual_statuses(state: &CanvasFacts<'_>) -> ProbeMaterializationStatuses {
    let hidden_waveforms = state
        .model
        .simulation
        .view
        .waveforms
        .iter()
        .filter(|waveform| !waveform.visible)
        .map(|waveform| normalized_probe_expression(&waveform.name))
        .collect::<std::collections::HashSet<_>>();
    let mut statuses = ProbeMaterializationStatuses::default();
    let Some(run) = state.model.simulation.active_run() else {
        return statuses;
    };
    for receipt in run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.saved_output_receipts)
    {
        let status = match &receipt.status {
            crate::state::SavedOutputMaterializationStatus::Materialized {
                waveform_name, ..
            } if hidden_waveforms.contains(&normalized_probe_expression(waveform_name)) => {
                ProbeVisualStatus::Hidden
            }
            crate::state::SavedOutputMaterializationStatus::Materialized { .. }
            | crate::state::SavedOutputMaterializationStatus::Evaluated { .. } => {
                ProbeVisualStatus::Materialized
            }
            crate::state::SavedOutputMaterializationStatus::MaterializedDcFamily { members } => {
                if members.iter().all(|member| {
                    hidden_waveforms.contains(&normalized_probe_expression(&member.waveform_name))
                }) {
                    ProbeVisualStatus::Hidden
                } else {
                    ProbeVisualStatus::Materialized
                }
            }
            crate::state::SavedOutputMaterializationStatus::Unavailable { reason } => {
                statuses
                    .unavailable_by_output_id
                    .insert(receipt.output_id, reason.clone());
                statuses.unavailable_by_expression.insert(
                    normalized_probe_expression(&receipt.source_expression),
                    reason.clone(),
                );
                ProbeVisualStatus::Unavailable
            }
            crate::state::SavedOutputMaterializationStatus::Deferred => ProbeVisualStatus::Pending,
        };
        statuses.by_output_id.insert(receipt.output_id, status);
        statuses.by_expression.insert(
            normalized_probe_expression(&receipt.source_expression),
            status,
        );
    }
    statuses
}

/// Conductor colours for the net-class mode, one colour per electrical net.
///
/// The partition is the netlister's, never the canvas's own: two conductor
/// groups one name joins are one node in the deck and must read as one net
/// here, and a group named by an interface port or a ground symbol carries its
/// class without a drawn label. Only authored names are coloured — an
/// autonamed conductor declares no class and stays in the default stroke.
///
/// Nothing is extracted in this paint path. The design projection is memoized
/// on the content it derives from and its per-cell-view net summary is retained
/// on the projection itself, so a frame costs a content digest and a lookup.
/// A version-keyed cache of our own would be wrong as well as redundant: net
/// identity moves with instance values and port parameters, which deliberately
/// do not advance the schematic topology version.
pub(super) type OffSheetReferences = std::sync::Arc<HashMap<u64, PartnerReference>>;

/// What [`off_sheet_references`] are kept against.
type OffSheetKey = (u64, String, Option<crate::state::SheetId>, u64, u64);

/// [`Model::placed_partner_references`], kept while the design management,
/// the sheet in view, the drawing and the symbols its parts are drawn with
/// stand still.
pub(super) fn off_sheet_references(
    ctx: &egui::Context,
    model: &Model,
    symbols: &SchematicSymbolContext,
) -> OffSheetReferences {
    let key: OffSheetKey = (
        model.workspace.content.design_management.revision(),
        model.workspace.content.active_schematic_reference().key(),
        model.active_sheet_id(),
        model.schematic.content_version(),
        symbols.revision(),
    );
    let id = egui::Id::new("rspice.schematic.off_sheet_references");
    if let Some((cached, references)) =
        ctx.data(|data| data.get_temp::<(OffSheetKey, OffSheetReferences)>(id))
        && cached == key
    {
        return references;
    }
    let references = OffSheetReferences::new(model.placed_partner_references(symbols));
    ctx.data_mut(|data| data.insert_temp(id, (key, OffSheetReferences::clone(&references))));
    references
}

type StaleInstances = std::sync::Arc<std::collections::HashSet<u64>>;

/// The open drawing's instances whose master's interface moved on since they
/// were placed: the ones Update all instances repairs and the deck refuses.
/// Kept while the drawing and every master it resolves through stand still.
fn stale_instances(ctx: &egui::Context, state: &CanvasFacts<'_>) -> StaleInstances {
    let key = (
        state.model.schematic.content_version(),
        super::symbol_context_revision(state),
    );
    let id = egui::Id::new("rspice.schematic.stale_instances");
    if let Some((cached, stale)) =
        ctx.data(|data| data.get_temp::<((u64, u64), StaleInstances)>(id))
        && cached == key
    {
        return stale;
    }
    let stale = StaleInstances::new(
        state
            .model
            .schematic
            .stale_instance_ids(
                &state.model.library_manager,
                &state.model.workspace.content.schematic_buffers,
            )
            .into_iter()
            .collect(),
    );
    ctx.data_mut(|data| data.insert_temp(id, (key, StaleInstances::clone(&stale))));
    stale
}

/// The open-pin set: every terminal nothing meets, by instance. One per
/// topology, symbol revision and sheet.
type OpenPins = std::sync::Arc<std::collections::HashMap<u64, Vec<Point>>>;

/// What an open-pin set was extracted from.
type OpenPinsKey = (u64, u64, Option<crate::state::SheetId>);

/// Each instance's open terminals on the open sheet. Extracted once per
/// topology, symbol revision and sheet, not per frame.
fn open_pins(
    ctx: &egui::Context,
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
) -> OpenPins {
    let key: OpenPinsKey = (
        state.model.schematic.topology_version(),
        super::symbol_context_revision(state),
        super::sheet_visibility::active_sheet_id(state),
    );
    let id = egui::Id::new("rspice.schematic.open_pins");
    if let Some((cached, pins)) = ctx.data(|data| data.get_temp::<(OpenPinsKey, OpenPins)>(id))
        && cached == key
    {
        return pins;
    }
    let pins = OpenPins::new(extract_open_pins(state, symbol_context));
    ctx.data_mut(|data| data.insert_temp(id, (key, OpenPins::clone(&pins))));
    pins
}

/// The open sheet's terminals that nothing meets, where the canvas draws them.
///
/// Open means `ExtractedTerminal::attached == false`, the judgement the design
/// check reports as an unconnected pin, made by the pass
/// [`rspice_design::connectivity::extract`] makes, without naming the nets it
/// finds. It runs on the open sheet's own objects, in the canvas's
/// coordinates, with each instance's pins resolved through the symbols the
/// frame draws, so a mark sits on the terminal it is about. Seeing one sheet,
/// it does not join what only the whole cell joins: same-named interface
/// ports, and ground symbols, on different sheets.
fn extract_open_pins(
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
) -> std::collections::HashMap<u64, Vec<Point>> {
    let sheet = super::sheet_visibility::active_sheet_connectivity(state.model);
    let mut open = std::collections::HashMap::<u64, Vec<Point>>::new();
    for (component_id, point) in open_terminals(
        &sheet,
        |binding| symbol_context.resolved_binding_symbol(binding).cloned(),
        // A name decides which net a terminal is on, never whether anything
        // meets it.
        |_| None,
    ) {
        open.entry(component_id).or_default().push(point);
    }
    open
}

/// The nets of the open drawing the class colours were read from, the drawing
/// they are of, the palette, and the colours.
type HeldClassColors = (
    Arc<Vec<DesignNet>>,
    String,
    crate::ui::palette::Palette,
    Arc<HashMap<u64, egui::Color32>>,
);

/// Each wire's colour by its net's class. Kept while the nets stand still,
/// and through a gesture until its drop.
fn net_class_colors(
    ctx: &egui::Context,
    state: &CanvasFacts<'_>,
    palette: &crate::ui::palette::Palette,
) -> Arc<HashMap<u64, egui::Color32>> {
    let id = egui::Id::new("rspice.schematic.net_class_colors");
    let view = state.model.workspace.content.active_view.key();
    let held = ctx
        .data(|data| data.get_temp::<HeldClassColors>(id))
        .filter(|(_, of, painted, _)| *of == view && painted == palette);
    if let Some((.., colors)) = &held
        && state.model.canvas_gesture_in_progress()
    {
        return Arc::clone(colors);
    }
    let Ok(projection) = state.model.workspace.design_projection(
        &state.model.library_manager,
        &state.model.workspace.content.active_view,
        &state.model.schematic,
    ) else {
        return Arc::default();
    };
    let nets = projection_nets(state.model.library_manager.catalog(), &projection, &view);
    if let Some((of, .., colors)) = &held
        && Arc::ptr_eq(of, &nets)
    {
        return Arc::clone(colors);
    }
    let mut colors = HashMap::new();
    for net in nets.iter() {
        // A signal is painted as a wire; ground and supply rails in their
        // class's colour.
        let Some(color) = net_class_color(net.class, palette) else {
            continue;
        };
        for wire_id in &net.wire_ids {
            colors.entry(*wire_id).or_insert(color);
        }
    }
    let colors = Arc::new(colors);
    let kept: HeldClassColors = (nets, view, *palette, Arc::clone(&colors));
    ctx.data_mut(|data| data.insert_temp(id, kept));
    colors
}

fn device_op_param_unit(name: &str) -> &'static str {
    if rspice_core::op_label::OpLabel::is_intrinsic_voltage_name(name) {
        return "V";
    }
    match name {
        "id" | "ic" | "ib" | "iout" => "A",
        "vgs" | "vds" | "vbs" | "vth" | "vbe" | "vce" | "vd" | "in" | "out" => "V",
        "gm" | "gds" | "gmb" | "gd" => "S",
        "power" => "W",
        _ => "",
    }
}

/// A device's badge lines from its operating point: who it is, with its
/// kind and region, then its first three parameters, one to a line.
fn device_op_annotation_lines(
    entry: &rspice_core::circuit::DeviceOpEntry,
) -> (String, Vec<String>) {
    let identity = entry.region.map_or_else(
        || format!("{} [{}]", entry.name, entry.device_kind),
        |region| format!("{} [{} \u{b7} {region}]", entry.name, entry.device_kind),
    );
    let values = entry
        .params
        .iter()
        .take(3)
        .map(|(name, value)| {
            let unit = device_op_param_unit(name);
            format!(
                "{name}={}{}",
                crate::state::format_engineering(*value),
                unit
            )
        })
        .collect();
    (identity, values)
}

/// What the operating-point badges are read from.
#[derive(Clone, Copy)]
pub(super) struct BadgeFacts<'a> {
    design: &'a DesignState,
    model: &'a Model,
    annotations: SchematicAnnotationVisibility,
    /// Results cursor A, which a transient's values are read at.
    cursor_a: Option<f64>,
    /// The drawing's sheets, the one whose badges are read active.
    sheets: Option<&'a SheetCatalog>,
}

impl<'a> BadgeFacts<'a> {
    fn new(design: &'a DesignState, model: &'a Model, cursor_a: Option<f64>) -> Self {
        Self {
            design,
            model,
            annotations: design.schematic_visibility.annotations,
            cursor_a,
            sheets: super::sheet_visibility::active_sheet_catalog(model),
        }
    }

    fn design_view(&self) -> DesignView<'a> {
        DesignView {
            sheet_catalog: self.sheets,
            ..canvas_design_view(self.model, self.design)
        }
    }

    /// Whether the sheet whose badges are read draws the object `id`.
    fn draws(&self, id: u64) -> bool {
        design_view::object_is_on_active_sheet(self.sheets, id)
    }
}

impl<'a> CanvasFacts<'a> {
    /// The facts the badges of the sheet in front are read from.
    pub(super) fn badges(&self) -> BadgeFacts<'a> {
        BadgeFacts::new(self.design, self.model, self.results.cursors().a)
    }
}

/// Whether the canvas letters solved values when set to `annotations`.
const fn letters_values(annotations: SchematicAnnotationVisibility) -> bool {
    matches!(
        annotations,
        SchematicAnnotationVisibility::OperatingPoint
            | SchematicAnnotationVisibility::TransientVoltages
    )
}

/// The run's own statement of which occurrences it emitted, joined onto the
/// retained drawing.
///
/// Only a prepared run carries that statement. Without one there is nothing to
/// join, and [`occurrence_net_points`] falls back to the one reading the
/// retained map already is.
fn occurrence_cross_probe_index(state: &BadgeFacts<'_>) -> Option<CrossProbeIndex> {
    state
        .model
        .simulation
        .active_run()
        .and_then(crate::state::SimulationRun::prepared_receipt)
        .map(|receipt| {
            CrossProbeIndex::from_receipt(receipt, &state.model.simulation.source.cross_probe)
        })
}

/// Every solved node's local names, each with its points on the active sheet,
/// keyed by the engine's folded name for it, read at the active tab's
/// occurrence and at no other. One node has two names where two ports of a
/// block are joined outside it.
///
/// A net name is only half an address: `n1` inside `/X1` and `n1` inside `/X2`
/// are two different nodes and the engine solved neither of them by that name.
/// Selecting the mappings by the tab's own occurrence is what keeps one
/// occurrence's solved values off another occurrence's drawing — including at
/// the design root, where a mapping read at `/X1` is simply not among them.
///
/// The engine solved a flattened name and the drawing knows a local leaf; the
/// mapping is the only place that flattening is written down, so the match is
/// made through it rather than by stripping a prefix off the solved name.
///
/// Without a prepared receipt the retained map is the reading it was captured
/// as, which generation makes the design root's. A descended tab then has no
/// evidence of what the engine called its nodes, and borrowing the root's names
/// would annotate the wrong occurrence, so it reads nothing.
///
/// Built once and looked up per node: asking every mapping's every net for its
/// engine name once per solved node made the join quadratic.
fn occurrence_engine_points<'a>(
    state: &BadgeFacts<'a>,
    index: Option<&'a CrossProbeIndex>,
) -> HashMap<String, Vec<(&'a str, &'a Vec<Point>)>> {
    let occurrence = state.model.workspace.content.occurrence_path();
    let selected = match index {
        Some(index) => index.for_occurrence(&occurrence),
        None if occurrence.is_root() => {
            std::slice::from_ref(&state.model.simulation.source.cross_probe)
        }
        None => &[],
    };
    // Only the active sheet's share of the geometry, in its own coordinates:
    // another sheet's points mean nothing on this one.
    let sheet = state.sheets.and_then(SheetCatalog::active_sheet_id);
    let mut points_by_engine: HashMap<_, Vec<_>> = HashMap::new();
    let ports = state.model.port_engine_names();
    // Only a mapping read off the drawing in front: an occurrence of another
    // master carries no points that mean anything here.
    let view = &state.model.workspace.content.active_view;
    for mapping in selected
        .iter()
        .filter(|mapping| mapping.is_captured_from(view))
    {
        for (leaf, points) in &mapping.on_sheet(sheet).net_to_points {
            let outside = ports.get(&leaf.to_ascii_lowercase()).map(String::as_str);
            if let Some(engine) = outside.or_else(|| mapping.engine_name(leaf)) {
                let names = points_by_engine
                    .entry(engine.to_ascii_lowercase())
                    .or_default();
                if !names.iter().any(|(known, _)| *known == leaf.as_str()) {
                    names.push((leaf.as_str(), points));
                }
            }
        }
    }
    for names in points_by_engine.values_mut() {
        names.sort_unstable_by_key(|(leaf, _)| *leaf);
    }
    points_by_engine
}

/// Where one solved node sits on the drawing; see [`occurrence_engine_points`].
#[cfg(test)]
fn occurrence_net_points<'a>(
    state: &BadgeFacts<'a>,
    index: Option<&'a CrossProbeIndex>,
    engine_name: &str,
) -> Option<&'a Vec<Point>> {
    occurrence_engine_points(state, index)
        .get(&engine_name.to_ascii_lowercase())
        .and_then(|names| names.first())
        .map(|(_, points)| *points)
}

/// Where the canvas reads its values: an analysis that solved an operating
/// point, or a transient at an instant.
#[derive(Clone, Copy)]
enum ValueSource<'a> {
    Solved(&'a crate::state::AnalysisResult),
    At(&'a crate::state::AnalysisResult, f64),
}

/// The values of a [`ValueSource`], with what its analysis retained about
/// annotation and of its devices.
type SourceValues<'a> = (
    std::borrow::Cow<'a, crate::state::DcOpResult>,
    Option<crate::state::OperatingPointAnnotationEvidence>,
    Option<&'a rspice_core::circuit::DeviceOpReport>,
);

impl<'a> ValueSource<'a> {
    fn read(self) -> Option<SourceValues<'a>> {
        let analysis = match self {
            Self::At(transient, time) => {
                let values = transient_values_at(transient, time);
                return Some((std::borrow::Cow::Owned(values), None, None));
            }
            Self::Solved(analysis) => analysis,
        };
        Some((
            std::borrow::Cow::Borrowed(analysis.dc_op.as_ref()?),
            retained_annotation(analysis),
            analysis.device_op.as_ref(),
        ))
    }
}

/// What `analysis` retained about annotation, when it was asked to.
fn retained_annotation(
    analysis: &crate::state::AnalysisResult,
) -> Option<crate::state::OperatingPointAnnotationEvidence> {
    match analysis.result_payload.as_ref() {
        Some(crate::state::AnalysisResultPayload::OperatingPoint { annotation, .. }) => {
            Some(*annotation)
        }
        _ => None,
    }
}

/// The values the canvas annotates, or `None` when it shows no badges.
///
/// Annotations come only from the selected run, and only for the occurrence
/// the active tab is editing. The retained cross-probe point map is replaced
/// for each dispatch, so pairing it with another run's result would falsely
/// attach values to a different solve. The operating point is the selected
/// analysis's, else the one the run solved beside it, else the transient's
/// first time point: the solution the transient started from. Transient
/// voltages are the selected run's transient read at one instant
/// ([`transient_annotation_time`]), annotated as an operating point is.
fn value_source<'a>(state: &BadgeFacts<'a>) -> Option<ValueSource<'a>> {
    if !letters_values(state.annotations) || !run_map_answers_for_tab(state) {
        return None;
    }
    if state.annotations == SchematicAnnotationVisibility::TransientVoltages {
        let analysis = annotated_transient(state.model)?;
        let (time, _) = transient_annotation_time(analysis, state.cursor_a)?;
        return Some(ValueSource::At(analysis, time));
    }
    // Cursor A placed on the transient shown reads the drawing at its
    // instant, as the plot reads it there: drag the cursor and every badge
    // follows. Without it the badges show the operating point.
    if let Some(transient) = annotated_transient(state.model).filter(|transient| {
        state
            .model
            .simulation
            .active_analysis()
            .is_some_and(|shown| std::ptr::eq(shown, *transient))
    }) && let Some((time, true)) = transient_annotation_time(transient, state.cursor_a)
    {
        return Some(ValueSource::At(transient, time));
    }
    // The selected analysis's operating point, else the one its run solved
    // beside it; a run that solved none still started its transient from
    // one, which is what the canvas shows then.
    let selected = state.model.simulation.active_analysis()?;
    let solved = selected.dc_op.is_some().then_some(selected).or_else(|| {
        state
            .model
            .simulation
            .active_run()?
            .analyses
            .iter()
            .find(|analysis| analysis.dc_op.is_some() && analysis.family_metadata.is_none())
    });
    let Some(analysis) = solved else {
        let transient = annotated_transient(state.model)?;
        let (start, _) = transient.waveforms.first()?.x.ends()?;
        return Some(ValueSource::At(transient, start));
    };
    (retained_annotation(analysis) != Some(crate::state::OperatingPointAnnotationEvidence::None))
        .then_some(ValueSource::Solved(analysis))
}

/// Whether the run's net map answers for the tab in front as its drawing
/// stood when the run read it: the same cell view, edited at an occurrence
/// the map reads. An edit since then leaves the map answering, its badges
/// dimmed ([`operating_point_is_stale`]).
fn run_map_answers_for_tab(state: &BadgeFacts<'_>) -> bool {
    let map = &state.model.simulation.source.cross_probe;
    let view = &state.model.workspace.content.active_view;
    map.is_populated()
        && map.captured_topology_of(view).is_some_and(|captured| {
            map.is_current_at(
                view,
                state.model.workspace.content.occurrence_root(),
                &state.model.workspace.content.occurrence_path(),
                captured,
            )
        })
}

/// Whether the run whose operating point the canvas shows left values of
/// another circuit on it. Its badges then stay, dimmed, on the nets the
/// drawing still has, until the next run replaces them, as Virtuoso and ADS
/// keep their annotations until the design is simulated again.
fn operating_point_is_stale(model: &Model) -> bool {
    let map = &model.simulation.source.cross_probe;
    let view = &model.workspace.content.active_view;
    map.captured_topology_of(view).is_some() && model.shown_values_out_of_date().is_some()
}

/// The selected run's transient: the selected analysis when it is one, else
/// the run's first. A stepped transient has a value per step at any instant,
/// which one badge cannot hold, so it has none.
fn annotated_transient(model: &Model) -> Option<&crate::state::AnalysisResult> {
    let is_transient = |analysis: &&crate::state::AnalysisResult| {
        analysis.analysis_type == crate::state::AnalysisType::Transient
            && analysis.family_metadata.is_none()
    };
    model
        .simulation
        .active_analysis()
        .filter(is_transient)
        .or_else(|| {
            model
                .simulation
                .active_run()?
                .analyses
                .iter()
                .find(is_transient)
        })
}

/// The instant transient voltages are read at: results cursor A where it lies
/// on the transient's time span, else the transient's last time point; with
/// whether it is the cursor's.
fn transient_annotation_time(
    analysis: &crate::state::AnalysisResult,
    cursor: Option<f64>,
) -> Option<(f64, bool)> {
    let (first, last) = analysis.waveforms.first()?.x.ends()?;
    Some(
        cursor
            .filter(|time| (first..=last).contains(time))
            .map_or((last, false), |time| (time, true)),
    )
}

/// Every voltage, current and power a transient retained, read at `time`
/// and linearly interpolated between the time points either side.
fn transient_values_at(
    analysis: &crate::state::AnalysisResult,
    time: f64,
) -> crate::state::DcOpResult {
    let mut dc_op = crate::state::DcOpResult::default();
    for trace in &analysis.waveforms {
        let (values, unit) = if wrapped_signal_name(&trace.name, 'V').is_some() {
            (&mut dc_op.node_voltages, "V")
        } else if wrapped_signal_name(&trace.name, 'I').is_some() {
            (&mut dc_op.branch_currents, "A")
        } else if wrapped_signal_name(&trace.name, 'P').is_some() {
            (&mut dc_op.power_dissipation, "W")
        } else {
            continue;
        };
        values.push(crate::state::OperatingPointValue {
            name: trace.name.clone(),
            value: trace.y.sample_at(
                &trace.x,
                time,
                rspice_results::sampling::SampleInterpolation::Linear,
            ),
            unit: trace.unit.clone().unwrap_or_else(|| unit.to_owned()),
        });
    }
    dc_op
}

/// What the status bar says as transient voltages are turned on: the instant
/// the canvas reads, results cursor A where it lies on the run, or why it
/// shows none.
pub fn transient_annotation_status(model: &Model, cursor_a: Option<f64>) -> String {
    let Some(analysis) = annotated_transient(model) else {
        return "No transient result is selected: run a transient analysis to annotate its voltages."
            .to_owned();
    };
    let Some((time, at_cursor)) = transient_annotation_time(analysis, cursor_a) else {
        return "The selected transient retained no waveforms to annotate.".to_owned();
    };
    let time = badge_quantity(time, "s");
    if at_cursor {
        format!("Transient voltages at {time}, cursor A.")
    } else {
        format!(
            "Transient voltages at {time}, the end of the run. Place cursor A to choose another instant."
        )
    }
}

/// Everything the voltage badges are read from: the kept runs, with the run,
/// the analysis and the instant shown, the run's geometry, the occurrence,
/// the active sheet and its assignments, the highlighted net whose badge
/// belongs to the selection, and every schematic buffer the drawing, its net
/// labels and its bus notations come from. It reads no value and no net, so
/// every frame can ask for it.
fn values_key(state: &BadgeFacts<'_>, source: ValueSource<'_>) -> ValuesKey {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let map = &state.model.simulation.source.cross_probe;
    map.version.hash(&mut hasher);
    map.source_topology_version.hash(&mut hasher);
    let simulation = &state.model.simulation;
    (simulation.active_run().map(|run| run.run_id)).hash(&mut hasher);
    simulation.view.active_analysis_idx.hash(&mut hasher);
    match source {
        ValueSource::Solved(analysis) => analysis.id.hash(&mut hasher),
        ValueSource::At(analysis, time) => (analysis.id, time.to_bits()).hash(&mut hasher),
    }
    state
        .model
        .workspace
        .content
        .occurrence_path()
        .fold_key()
        .hash(&mut hasher);
    state.sheets.map(SheetCatalog::revision).hash(&mut hasher);
    state
        .sheets
        .and_then(SheetCatalog::active_sheet_id)
        .hash(&mut hasher);
    let highlight = &state.model.schematic.session.editor.net_highlight;
    highlight.active.hash(&mut hasher);
    highlight
        .selected_net_name
        .as_deref()
        .map(str::to_ascii_lowercase)
        .hash(&mut hasher);
    state.model.schematic.topology_version().hash(&mut hasher);
    state.model.schematic.content_version().hash(&mut hasher);
    let mut buffers = 0_u64;
    for (key, buffer) in &state.model.workspace.content.schematic_buffers {
        let mut entry = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut entry);
        buffer.topology_version().hash(&mut entry);
        buffer.content_version().hash(&mut entry);
        buffers ^= entry.finish();
    }
    buffers.hash(&mut hasher);
    ValuesKey {
        runs: simulation.retained.runs.revision(),
        rest: hasher.finish(),
    }
}

/// What the values of the selection are read from, besides the nets'.
fn selection_key(state: &BadgeFacts<'_>) -> u64 {
    use std::hash::{Hash, Hasher};

    let selection = &state.model.schematic.session.editor.selection;
    let each = |ids: &std::collections::HashSet<u64>| {
        ids.iter().fold(0_u64, |sum, id| {
            let mut entry = std::collections::hash_map::DefaultHasher::new();
            id.hash(&mut entry);
            sum.wrapping_add(entry.finish())
        })
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    each(&selection.components).hash(&mut hasher);
    each(&selection.wires).hash(&mut hasher);
    std::mem::discriminant(&state.design.schematic_visibility.back_annotation).hash(&mut hasher);
    hasher.finish()
}

/// The badge for every solved node the active sheet draws a point of.
///
/// A badge sits on the topmost-leftmost of its net's points that lies on a
/// wire, a junction or a terminal the active sheet draws.
fn voltage_badges(
    state: &BadgeFacts<'_>,
    dc_op: &crate::state::DcOpResult,
) -> Vec<OperatingPointCanvasAnnotation> {
    let index = occurrence_cross_probe_index(state);
    let points_by_engine = occurrence_engine_points(state, index.as_ref());
    // Junctions and terminals are collected once, not searched per point.
    let visible = |id: u64| state.draws(id);
    let document = state.model.schematic.document();
    let anchors = document
        .junctions
        .iter()
        .filter(|junction| visible(junction.id))
        .map(|junction| junction.pos)
        .chain(
            document
                .components
                .iter()
                .filter(|component| visible(component.id))
                .flat_map(|component| {
                    component
                        .terminal_positions()
                        .into_iter()
                        .map(|(_, terminal)| terminal)
                }),
        )
        .collect::<std::collections::HashSet<_>>();
    // The wires on the active sheet by their first point: a wire belongs to
    // the net at its first point, as the netlist assigns it.
    let mut wires_from: HashMap<Point, Vec<u64>> = HashMap::new();
    for wire in document.wires.iter().filter(|wire| visible(wire.id)) {
        if let Some(first) = wire.points.first() {
            wires_from.entry(*first).or_default().push(wire.id);
        }
    }
    let labels = scene::LabelsInPlace::new(&state.design_view());
    // The engine answers for a bus bit under the deck's `DATA#3`; the canvas
    // annotates the conductor the drawing shows, so it quotes the drawing's
    // own spelling of it.
    let notations = bus_notations(&state.model.workspace, &state.model.schematic);
    // After an edit the run's points need not lie on the drawing any more: a
    // badge then stands on the net of its name as drawn now. A name somebody
    // wrote may have moved to another net since, so that net must still hold a
    // point the run read it at, else the badge goes; the number of a net
    // nobody named is never given to another.
    let drawn = operating_point_is_stale(state.model).then(|| drawn_nets(state, &visible));
    let mut badges = Vec::new();
    let solved = dc_op
        .node_voltages
        .iter()
        .filter(|voltage| voltage.value.is_finite())
        .filter_map(|voltage| Some((voltage, wrapped_signal_name(&voltage.name, 'V')?)))
        .flat_map(|(voltage, net_name)| {
            let names = points_by_engine.get(&net_name.to_ascii_lowercase());
            names
                .into_iter()
                .flatten()
                .map(move |drawn| (voltage, *drawn))
        });
    for (voltage, (leaf, points)) in solved {
        let (anchor, wires, label) = match &drawn {
            None => {
                let Some(anchor) = points
                    .iter()
                    .copied()
                    .filter(|point| {
                        anchors.contains(point)
                            || state.design_view().active_wire_at(*point).is_some()
                    })
                    .min_by_key(|point| (point.y, point.x))
                else {
                    continue;
                };
                let mut wires: Vec<u64> = points
                    .iter()
                    .filter_map(|point| wires_from.get(point))
                    .flatten()
                    .copied()
                    .collect();
                wires.sort_unstable();
                wires.dedup();
                let label = labels.naming(leaf, points, &wires);
                (anchor, wires, label)
            }
            Some(drawn) => {
                let Some(net) = drawn.get(&leaf.to_ascii_lowercase()) else {
                    continue;
                };
                let holds = net.numbered
                    || points.iter().any(|point| {
                        net.points.contains(point)
                            || state
                                .design_view()
                                .active_wire_at(*point)
                                .is_some_and(|wire| net.wires.binary_search(&wire).is_ok())
                    });
                let Some(anchor) = net
                    .points
                    .iter()
                    .copied()
                    .min_by_key(|point| (point.y, point.x))
                    .filter(|_| holds)
                else {
                    continue;
                };
                let label = labels.naming(leaf, &net.points, &net.wires);
                (anchor, net.wires.clone(), label)
            }
        };
        // A named net's value sits right after its own label, so it reads
        // `OUT 912.4 mV`; an unnamed net's badge carries its name as the
        // drawing names it, `net1` as the navigator lists it, never the
        // engine's folded `NET1`, nor, inside a block, the path the engine
        // flattened it to. A bus bit reads in its bus's own notation.
        let label = label.map(|label| label.id);
        let shown = notations.display(leaf);
        let value = badge_quantity(voltage.value, &voltage.unit);
        let highlighted = editor_net_is_highlighted(state, leaf);
        badges.push(OperatingPointCanvasAnnotation {
            subject: BadgeSubject::Net {
                anchor,
                label,
                wires,
            },
            lines: vec![if label.is_some() {
                value
            } else {
                format!("{shown} {value}")
            }],
            class: if highlighted {
                0
            } else if label.is_some() {
                1
            } else {
                3
            },
            key: leaf.to_ascii_lowercase(),
            selected_current: false,
        });
    }
    badges
}

/// One net as the drawing in front draws it now, on the active sheet.
struct DrawnNet {
    /// Its wires' points and its terminals.
    points: std::collections::HashSet<Point>,
    /// Its wires, sorted.
    wires: Vec<u64>,
    /// Nobody named it.
    numbered: bool,
}

/// Every net the drawing in front has now, by its folded name, as the design
/// resolves it: where a badge read before an edit may still stand.
fn drawn_nets(state: &BadgeFacts<'_>, visible: &impl Fn(u64) -> bool) -> HashMap<String, DrawnNet> {
    let document = state.model.schematic.document();
    let wires: HashMap<u64, &[Point]> = document
        .wires
        .iter()
        .filter(|wire| visible(wire.id))
        .map(|wire| (wire.id, wire.points.as_slice()))
        .collect();
    let components: HashMap<u64, &crate::state::Component> = document
        .components
        .iter()
        .filter(|component| visible(component.id))
        .map(|component| (component.id, component))
        .collect();
    super::interaction::live_design_nets(state.model)
        .iter()
        .map(|net| {
            let mut own: Vec<u64> = net
                .wire_ids
                .iter()
                .copied()
                .filter(|id| wires.contains_key(id))
                .collect();
            own.sort_unstable();
            let terminals = net.terminals.iter().filter_map(|terminal| {
                components
                    .get(&terminal.component_id)?
                    .terminal_positions()
                    .into_iter()
                    .find(|(pin, _)| *pin == terminal.pin)
                    .map(|(_, at)| at)
            });
            let points = own
                .iter()
                .flat_map(|id| wires[id].iter().copied())
                .chain(terminals)
                .collect();
            (
                net.name.to_ascii_lowercase(),
                DrawnNet {
                    points,
                    wires: own,
                    numbered: !net.authored_name,
                },
            )
        })
        .collect()
}

/// Read the values the canvas letters afresh only when something they are read
/// from changed, and at no zoom too far out to letter them. A gesture leaves
/// the nets' values where they stand until its drop. Runs once a frame, before
/// painting, where the session can hold them.
pub(super) fn refresh_solved_values(state: &mut CanvasParts<'_>, zoom: f32, pixels_per_point: f32) {
    let in_gesture = state.model.canvas_gesture_in_progress();
    if !scene::values_are_lettered(zoom, pixels_per_point) {
        if !in_gesture {
            let memo = &mut state.model.schematic.session.operating_point_badges;
            memo.set_answers(false);
        }
        return;
    }
    let facts = state.facts().badges();
    let memo = &facts.model.schematic.session.operating_point_badges;
    let Some(source) = value_source(&facts) else {
        state.model.schematic.session.operating_point_badges.clear();
        return;
    };
    let standing = memo.standing().filter(|_| in_gesture).map(Arc::clone);
    let key = standing.is_none().then(|| values_key(&facts, source));
    let nets = standing.or_else(|| memo.current(key.as_ref()?).map(Arc::clone));
    let selection = selection_key(&facts);
    if nets
        .as_ref()
        .is_some_and(|nets| memo.shows(nets, selection))
    {
        let memo = &mut state.model.schematic.session.operating_point_badges;
        memo.set_answers(true);
        return;
    }
    let Some(values) = source.read() else {
        return;
    };
    let read = nets.is_none();
    let nets = nets.unwrap_or_else(|| Arc::new(voltage_badges(&facts, &values.0)));
    let shown = with_the_selection(&facts, Arc::clone(&nets), &values);
    drop(values);
    let memo = &mut state.model.schematic.session.operating_point_badges;
    memo.set_answers(true);
    if let Some(key) = key.filter(|_| read) {
        memo.store(key, nets);
    }
    memo.show(selection, shown);
}

/// The operating-point annotations the canvas paints: the voltage badges,
/// reused while their inputs stand still, then the selected devices'
/// currents, device operating points and power.
pub fn operating_point_annotations(state: &CanvasFacts<'_>) -> Vec<OperatingPointCanvasAnnotation> {
    solved_values(&state.badges()).to_vec()
}

/// The values each of `sheets` of the open drawing letters, where the canvas
/// places them at 100%, for a page that prints them. With the canvas's
/// values hidden they are the operating point's.
pub(crate) fn sheet_values(
    design: &DesignState,
    model: &Model,
    cursor_a: Option<f64>,
    sheets: &[Option<SheetId>],
) -> Vec<SheetValues> {
    let mut facts = BadgeFacts::new(design, model, cursor_a);
    let on_canvas = letters_values(facts.annotations);
    if !on_canvas {
        facts.annotations = SchematicAnnotationVisibility::OperatingPoint;
    }
    let out_of_date = operating_point_is_stale(model);
    let open = facts.sheets;
    let symbols = std::cell::OnceCell::new();
    sheets
        .iter()
        .map(|sheet| {
            // The sheet in front is active in the catalog; another is read
            // as if it were.
            let turned = sheet
                .filter(|sheet| open.and_then(SheetCatalog::active_sheet_id) != Some(*sheet))
                .and_then(|sheet| {
                    let mut catalog = open?.clone();
                    catalog.set_active(sheet).ok()?;
                    Some(catalog)
                });
            let facts = BadgeFacts {
                sheets: turned.as_ref().or(open),
                ..facts
            };
            let annotations = solved_values(&facts);
            let values = if annotations.is_empty() {
                Vec::new()
            } else {
                let symbols = symbols.get_or_init(|| model.schematic_symbol_context());
                scene::sheet_values(
                    &facts.design_view(),
                    symbols,
                    &annotations,
                    &model.partner_references_placed_on(facts.sheets, symbols),
                )
            };
            SheetValues {
                sheet: *sheet,
                values,
                out_of_date,
                on_canvas,
            }
        })
        .collect()
}

/// The values of the run shown, for the nets of the sheet and for the
/// selection.
fn solved_values(state: &BadgeFacts<'_>) -> SolvedValues {
    let Some(source) = value_source(state) else {
        return SolvedValues::default();
    };
    let Some(values) = source.read() else {
        return SolvedValues::default();
    };
    let memo = &state.model.schematic.session.operating_point_badges;
    let nets = memo
        .current(&values_key(state, source))
        .map_or_else(|| Arc::new(voltage_badges(state, &values.0)), Arc::clone);
    with_the_selection(state, nets, &values)
}

/// The first of `values` named `quantity(device)` for each device, by the
/// device's name in small letters.
fn by_device<'a>(
    values: &'a [crate::state::OperatingPointValue],
    quantities: &[char],
) -> HashMap<String, &'a crate::state::OperatingPointValue> {
    let mut found = HashMap::new();
    for value in values.iter().filter(|value| value.value.is_finite()) {
        let name =
            (quantities.iter()).find_map(|quantity| wrapped_signal_name(&value.name, *quantity));
        if let Some(name) = name {
            found.entry(name.to_ascii_lowercase()).or_insert(value);
        }
    }
    found
}

/// `nets` with what the selection adds to them: the net whose wire is
/// selected stands with the selection, and each selected device letters its
/// current, its operating point and its power.
fn with_the_selection(
    state: &BadgeFacts<'_>,
    nets: Arc<Vec<OperatingPointCanvasAnnotation>>,
    (dc_op, retained_annotation, device_op): &SourceValues<'_>,
) -> SolvedValues {
    let selection = &state.model.schematic.session.editor.selection;
    // Wires of several nets select no one net.
    let selected_net = (!selection.wires.is_empty())
        .then(|| {
            let mut selected = nets.iter().enumerate().filter(|(_, annotation)| {
                matches!(&annotation.subject, BadgeSubject::Net { wires, .. }
                    if wires.iter().any(|wire| selection.wires.contains(wire)))
            });
            let (index, _) = selected.next()?;
            selected.next().is_none().then_some(index)
        })
        .flatten();
    let mut values = SolvedValues {
        nets,
        selected_net,
        devices: Arc::default(),
    };
    let back_annotation = state.design.schematic_visibility.back_annotation;

    let retained_currents = retained_annotation.is_none_or(|annotation| {
        annotation == crate::state::OperatingPointAnnotationEvidence::VoltagesAndCurrents
    });
    let retained_device_op = *retained_annotation
        == Some(crate::state::OperatingPointAnnotationEvidence::VoltagesAndDeviceOp);
    if back_annotation == SchematicBackAnnotationContent::VoltagesOnly
        || selection.components.is_empty()
    {
        return values;
    }
    let currents = by_device(&dc_op.branch_currents, &['I']);
    let powers = by_device(&dc_op.power_dissipation, &['P', 'W']);
    let reports: HashMap<String, _> = device_op
        .filter(|_| retained_device_op)
        .into_iter()
        .flat_map(|report| report.entries.iter().rev())
        .map(|entry| (entry.name.to_ascii_lowercase(), entry))
        .collect();
    let mut devices = Vec::new();
    // One block per selected device: its current, its operating point and
    // its power, one quantity a line, placed and kept as one.
    for component in state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| selection.has_component(component.id) && state.draws(component.id))
    {
        let Some(engine_name) = device_engine_name(state.model, component) else {
            continue;
        };
        let engine_name = engine_name.to_ascii_lowercase();
        let mut lines = Vec::new();
        if retained_currents && let Some(current) = currents.get(&engine_name) {
            lines.push(format!(
                "{} = {}",
                current.name,
                badge_quantity(current.value, &current.unit)
            ));
        }
        let device = (reports.get(&engine_name)).map(|entry| device_op_annotation_lines(entry));
        let (identity, parameters) = device.unzip();
        lines.extend(identity);
        // Power the display options asked for comes before the device's own
        // parameters, so the line the reader chose is the one the badge's
        // line limit never cuts.
        if back_annotation == SchematicBackAnnotationContent::VoltagesCurrentsAndPower
            && let Some(power) = powers.get(&engine_name)
        {
            lines.push(format!(
                "{} = {}",
                power.name,
                badge_quantity(power.value, &power.unit)
            ));
        }
        lines.extend(parameters.into_iter().flatten());
        if lines.is_empty() {
            continue;
        }
        devices.push(OperatingPointCanvasAnnotation {
            subject: BadgeSubject::Device {
                component: component.id,
            },
            lines,
            class: 0,
            key: component.name.to_ascii_lowercase(),
            selected_current: true,
        });
    }
    values.devices = Arc::new(devices);
    values
}

/// Whether the canvas's net highlight is on the net the drawing calls
/// `net_name`: its badge then belongs to the selection.
fn editor_net_is_highlighted(state: &BadgeFacts<'_>, net_name: &str) -> bool {
    let highlight = &state.model.schematic.session.editor.net_highlight;
    highlight.active
        && highlight
            .selected_net_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(net_name))
}

/// The engine's name for `component` at the occurrence being edited: the
/// element the engine knows on the top sheet, the dotted instance path below
/// it. A run names every device that way, so a bare name below the root would
/// read the values of the top sheet's device of that name, or of none.
pub(crate) fn device_engine_name(
    model: &Model,
    component: &crate::state::Component,
) -> Option<String> {
    model
        .workspace
        .content
        .occurrence_path()
        .engine_name_for(&component.engine_element_name())
        .ok()
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    #[cfg(test)]
    use crate::state::ViewType;
    use crate::state::{
        AnalysisResult, AnalysisType, Component, ComponentType, DcOpResult, Junction,
        OperatingPointValue, SimulationRun,
    };
    #[cfg(test)]
    use crate::state::{CellViewRef, Wire};
    use crate::workbench::design::test_host::DesignTestHost;
    #[cfg(test)]
    use crate::workbench::design::test_host::{canvas_facts, canvas_parts};
    use std::collections::HashMap;

    /// Two conductor groups with no wire between them, each carrying the same
    /// supply rail's symbol. The netlister joins them into one node; a canvas
    /// that traced the drawing itself would see two.
    #[cfg(test)]
    fn separated_same_name_groups() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::segment(11, Point::new(0, 0), Point::new(40, 0)));
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::segment(12, Point::new(0, 100), Point::new(40, 100)));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(crate::state::NetLabel::supply(
                21,
                Point::new(20, 0),
                "VDD",
                rspice_design::schematic::net_label::SupplyGlyph::Bar,
            ));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(crate::state::NetLabel::supply(
                22,
                Point::new(20, 100),
                "VDD",
                rspice_design::schematic::net_label::SupplyGlyph::Bar,
            ));
        state.sync_active_schematic_to_workspace();
        state
    }

    /// Net-class colouring paints a conductor by the node the deck emits for
    /// it, so one name across two drawn groups is one colour.
    #[test]
    fn separated_groups_one_name_joins_take_one_net_colour() {
        let state = separated_same_name_groups();
        let colors = net_class_colors(
            &egui::Context::default(),
            &canvas_facts(&state),
            &crate::ui::palette::INSTRUMENT_DARK,
        );
        assert!(
            colors.contains_key(&11),
            "an authored conductor carries a class colour"
        );
        assert_eq!(
            colors.get(&11),
            colors.get(&12),
            "two groups the deck solves as one node must read as one net"
        );
    }

    /// The differential guard: no electrical net may be painted in more than
    /// one colour, which is what a second connectivity owner on the canvas
    /// would immediately produce.
    #[test]
    fn no_net_the_deck_solves_is_split_across_colours() {
        let state = separated_same_name_groups();
        let colors = net_class_colors(
            &egui::Context::default(),
            &canvas_facts(&state),
            &crate::ui::palette::INSTRUMENT_DARK,
        );
        let connectivity =
            rspice_design::connectivity::extract_with_hierarchy(&state.model.schematic, None);
        for net in &connectivity.nets {
            let mut painted = net.wires.iter().map(|id| colors.get(id).copied());
            let first = painted.next();
            assert!(
                painted.all(|color| Some(color) == first),
                "net {} is painted in more than one colour",
                net.spice_name()
            );
        }
    }

    /// A probe on nothing is "not connected", in the faint tone; a probe on
    /// a signal waits for its run; a red "unavailable" is only ever what a
    /// run's receipt said, and it carries the run's reason.
    #[test]
    fn probe_visual_state_separates_not_connected_from_what_a_run_could_not_produce() {
        let mut probe =
            crate::state::SchematicProbe::new(1, Point::origin(), "P1", None).expect("probe");
        let mut statuses = ProbeMaterializationStatuses::default();
        assert_eq!(
            probe_visual_status(&probe, &statuses),
            ProbeVisualStatus::NotConnected
        );

        probe.reference = "V(out)".to_owned();
        probe.source_expression = Some("V(out)".to_owned());
        let output = crate::product::SavedOutputId::new();
        probe.bind_saved_output(crate::product::SimulationPlanId::new(), output);
        assert_eq!(
            probe_visual_status(&probe, &statuses),
            ProbeVisualStatus::Pending
        );

        statuses.by_expression.insert(
            normalized_probe_expression("V(out)"),
            ProbeVisualStatus::Materialized,
        );
        assert_eq!(
            probe_visual_status(&probe, &statuses),
            ProbeVisualStatus::Materialized,
            "cross-plan synthesized output receipts resolve by stable electrical identity"
        );

        statuses.stranded = std::sync::Arc::new([probe.id].into_iter().collect());
        assert_eq!(
            probe_visual_status(&probe, &statuses),
            ProbeVisualStatus::NotConnected,
            "a probe whose wire is gone measures nothing, whatever the last run held"
        );
        statuses.stranded = StrandedProbes::default();

        statuses
            .by_output_id
            .insert(output, ProbeVisualStatus::Unavailable);
        statuses
            .unavailable_by_output_id
            .insert(output, "the run has no node out".to_owned());
        assert_eq!(
            probe_visual_status(&probe, &statuses),
            ProbeVisualStatus::Unavailable
        );
        assert_eq!(
            probe_unavailable_reason(&probe, &statuses),
            Some("the run has no node out")
        );

        probe.enabled = false;
        assert_eq!(
            probe_visual_status(&probe, &statuses),
            ProbeVisualStatus::Disabled
        );
    }

    pub fn state_with_operating_point() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        let mut component = Component::new(1, ComponentType::VoltageSource, Point::new(40, 30));
        component.name = "VBIAS".to_owned();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(component);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(1);

        let point = Point::new(20, 10);
        state
            .model
            .schematic
            .document_mut_for_test()
            .junctions
            .push(Junction::new(2, point));
        state.model.simulation.source.cross_probe.update(
            state.model.workspace.content.active_view.clone(),
            HashMap::from([(point, "out".to_owned())]),
            HashMap::from([("out".to_owned(), vec![Point::new(30, 10), point])]),
            HashMap::new(),
            state.model.schematic.topology_version(),
        );
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::DcOp, "OP").with_dc_op(DcOpResult {
                node_voltages: vec![OperatingPointValue {
                    name: "V(out)".to_owned(),
                    value: 1.25,
                    unit: "V".to_owned(),
                }],
                branch_currents: vec![OperatingPointValue {
                    name: "I(vbias)".to_owned(),
                    value: 2.0e-3,
                    unit: "A".to_owned(),
                }],
                power_dissipation: Vec::new(),
                power: None,
            }),
        );
        state.model.simulation.retained.runs.insert(0, run);
        state.model.simulation.place_shown_run(Some(0));
        state.model.simulation.view.active_analysis_idx = Some(0);
        state
    }

    /// A badge's text, its lines joined.
    pub fn text(annotation: &OperatingPointCanvasAnnotation) -> String {
        annotation.lines.join(" · ")
    }

    /// An unnamed net's badge carries its name and value at the net's
    /// representative point, in the lowest class; the selected device's
    /// current is a block of its own on that instance, in class 0.
    #[test]
    fn operating_point_policy_maps_latest_values_to_exact_schematic_points() {
        let state = state_with_operating_point();
        let annotations = operating_point_annotations(&canvas_facts(&state));

        assert_eq!(annotations.len(), 2);
        assert_eq!(
            annotations[0].subject,
            BadgeSubject::Net {
                anchor: Point::new(20, 10),
                label: None,
                wires: Vec::new(),
            }
        );
        assert!(
            text(&annotations[0]).starts_with("out 1.25"),
            "{annotations:?}"
        );
        assert_eq!(annotations[0].class, 3);
        assert_eq!(
            annotations[1].subject,
            BadgeSubject::Device { component: 1 }
        );
        assert!(annotations[1].selected_current);
        assert_eq!(annotations[1].class, 0);
    }

    /// Selecting a wire selects its net: the net's voltage then stands with
    /// the selection, whatever is in its way. Wires of two nets do not.
    #[test]
    fn a_net_whose_wire_is_selected_shows_its_voltage() {
        let mut state = state_with_operating_point();
        let out = state
            .model
            .schematic
            .add_wire(vec![Point::new(20, 10), Point::new(40, 10)])
            .expect("a wire");
        state.model.simulation.source.cross_probe.update(
            state.model.workspace.content.active_view.clone(),
            HashMap::from([(Point::new(20, 10), "out".to_owned())]),
            HashMap::from([("out".to_owned(), vec![Point::new(20, 10)])]),
            HashMap::new(),
            state.model.schematic.topology_version(),
        );
        let class = |state: &DesignTestHost| {
            operating_point_annotations(&canvas_facts(state))
                .into_iter()
                .find(|badge| matches!(badge.subject, BadgeSubject::Net { .. }))
                .map(|badge| badge.class)
        };
        assert_eq!(class(&state), Some(3));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .insert(out);
        assert_eq!(class(&state), Some(0));
    }

    /// A net named by a label on the sheet shows its value only, set right
    /// after the label, in the named-net class.
    #[test]
    fn a_named_net_badge_shows_the_value_after_its_label() {
        let mut state = state_with_operating_point();
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(crate::state::NetLabel::new(9, Point::new(20, 10), "OUT"));
        let annotations = operating_point_annotations(&canvas_facts(&state));
        assert_eq!(
            annotations[0].subject,
            BadgeSubject::Net {
                anchor: Point::new(20, 10),
                label: Some(9),
                wires: Vec::new(),
            }
        );
        assert_eq!(annotations[0].lines, vec!["1.25 V".to_owned()]);
        assert_eq!(annotations[0].class, 1);
    }

    /// A supply symbol `VDD` and a label `VDD` show the same letters and name
    /// two nets. Each voltage stands by the one on its own net.
    #[test]
    fn a_voltage_stands_by_the_label_on_its_net_and_not_by_its_letters() {
        use crate::state::OperatingPointValue;
        use rspice_design::schematic::net_label::{NetLabelKind, SupplyGlyph};

        let mut state = state_with_operating_point();
        let (labelled, supply) = (Point::new(20, 10), Point::new(200, 10));
        let mut symbol = crate::state::NetLabel::new(9, supply, "VDD");
        symbol.kind = NetLabelKind::supply(SupplyGlyph::Bar);
        let plain = crate::state::NetLabel::new(12, labelled, "VDD");
        state.model.schematic.document_mut_for_test().net_labels = vec![symbol, plain];
        state
            .model
            .schematic
            .add_wire(vec![supply, Point::new(260, 10)])
            .expect("a wire");
        let nets = [(labelled, "VDD"), (supply, "VDD!")];
        state.model.simulation.source.cross_probe.update(
            state.model.workspace.content.active_view.clone(),
            nets.iter()
                .map(|(at, net)| (*at, (*net).to_owned()))
                .collect(),
            nets.iter()
                .map(|(at, net)| ((*net).to_owned(), vec![*at]))
                .collect(),
            HashMap::new(),
            state.model.schematic.topology_version(),
        );
        let solved = &mut state.model.simulation.retained.runs[0].analyses[0];
        let solved = solved.dc_op.as_mut().expect("fixture dc op");
        solved.node_voltages = [("V(vdd)", 0.0), ("V(vdd!)", 5.0)]
            .map(|(name, value)| OperatingPointValue {
                name: name.to_owned(),
                value,
                unit: "V".to_owned(),
            })
            .to_vec();

        let mut shown = operating_point_annotations(&canvas_facts(&state))
            .into_iter()
            .filter_map(|badge| match badge.subject {
                BadgeSubject::Net { label, .. } => Some((label, badge.lines.join(" "))),
                BadgeSubject::Device { .. } => None,
            })
            .collect::<Vec<_>>();
        shown.sort();
        assert_eq!(
            shown,
            [(Some(9), "5 V".to_owned()), (Some(12), "0 V".to_owned())]
        );
    }

    /// An unnamed net's badge names it as the drawing does, `net1` as the
    /// navigator and a probe flag spell it, not as the engine folds it.
    #[test]
    fn an_unnamed_net_badge_names_the_net_as_the_drawing_does() {
        let mut state = state_with_operating_point();
        let point = Point::new(20, 10);
        state.model.simulation.source.cross_probe.update(
            state.model.workspace.content.active_view.clone(),
            HashMap::from([(point, "net1".to_owned())]),
            HashMap::from([("net1".to_owned(), vec![point])]),
            HashMap::new(),
            state.model.schematic.topology_version(),
        );
        let voltage = &mut state.model.simulation.retained.runs[0].analyses[0]
            .dc_op
            .as_mut()
            .expect("fixture dc op")
            .node_voltages[0];
        voltage.name = "V(NET1)".to_owned();
        voltage.value = 5.0;

        let annotations = operating_point_annotations(&canvas_facts(&state));
        assert_eq!(annotations[0].lines, ["net1 5 V"], "{annotations:?}");
    }

    /// The canvas renders a solved name through the same boundary every other
    /// results surface does, and a bus bit reads `V(DATA[3])` there because
    /// the cross-probe map can be asked for the deck's own `#` spelling: the
    /// leaf grammar admits it, so the bit carries an engine name like any
    /// scalar.
    #[test]
    fn a_vector_bit_leaf_carries_an_engine_name_like_any_scalar() {
        let mut state = state_with_operating_point();
        let scalar = Point::new(20, 10);
        let bit = Point::new(20, 30);
        state.model.simulation.source.cross_probe.update(
            state.model.workspace.content.active_view.clone(),
            HashMap::from([(scalar, "OUT".to_owned()), (bit, "DATA#3".to_owned())]),
            HashMap::from([
                ("OUT".to_owned(), vec![scalar]),
                ("DATA#3".to_owned(), vec![bit]),
            ]),
            HashMap::new(),
            state.model.schematic.topology_version(),
        );

        assert_eq!(
            state.model.simulation.source.cross_probe.engine_name("OUT"),
            Some("out")
        );
        assert_eq!(
            state
                .model
                .simulation
                .source
                .cross_probe
                .engine_name("DATA#3"),
            Some("data#3"),
            "the deck's bus-bit spelling resolves to an engine name"
        );
    }

    #[test]
    fn hidden_or_voltage_only_policy_enforces_annotation_detail() {
        let mut state = state_with_operating_point();
        state.design.schematic_visibility.back_annotation =
            SchematicBackAnnotationContent::VoltagesOnly;
        assert_eq!(operating_point_annotations(&canvas_facts(&state)).len(), 1);

        state.design.schematic_visibility.annotations = SchematicAnnotationVisibility::Hidden;
        assert!(operating_point_annotations(&canvas_facts(&state)).is_empty());
    }

    #[test]
    fn power_detail_is_rendered_only_when_the_session_requests_it() {
        let mut state = state_with_operating_point();
        state.model.simulation.retained.runs[0].analyses[0]
            .dc_op
            .as_mut()
            .expect("fixture dc op")
            .power_dissipation
            .push(OperatingPointValue {
                name: "P(vbias)".to_owned(),
                value: 2.5e-3,
                unit: "W".to_owned(),
            });
        state.design.schematic_visibility.back_annotation =
            SchematicBackAnnotationContent::VoltagesCurrentsAndPower;

        let annotations = operating_point_annotations(&canvas_facts(&state));

        assert!(text(&annotations[1]).contains("P(vbias)"));
        assert!(text(&annotations[1]).ends_with('W'));
        assert_eq!(
            annotations[1].lines.len(),
            2,
            "current and power, one a line"
        );
    }

    /// The operating-point fixture with `VBIAS` selected and its device
    /// operating point retained as `entry`.
    #[cfg(test)]
    fn state_with_selected_device_op(entry: rspice_core::circuit::DeviceOpEntry) -> DesignTestHost {
        use crate::state::*;

        let mut state = state_with_operating_point();
        let analysis = &mut state.model.simulation.retained.runs[0].analyses[0];
        analysis.result_payload = Some(AnalysisResultPayload::OperatingPoint {
            temperature_mode: OperatingPointTemperatureEvidence::RunSet,
            temperature_celsius: 27.0,
            initial_guess: OperatingPointInitialGuessEvidence::Automatic,
            node_initialization: OperatingPointNodeInitializationEvidence::UseIcAndNodeset,
            homotopy: OperatingPointHomotopyEvidence::Adaptive,
            annotation: OperatingPointAnnotationEvidence::VoltagesAndDeviceOp,
            device_detail: OperatingPointDeviceDetailEvidence::SelectedAndViolations,
            save_device_op: OperatingPointSaveDeviceEvidence::Enabled,
            accuracy: OperatingPointAccuracyEvidence::Balanced,
            selected_devices: vec!["VBIAS".to_owned()],
            violation_devices: Vec::new(),
            violation_source_content_digest: None,
            validated_startup_directives: 0,
            mna_node_names: vec!["OUT".to_owned()],
            mna_branch_names: vec!["VBIAS".to_owned()],
            mna_solution: vec![1.25, 2.0e-3],
            effective_source_content_digest: None,
            previous_state: None,
            run_point_index: 0,
            run_point_count: 1,
            run_point_sections: String::new(),
            run_point_supply_voltage: None,
            run_point_nominal_supply_voltage: None,
        });
        analysis.device_op = Some(rspice_core::circuit::DeviceOpReport {
            entries: vec![entry],
        });
        state
    }

    #[test]
    fn retained_device_op_mode_annotates_only_selected_authoritative_devices() {
        let state = state_with_selected_device_op(rspice_core::circuit::DeviceOpEntry {
            name: "VBIAS".to_owned(),
            device_kind: "SOURCE",
            region: None,
            params: vec![("id", 2.0e-3)],
            module: None,
        });

        let annotations = operating_point_annotations(&canvas_facts(&state));
        assert_eq!(annotations.len(), 2, "voltage plus selected device OP");
        assert!(text(&annotations[1]).contains("VBIAS [SOURCE]"));
        assert!(text(&annotations[1]).contains("id=2mA"));
    }

    /// A selected analysis that solved no operating point shows the one its
    /// run solved beside it; a run that solved none shows the solution its
    /// transient started from, at the first time point, on the default
    /// display, rather than nothing.
    #[test]
    fn badges_fall_back_to_the_runs_operating_point_then_the_transients_start() {
        let mut state = state_with_operating_point();
        let read = |state: &DesignTestHost| {
            operating_point_annotations(&canvas_facts(state))
                .iter()
                .map(text)
                .collect::<Vec<_>>()
        };
        state.model.simulation.retained.runs[0].add_analysis(AnalysisResult::new(
            2,
            AnalysisType::Ac,
            "AC",
        ));
        state.model.simulation.view.active_analysis_idx = Some(1);
        assert_eq!(read(&state), ["out 1.25 V", "I(vbias) = 2 mA"]);

        state.model.simulation.retained.runs[0].analyses = vec![
            AnalysisResult::new(3, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                crate::state::RetainedTrace::new(
                    "V(out)",
                    vec![0.0, 1.0e-3],
                    vec![0.5, 3.0],
                    "#ffbd2e",
                ),
                crate::state::RetainedTrace::new(
                    "I(vbias)",
                    vec![0.0, 1.0e-3],
                    vec![-1.0e-3, -3.0e-3],
                    "#4fc1ff",
                ),
            ]),
        ];
        state.model.simulation.view.active_analysis_idx = Some(0);
        assert_eq!(
            state.design.schematic_visibility.annotations,
            SchematicAnnotationVisibility::OperatingPoint
        );
        assert_eq!(read(&state), ["out 500 mV", "I(vbias) = -1 mA"]);
    }

    /// A device with a region and three parameters shows the power the
    /// display options ask for within the badge's four lines, right after
    /// who it is, and its identity stays on one line.
    #[test]
    fn a_device_badge_shows_its_power_before_its_parameters() {
        let mut state = state_with_selected_device_op(rspice_core::circuit::DeviceOpEntry {
            name: "VBIAS".to_owned(),
            device_kind: "SOURCE",
            region: Some("saturation"),
            params: vec![("id", 2.0e-3), ("gm", 1.0e-3), ("vdsat", 0.2)],
            module: None,
        });
        state.model.simulation.retained.runs[0].analyses[0]
            .dc_op
            .as_mut()
            .expect("fixture dc op")
            .power_dissipation
            .push(OperatingPointValue {
                name: "P(vbias)".to_owned(),
                value: 2.5e-3,
                unit: "W".to_owned(),
            });
        state.design.schematic_visibility.back_annotation =
            SchematicBackAnnotationContent::VoltagesCurrentsAndPower;

        let annotations = operating_point_annotations(&canvas_facts(&state));
        let lines = &annotations[1].lines;
        let identity = lines
            .iter()
            .position(|line| line == "VBIAS [SOURCE \u{b7} saturation]")
            .expect("the identity is one line");
        let power = lines
            .iter()
            .position(|line| line.starts_with("P(vbias) = "))
            .expect("the power line is drawn");
        assert_eq!(power, identity + 1, "power follows the identity: {lines:?}");
        assert!(power < 4, "within the badge's four lines: {lines:?}");
    }

    /// A part inside a block shows what the run solved for it there, never
    /// the values of the top sheet's part of the same name.
    #[test]
    fn a_part_inside_a_block_shows_its_own_values() {
        use rspice_core::circuit::DeviceOpEntry;
        use rspice_simulation::netlist_gen::{MasterCrossProbe, SheetNetGeometry};

        let entry = |name: &str, id: f64| DeviceOpEntry {
            name: name.to_owned(),
            device_kind: "SOURCE",
            region: None,
            params: vec![("id", id)],
            module: None,
        };
        let mut state = state_with_selected_device_op(entry("VBIAS", 2.0e-3));
        state.design.schematic_visibility.back_annotation =
            SchematicBackAnnotationContent::VoltagesCurrentsAndPower;
        let master = CellViewRef::new("user", "amp", "schematic");
        let topology = state.model.schematic.topology_version();
        let top = state.model.workspace.content.active_view.clone();
        let top_sheet = SheetNetGeometry {
            point_to_net: HashMap::from([(Point::new(20, 10), "out".to_owned())]),
            ..Default::default()
        };
        state.model.simulation.source.cross_probe.install(
            top,
            HashMap::from([(None, top_sheet)]),
            topology,
            vec![MasterCrossProbe {
                reference: master.clone(),
                sheets: HashMap::from([(None, Default::default())]),
                topology_version: topology,
            }],
        );
        let analysis = &mut state.model.simulation.retained.runs[0].analyses[0];
        let power = |name: &str, value: f64| OperatingPointValue {
            name: name.to_owned(),
            value,
            unit: "W".to_owned(),
        };
        analysis
            .dc_op
            .as_mut()
            .expect("an operating point")
            .power_dissipation = vec![power("P(vbias)", 2.5e-3), power("P(x1.vbias)", 7.5e-3)];
        analysis
            .device_op
            .as_mut()
            .expect("a device report")
            .entries
            .push(entry("X1.VBIAS", 6.0e-3));
        state
            .model
            .workspace
            .descend_into("X1".to_owned(), master, ViewType::Schematic);

        let shown = operating_point_annotations(&canvas_facts(&state));
        let [part] = shown.as_slice() else {
            panic!("the block's part alone is annotated");
        };
        let lines = text(part);
        assert!(lines.contains("P(x1.vbias) = 7.5 mW"), "{lines}");
        assert!(lines.contains("X1.VBIAS"), "{lines}");
        assert!(lines.contains("id=6mA"), "{lines}");
    }

    /// One prepared run that emitted `amp` at `/X1` and `/X2`.
    #[cfg(test)]
    fn receipt_for_two_occurrences(master: &CellViewRef) -> crate::state::PreparedRunReceipt {
        use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision, SimulationPlanId};
        use crate::state::{
            AnalysisResultSourceDomain, HierarchyMapRow, PreparedRunReceipt,
            PreparedRunTaskReceipt, PreparedSourceCheckReceipt,
        };

        let digest = |byte: u8| ContentDigest::from_bytes([byte; 32]);
        PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
            source_domain: AnalysisResultSourceDomain::SimulationPlan,
            simulation_plan_id: Some(SimulationPlanId::new()),
            project_revision: ObjectRevision::INITIAL,
            prepared_snapshot_digest: digest(0x31),
            source_content_digest: digest(0x32),
            source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(digest(0x33)),
            project_model_sources: Vec::new(),
            specifications: Vec::new(),
            specification_policy:
                rspice_results::specification::PreparedSpecificationPolicy::default(),
            tasks: vec![
                PreparedRunTaskReceipt::new(
                    AnalysisInstanceId::new(),
                    ObjectRevision::INITIAL,
                    Vec::new(),
                    0,
                    digest(0x34),
                )
                .expect("valid task receipt"),
            ],
        })
        .expect("valid plan receipt")
        .with_hierarchy_map(vec![
            HierarchyMapRow::new("/X1", "amp_1", "X1", master.clone()).expect("first instance"),
            HierarchyMapRow::new("/X2", "amp_1", "X2", master.clone()).expect("second instance"),
        ])
        .expect("distinct occurrences seal")
    }

    /// The paint path is handed the active tab's occurrence and no other's.
    ///
    /// Two instances of one master share every point on the drawing and not one
    /// signal name, so the node the engine solved as `x1.n1` may reach the
    /// drawing only on the tab opened at `/X1` — never at the design root and
    /// never at `/X2`. The descended tab reads the block's own drawing, never
    /// the design root's points under the same net name.
    #[test]
    fn the_annotation_path_reads_only_the_active_occurrences_mappings() {
        use crate::state::InstancePath;
        use rspice_simulation::netlist_gen::{MasterCrossProbe, SheetNetGeometry};

        let one_net = |point: Point| SheetNetGeometry {
            point_to_net: HashMap::from([(point, "n1".to_owned())]),
            net_to_points: HashMap::from([("n1".to_owned(), vec![point])]),
            net_segments: HashMap::new(),
        };
        let master = CellViewRef::new("user", "amp", "schematic");
        let point = Point::new(10, 20);
        let root_point = Point::new(30, 40);
        let mut state = DesignTestHost::default();
        let top = state.model.workspace.content.active_view.clone();
        let topology = state.model.schematic.topology_version();
        state.model.simulation.source.cross_probe.install(
            top,
            HashMap::from([(None, one_net(root_point))]),
            topology,
            vec![MasterCrossProbe {
                reference: master.clone(),
                sheets: HashMap::from([(None, one_net(point))]),
                topology_version: topology,
            }],
        );

        let unprepared = occurrence_cross_probe_index(&canvas_facts(&state).badges());
        assert!(
            unprepared.is_none(),
            "a run with no prepared receipt names no occurrence"
        );
        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), unprepared.as_ref(), "n1"),
            Some(&vec![root_point]),
            "the retained map is the design root's own reading"
        );
        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), unprepared.as_ref(), "x1.n1"),
            None,
            "another occurrence's node must not reach the root drawing"
        );

        let run = SimulationRun::new_prepared(1, receipt_for_two_occurrences(&master));
        state.model.simulation.retained.runs.insert(0, run);
        state.model.simulation.place_shown_run(Some(0));
        let index = occurrence_cross_probe_index(&canvas_facts(&state).badges())
            .expect("a prepared run names its map");
        assert_eq!(index.for_occurrence(&InstancePath::root()).len(), 1);
        assert_eq!(
            index
                .for_occurrence(&InstancePath::parse("/X1").expect("first path"))
                .len(),
            1
        );

        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), Some(&index), "n1"),
            Some(&vec![root_point]),
            "the root tab reads the root's own spelling"
        );
        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), Some(&index), "x1.n1"),
            None,
            "an occurrence's node must not reach the tab opened at the root"
        );

        state
            .model
            .workspace
            .descend_into("X1".to_owned(), master.clone(), ViewType::Schematic);
        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), Some(&index), "x1.n1"),
            Some(&vec![point]),
            "the descended tab reads its own occurrence on the block's drawing"
        );
        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), Some(&index), "x2.n1"),
            None,
            "a sibling occurrence of the same master is a different node"
        );
        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), Some(&index), "n1"),
            None,
            "the root's spelling names no node inside a descended occurrence"
        );

        assert_eq!(
            occurrence_net_points(&canvas_facts(&state).badges(), None, "n1"),
            None,
            "a descended tab with no receipt borrows nothing from the root"
        );
    }

    /// Each sheet shows its own nets' voltages and no other sheet's, even
    /// where two sheets draw a conductor at the same coordinates.
    #[test]
    fn each_sheet_annotates_only_the_nets_it_draws() {
        use crate::schematic::view::frame_cost::two_sheet_operating_point;

        let badges = |state: &DesignTestHost| {
            operating_point_annotations(&canvas_facts(state))
                .into_iter()
                .filter_map(|annotation| match annotation.subject {
                    BadgeSubject::Net { anchor, .. } => Some((anchor, annotation.key)),
                    BadgeSubject::Device { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        let anchors = |badges: &[(Point, String)], net: &str| {
            badges
                .iter()
                .filter(|(_, key)| key == net)
                .map(|(anchor, _)| *anchor)
                .collect::<Vec<_>>()
        };

        let first = badges(&two_sheet_operating_point(false));
        assert_eq!(anchors(&first, "vout"), vec![Point::new(100, 0)]);
        assert!(anchors(&first, "bias").is_empty(), "{first:?}");

        let second = badges(&two_sheet_operating_point(true));
        assert_eq!(
            anchors(&second, "bias"),
            vec![Point::new(100, 0)],
            "Sheet 2's own net is annotated where Sheet 2 draws it: {second:?}"
        );
        assert!(
            anchors(&second, "vout").is_empty(),
            "Sheet 1's voltage is not painted on Sheet 2's wire: {second:?}"
        );
    }

    /// A page of each sheet letters the values the canvas letters on it,
    /// whichever sheet is in front.
    #[test]
    fn a_page_reads_its_own_sheets_values_whichever_is_in_front() {
        use crate::schematic::view::frame_cost::two_sheet_operating_point;

        for second_in_front in [false, true] {
            let state = two_sheet_operating_point(second_in_front);
            let facts = canvas_facts(&state);
            let sheets: Vec<Option<SheetId>> =
                super::super::sheet_visibility::active_sheet_catalog(&state)
                    .expect("two sheets")
                    .sheets()
                    .iter()
                    .map(|sheet| Some(sheet.id()))
                    .collect();
            let pages = sheet_values(facts.design, facts.model, None, &sheets);
            let lettered: Vec<Vec<&str>> = pages
                .iter()
                .map(|page| {
                    let mut names: Vec<&str> = page
                        .values
                        .iter()
                        .filter_map(|value| value.text.split(' ').next())
                        .collect();
                    names.sort_unstable();
                    names
                })
                .collect();
            assert_eq!(lettered.len(), 2);
            assert!(
                lettered[0]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case("vout"))
                    && !lettered[0]
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case("bias")),
                "{lettered:?}"
            );
            assert!(
                lettered[1]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case("bias"))
                    && !lettered[1]
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case("vout")),
                "{lettered:?}"
            );
        }
    }

    /// A steady frame reuses the held badges; a value changed in place is
    /// never painted stale.
    #[test]
    fn voltage_badges_are_held_until_their_values_change() {
        use crate::schematic::view::frame_cost::two_sheet_operating_point;

        let mut state = two_sheet_operating_point(false);
        let held = |state: &DesignTestHost| {
            let facts = canvas_facts(state).badges();
            let key = values_key(&facts, value_source(&facts).expect("badges are shown"));
            let memo = &state.model.schematic.session.operating_point_badges;
            memo.current(&key).map(Arc::clone)
        };
        assert!(held(&state).is_none());
        refresh_solved_values(&mut canvas_parts(&mut state), 1.0, 1.0);
        let first = held(&state).expect("a refresh holds the badges");
        refresh_solved_values(&mut canvas_parts(&mut state), 1.0, 1.0);
        assert!(
            std::sync::Arc::ptr_eq(&first, &held(&state).expect("still held")),
            "a steady frame reads nothing again"
        );

        state.model.simulation.retained.runs[0].analyses[0]
            .dc_op
            .as_mut()
            .expect("fixture dc op")
            .node_voltages[0]
            .value = 1.75;
        assert!(held(&state).is_none(), "a value replaced in place misses");
        let painted = operating_point_annotations(&canvas_facts(&state));
        assert!(
            painted
                .iter()
                .any(|badge| badge.key == "vout" && text(badge).contains("1.75 V")),
            "{painted:?}"
        );
        refresh_solved_values(&mut canvas_parts(&mut state), 1.0, 1.0);
        assert!(!std::sync::Arc::ptr_eq(
            &first,
            &held(&state).expect("held again")
        ));
    }

    /// Every grid step of a drag read the nets of the whole design again for
    /// the values beside them. They stand still until the drop, and are then
    /// read at once, so that none stays on a net the move has changed.
    #[test]
    fn a_drag_leaves_the_values_standing_until_its_drop() {
        use crate::schematic::view::frame_cost::two_sheet_operating_point;

        const FAR_OUT: f32 = 0.01;
        let mut state = two_sheet_operating_point(false);
        let nets = |state: &mut DesignTestHost, zoom: f32| {
            refresh_solved_values(&mut canvas_parts(state), zoom, 1.0);
            let memo = &state.model.schematic.session.operating_point_badges;
            memo.shown().map(|shown| Arc::clone(&shown.nets))
        };
        let step = |state: &mut DesignTestHost, id: u64| {
            let label = crate::state::NetLabel::new(id, Point::new(150, 0), "OUT");
            let document = state.model.schematic.document_mut_for_test();
            document.net_labels.push(label);
            state.model.schematic.bump_topology_version();
        };
        state.model.schematic.init_undo_history();
        let first = nets(&mut state, 1.0).expect("the values are lettered");

        state.model.schematic.begin_operation("drag");
        step(&mut state, 9001);
        let dragged = nets(&mut state, 1.0).expect("the values stand");
        assert!(Arc::ptr_eq(&first, &dragged), "a step reads no net");
        assert!(state.model.schematic.end_operation());
        let dropped = nets(&mut state, 1.0).expect("the values are lettered");
        assert!(!Arc::ptr_eq(&first, &dropped), "the drop reads them again");

        // Too far out to letter any, an edit leaves them unread; a drag that
        // begins there and is zoomed in on reads them for the drawing as it is.
        step(&mut state, 9002);
        let _ = nets(&mut state, FAR_OUT);
        state.model.schematic.begin_operation("drag");
        let near = nets(&mut state, 1.0).expect("the values are lettered");
        assert!(
            !Arc::ptr_eq(&dropped, &near),
            "not those from before the edit"
        );
        step(&mut state, 9003);
        let stepped = nets(&mut state, 1.0).expect("the values stand");
        assert!(Arc::ptr_eq(&near, &stepped));
    }

    /// Every input the voltage badges are read from moves their key when it
    /// changes on its own.
    #[test]
    fn every_badge_input_moves_the_key() {
        use crate::schematic::view::frame_cost::{
            install_projected_run_geometry, two_sheet_operating_point,
        };

        let key = |state: &DesignTestHost| {
            let analysis = state.model.simulation.active_analysis();
            let source = ValueSource::Solved(analysis.expect("the fixture's analysis"));
            values_key(&canvas_facts(state).badges(), source)
        };
        type Change = (&'static str, fn(&mut DesignTestHost));
        let changes: [Change; 9] = [
            ("solved value", |state| {
                state.model.simulation.retained.runs[0].analyses[0]
                    .dc_op
                    .as_mut()
                    .expect("dc op")
                    .node_voltages[1]
                    .value = 0.9;
            }),
            ("run geometry", |state| {
                install_projected_run_geometry(
                    &mut state.model,
                    HashMap::from([("VOUT".to_owned(), vec![Point::new(100, 0)])]),
                );
            }),
            ("topology", |state| {
                state.model.schematic.bump_topology_version()
            }),
            ("committed content", |state| {
                state.model.schematic.init_undo_history();
                state.model.schematic.begin_operation("label");
                state
                    .model
                    .schematic
                    .document_mut_for_test()
                    .net_labels
                    .push(crate::state::NetLabel::new(9, Point::new(150, 0), "OUT"));
                assert!(state.model.schematic.end_operation());
            }),
            ("another buffer", |state| {
                state.model.workspace.insert_schematic_editor(
                    "work/amp/schematic".to_owned(),
                    crate::state::SchematicState::default(),
                );
            }),
            ("active sheet", |state| {
                let key = state
                    .model
                    .workspace
                    .content
                    .active_schematic_reference()
                    .key();
                let catalog = state
                    .model
                    .workspace
                    .content
                    .design_management
                    .sheet_catalog_mut(&key)
                    .expect("two sheets");
                let second = catalog.sheets()[1].id();
                catalog.set_active(second).expect("sheet 2 opens");
            }),
            ("sheet assignment", |state| {
                let key = state
                    .model
                    .workspace
                    .content
                    .active_schematic_reference()
                    .key();
                let catalog = state
                    .model
                    .workspace
                    .content
                    .design_management
                    .sheet_catalog_mut(&key)
                    .expect("two sheets");
                let second = catalog.sheets()[1].id();
                catalog
                    .assign_objects(catalog.revision(), second, [1])
                    .expect("wire 1 moves to Sheet 2");
            }),
            ("occurrence", |state| {
                state.model.workspace.descend_into(
                    "X1".to_owned(),
                    CellViewRef::new("user", "amp", "schematic"),
                    ViewType::Schematic,
                );
            }),
            ("highlighted net", |state| {
                let highlight = &mut state.model.schematic.session.editor.net_highlight;
                highlight.active = true;
                highlight.selected_net_name = Some("VOUT".to_owned());
            }),
        ];
        for (input, change) in changes {
            let mut state = two_sheet_operating_point(false);
            let before = key(&state);
            change(&mut state);
            assert_ne!(key(&state), before, "{input}");
        }
    }

    #[test]
    fn a_topology_edit_keeps_badges_dimmed_only_where_the_drawing_still_has_them() {
        let mut state = state_with_operating_point();
        assert_eq!(operating_point_annotations(&canvas_facts(&state)).len(), 2);
        assert!(!operating_point_is_stale(&state.model));

        state.model.schematic.bump_topology_version();

        // The drawing no longer has a net OUT (only a junction marked it),
        // so its badge goes; the selected source is still drawn, so its
        // current stays, and every badge left reads as out of date.
        let annotations = operating_point_annotations(&canvas_facts(&state));
        assert_eq!(annotations.len(), 1, "{annotations:?}");
        assert_eq!(
            annotations[0].subject,
            BadgeSubject::Device { component: 1 }
        );
        assert!(operating_point_is_stale(&state.model));
    }

    #[test]
    fn annotations_follow_only_the_explicitly_selected_operating_point() {
        let mut state = state_with_operating_point();
        state.model.simulation.retained.runs[0].add_analysis(
            AnalysisResult::new(2, AnalysisType::DcOp, "OP hot").with_dc_op(DcOpResult {
                node_voltages: vec![OperatingPointValue {
                    name: "V(out)".to_owned(),
                    value: 2.5,
                    unit: "V".to_owned(),
                }],
                branch_currents: vec![OperatingPointValue {
                    name: "I(vbias)".to_owned(),
                    value: 4.0e-3,
                    unit: "A".to_owned(),
                }],
                power_dissipation: Vec::new(),
                power: None,
            }),
        );

        state.model.simulation.view.active_analysis_idx = Some(1);
        let hot = operating_point_annotations(&canvas_facts(&state));
        assert!(text(&hot[0]).contains("2.5"), "{hot:?}");
        assert!(text(&hot[1]).contains("4 mA"), "{hot:?}");

        state.model.simulation.view.active_analysis_idx = Some(0);
        let nominal = operating_point_annotations(&canvas_facts(&state));
        assert!(text(&nominal[0]).contains("1.25"));
        assert!(text(&nominal[1]).contains("2 mA"));
    }
}
