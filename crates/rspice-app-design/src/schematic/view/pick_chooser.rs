//! Choosing among overlapping objects (D1 section 9). A plain click again on
//! the same spot takes the next object under it, and the hover shows which
//! one that will be; a long click on a spot two or more objects claim opens
//! a chooser that lists them in pick order.

use super::{
    DesignState, Model, SchematicSymbolContext,
    parts::{CanvasFacts, CanvasParts, canvas_design_view},
    viewport::Viewport,
};
use crate::state::Point;
use egui::{Context, Id, Pos2, Response};
use rspice_design::connectivity::summary::projection_nets;
use rspice_schematic_editor::requests::{EditorAction, EditorRequest};
use rspice_schematic_editor::view::{
    design_view::object_is_on_active_sheet,
    pick_chooser::{ChooserOutcome, ChooserRow, PickChooser},
    pointer_target::{self, PointerQuery, PointerTarget},
    tool_input::ToolPointerView,
};

/// A repeat click, and a long click, stay within this many points of where
/// they started.
const SAME_SPOT: f32 = 4.0;
/// A press held this long is a long click.
const LONG_CLICK_SECONDS: f64 = 0.5;

/// The last plain click's candidates and which of them it took.
#[derive(Debug, Clone, PartialEq)]
struct PickCycle {
    anchor: Pos2,
    time: f64,
    candidates: Vec<PointerTarget>,
    index: usize,
}

/// A primary press on the canvas that may become a long click.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LongPress {
    origin: Pos2,
    start: f64,
    strayed: bool,
}

fn cycle_id() -> Id {
    Id::new("rspice.schematic.pick_cycle")
}

fn press_id() -> Id {
    Id::new("rspice.schematic.long_press")
}

fn chooser_id() -> Id {
    Id::new("rspice.schematic.pick_chooser.state")
}

/// Every object under `query`, in pick order.
pub(super) fn candidates_at(
    ctx: &Context,
    model: &Model,
    design: &DesignState,
    query: PointerQuery,
    symbol_context: &SchematicSymbolContext,
    viewport: &Viewport,
) -> Vec<PointerTarget> {
    let targets = pointer_target::pointer_targets_all(
        &canvas_design_view(model, design),
        query,
        design.schematic_selection_filter,
        symbol_context,
        ctx,
        viewport,
        || model.sheet_text_variables(),
    );
    super::part_sweep::with_swept_part(
        targets,
        model,
        design,
        symbol_context,
        viewport,
        ctx,
        query.position,
    )
}

/// Which candidate a plain click takes: the next one when it repeats the
/// last plain click on the same spot over the same candidates, after the
/// double-click interval; else the first.
fn cycle_index(
    previous: Option<&PickCycle>,
    position: Pos2,
    time: f64,
    double_click_delay: f64,
    candidates: &[PointerTarget],
) -> usize {
    match previous {
        Some(last)
            if !candidates.is_empty()
                && last.anchor.distance(position) <= SAME_SPOT
                && time - last.time > double_click_delay
                && last.candidates == candidates =>
        {
            (last.index + 1) % candidates.len()
        }
        _ => 0,
    }
}

/// What a click takes. An additive click takes the first object and ends
/// any cycle; a plain click again on the same spot takes the next object.
pub(super) fn click_target(
    ctx: &Context,
    model: &Model,
    design: &DesignState,
    query: PointerQuery,
    symbol_context: &SchematicSymbolContext,
    viewport: &Viewport,
    additive: bool,
) -> Option<PointerTarget> {
    let candidates = candidates_at(ctx, model, design, query, symbol_context, viewport);
    if additive || candidates.is_empty() {
        ctx.data_mut(|data| data.remove::<PickCycle>(cycle_id()));
        return candidates.first().copied();
    }
    let time = ctx.input(|input| input.time);
    let delay = ctx.options(|options| options.input_options.max_double_click_delay);
    let previous = ctx.data(|data| data.get_temp::<PickCycle>(cycle_id()));
    let index = cycle_index(previous.as_ref(), query.position, time, delay, &candidates);
    let target = candidates[index];
    ctx.data_mut(|data| {
        data.insert_temp(
            cycle_id(),
            PickCycle {
                anchor: query.position,
                time,
                candidates,
                index,
            },
        );
    });
    Some(target)
}

/// What the next plain click at the pointer would take when it would cycle,
/// for the hover. A pointer that strays from the last click ends the cycle.
pub(super) fn cycle_hover(ctx: &Context) -> Option<PointerTarget> {
    let cycle = ctx.data(|data| data.get_temp::<PickCycle>(cycle_id()))?;
    let near = ctx
        .pointer_latest_pos()
        .is_some_and(|position| position.distance(cycle.anchor) <= SAME_SPOT);
    if !near {
        ctx.data_mut(|data| data.remove::<PickCycle>(cycle_id()));
        return None;
    }
    if cycle.candidates.len() < 2 || ctx.input(|input| !input.modifiers.is_none()) {
        return None;
    }
    cycle
        .candidates
        .get((cycle.index + 1) % cycle.candidates.len())
        .copied()
}

/// Watch the primary button on the canvas. On the release of a press held
/// at least 500 ms that never strayed 4 pt, return where it was released.
/// Touch has its own long press (the context menu), so it is not watched.
pub(super) fn observe_long_click(response: &Response) -> Option<Pos2> {
    let ctx = &response.ctx;
    let (pressed, released, down, position, time) = ctx.input(|input| {
        (
            input.pointer.primary_pressed(),
            input.pointer.primary_released(),
            input.pointer.primary_down(),
            input.pointer.latest_pos(),
            input.time,
        )
    });
    if pressed {
        let press = (response.hovered() && !pointer_target::canvas_touch_mode(ctx))
            .then_some(position)
            .flatten()
            .map(|origin| LongPress {
                origin,
                start: time,
                strayed: false,
            });
        ctx.data_mut(|data| match press {
            Some(press) => {
                data.insert_temp(press_id(), press);
            }
            None => data.remove::<LongPress>(press_id()),
        });
        return None;
    }
    let mut press = ctx.data(|data| data.get_temp::<LongPress>(press_id()))?;
    let strayed = position.is_none_or(|position| position.distance(press.origin) > SAME_SPOT);
    if down {
        if strayed && !press.strayed {
            press.strayed = true;
            ctx.data_mut(|data| data.insert_temp(press_id(), press));
        }
        return None;
    }
    ctx.data_mut(|data| data.remove::<LongPress>(press_id()));
    (released && !press.strayed && !strayed && time - press.start >= LONG_CLICK_SECONDS)
        .then_some(position)
        .flatten()
}

fn closed_id() -> Id {
    Id::new("rspice.schematic.pick_chooser.closed_pass")
}

/// The open chooser, if any.
pub(super) fn open_chooser(ctx: &Context) -> Option<PickChooser> {
    ctx.data(|data| data.get_temp::<PickChooser>(chooser_id()))
}

/// Whether a canvas click this frame belongs to the chooser: it is open (the
/// long click that opened it), or it closed this frame (a click outside
/// closes it with no change).
pub(super) fn chooser_takes_click(ctx: &Context) -> bool {
    open_chooser(ctx).is_some()
        || ctx.data(|data| data.get_temp::<u64>(closed_id())) == Some(ctx.cumulative_pass_nr())
}

/// Open the chooser over the objects a long click at `position` hits, when
/// two or more do.
pub(super) fn open_chooser_at(
    ctx: &Context,
    state: &CanvasFacts<'_>,
    position: Pos2,
    symbol_context: &SchematicSymbolContext,
    viewport: &Viewport,
) {
    let query = ToolPointerView {
        design: state.design_view(),
        snap_engine: &state.model.schematic.session.editor.snap_engine,
        can_edit: !state.schematic_edit_read_only(),
    }
    .selection_query(viewport, position);
    let candidates = candidates_at(
        ctx,
        state.model,
        state.design,
        query,
        symbol_context,
        viewport,
    );
    if candidates.len() < 2 {
        return;
    }
    let rows = chooser_rows(state.model, &candidates);
    if let Some(chooser) = PickChooser::open(position, rows) {
        ctx.data_mut(|data| {
            data.remove::<PickCycle>(cycle_id());
            data.insert_temp(chooser_id(), chooser);
        });
    }
}

/// Show the open chooser for this frame and apply what the person chose.
/// Runs before the canvas tools, so its keys (arrows, Enter, Esc) never
/// reach them.
pub(super) fn show_chooser(ctx: &Context, state: &mut CanvasParts<'_>) {
    let Some(mut chooser) = open_chooser(ctx) else {
        return;
    };
    let outcome = chooser.show(ctx);
    let (target, additive) = match outcome {
        None => {
            ctx.data_mut(|data| data.insert_temp(chooser_id(), chooser));
            return;
        }
        Some(ChooserOutcome::Dismiss) => (None, false),
        Some(ChooserOutcome::Replace(target)) => (Some(target), false),
        Some(ChooserOutcome::Toggle(target)) => (Some(target), true),
    };
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| {
        data.remove::<PickChooser>(chooser_id());
        data.insert_temp(closed_id(), pass);
    });
    if let Some(target) = target {
        let request = EditorRequest {
            source: super::requests::editor_request_source(state),
            selection: state.model.schematic.session.editor.selection.clone(),
            action: EditorAction::SelectPointer {
                target: Some(target),
                additive,
                alt_held: false,
            },
        };
        super::requests::apply_editor_request(state, request);
    }
}

/// The chooser's rows: each candidate's kind and what the user knows it by,
/// never a database id. A wire reads its net and its length, so two stacked
/// wires of one net still tell apart; a junction the net it joins; a bus its
/// name; a tap the signal it breaks out; a note its first words.
pub(super) fn chooser_rows(model: &Model, candidates: &[PointerTarget]) -> Vec<ChooserRow> {
    let document = model.schematic.document();
    let sheets = model.active_sheet_catalog();
    let on_sheet = |id| object_is_on_active_sheet(sheets, id);
    let nets = candidates
        .iter()
        .any(|target| matches!(target, PointerTarget::Wire(_) | PointerTarget::Junction(_)))
        .then(|| {
            model
                .workspace
                .design_projection(
                    &model.library_manager,
                    &model.workspace.content.active_view,
                    &model.schematic,
                )
                .ok()
                .map(|projection| {
                    projection_nets(
                        model.library_manager.catalog(),
                        &projection,
                        &model.workspace.content.active_view.key(),
                    )
                })
        })
        .flatten();
    let net_of_wire = |id: u64| {
        nets.as_ref().and_then(|nets| {
            nets.iter()
                .find(|net| net.wire_ids.contains(&id))
                .map(|net| net.name.clone())
        })
    };
    candidates
        .iter()
        .map(|&target| {
            let identity = match target {
                PointerTarget::Component(id) => document
                    .components
                    .iter()
                    .find(|component| component.id == id)
                    .map(|component| {
                        if component.name.is_empty() {
                            component.kind.display_name().to_lowercase()
                        } else {
                            component.name.clone()
                        }
                    })
                    .unwrap_or_default(),
                PointerTarget::Wire(id) => {
                    let length = document
                        .wires
                        .iter()
                        .find(|wire| wire.id == id)
                        .map(|wire| millimetres(wire_length(&wire.points)));
                    match (net_of_wire(id), length) {
                        (Some(net), Some(length)) => format!("on {net} \u{b7} {length}"),
                        (Some(net), None) => format!("on {net}"),
                        (None, length) => length.unwrap_or_default(),
                    }
                }
                PointerTarget::Bus(id) => document
                    .buses
                    .iter()
                    .find(|bus| bus.id == id)
                    .and_then(|bus| bus.declaration.as_ref())
                    .map_or_else(|| "unnamed".to_owned(), ToString::to_string),
                PointerTarget::BusTap(id) => document
                    .bus_taps
                    .iter()
                    .find(|tap| tap.id == id)
                    .map(|tap| tap.slice.to_string())
                    .unwrap_or_default(),
                PointerTarget::Junction(point) => document
                    .wires
                    .iter()
                    .filter(|wire| wire.contains_point(point) && on_sheet(wire.id))
                    .find_map(|wire| net_of_wire(wire.id))
                    .map(|net| format!("on {net}"))
                    .unwrap_or_default(),
                PointerTarget::NetLabel(id) => document
                    .net_labels
                    .iter()
                    .find(|label| label.id == id)
                    .map(|label| label.name.clone())
                    .unwrap_or_default(),
                PointerTarget::DesignNote(id) => document
                    .design_notes
                    .iter()
                    .find(|note| note.id == id)
                    .map(|note| first_words(&note.text, note.kind.label()))
                    .unwrap_or_default(),
                PointerTarget::DocumentationShape(id) => document
                    .documentation_shapes
                    .iter()
                    .find(|shape| shape.id == id)
                    .map(|shape| shape.kind().label().to_lowercase())
                    .unwrap_or_default(),
                PointerTarget::Probe(id) => document
                    .probes
                    .iter()
                    .find(|probe| probe.id == id)
                    .map(|probe| probe.reference.clone())
                    .unwrap_or_default(),
            };
            ChooserRow { target, identity }
        })
        .collect()
}

/// A wire's length along its points, in drawing units.
fn wire_length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| {
            let dx = f64::from(pair[1].x) - f64::from(pair[0].x);
            let dy = f64::from(pair[1].y) - f64::from(pair[0].y);
            dx.hypot(dy)
        })
        .sum()
}

/// A length in drawing units as the sheet names it, "12.5 mm".
fn millimetres(units: f64) -> String {
    let millimetres =
        units / rspice_schematic_editor::view::drawing_sheet::DRAWING_SHEET_UNITS_PER_MM;
    let fixed = format!("{millimetres:.2}");
    format!("{} mm", fixed.trim_end_matches('0').trim_end_matches('.'))
}

/// The first line of a note, cut to a chooser row's width; an empty note
/// reads as its kind.
fn first_words(text: &str, kind: &str) -> String {
    const MOST: usize = 28;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty());
    let Some(line) = line else {
        return kind.to_lowercase();
    };
    if line.chars().count() <= MOST {
        return line.to_owned();
    }
    let cut: String = line.chars().take(MOST - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    fn cycle(index: usize) -> PickCycle {
        PickCycle {
            anchor: Pos2::new(100.0, 100.0),
            time: 1.0,
            candidates: vec![
                PointerTarget::Component(2),
                PointerTarget::Component(1),
                PointerTarget::Wire(7),
            ],
            index,
        }
    }

    /// A plain click again on the same spot, after the double-click
    /// interval, takes the next candidate and wraps; a double click, a
    /// click elsewhere, or different candidates start again at the first.
    #[test]
    fn a_repeat_click_on_the_same_spot_cycles_the_candidates() {
        let candidates = cycle(0).candidates;
        let here = Pos2::new(102.0, 103.0);
        assert_eq!(cycle_index(None, here, 2.0, 0.3, &candidates), 0);
        assert_eq!(cycle_index(Some(&cycle(0)), here, 2.0, 0.3, &candidates), 1);
        assert_eq!(cycle_index(Some(&cycle(2)), here, 2.0, 0.3, &candidates), 0);
        assert_eq!(
            cycle_index(Some(&cycle(0)), here, 1.2, 0.3, &candidates),
            0,
            "the second click of a double click does not cycle"
        );
        assert_eq!(
            cycle_index(
                Some(&cycle(0)),
                Pos2::new(105.0, 100.0),
                2.0,
                0.3,
                &candidates
            ),
            0,
            "5 pt away is another spot"
        );
        assert_eq!(
            cycle_index(Some(&cycle(0)), here, 2.0, 0.3, &candidates[..2]),
            0,
            "other candidates start again"
        );
    }

    /// One frame of a 400-pt canvas at `time` with `events`, through the
    /// long-click watcher.
    fn frame(ctx: &Context, time: f64, events: Vec<egui::Event>) -> Option<Pos2> {
        let mut released = None;
        let _ = ctx.run_headless(
            egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                // accessibility-pointer-shim: test-only canvas event harness.
                let response = ui.interact(
                    egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0)),
                    Id::new("canvas"),
                    egui::Sense::click_and_drag(),
                );
                released = observe_long_click(&response);
            },
        );
        released
    }

    fn button(position: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// A press held for `held` seconds, the pointer moving `drift` points
    /// while it is down: what the watcher reports on release.
    fn long_click(held: f64, drift: f32) -> Option<Pos2> {
        let ctx = Context::default();
        let here = Pos2::new(100.0, 100.0);
        frame(&ctx, 0.0, vec![egui::Event::PointerMoved(here)]);
        frame(&ctx, 0.1, vec![button(here, true)]);
        let moved = here + egui::vec2(drift, 0.0);
        frame(
            &ctx,
            0.1 + held / 2.0,
            vec![egui::Event::PointerMoved(moved)],
        );
        frame(
            &ctx,
            0.1 + held,
            vec![egui::Event::PointerMoved(here), button(here, false)],
        )
    }

    /// A press held 500 ms or more that stays within 4 pt is a long click; a
    /// short press, or one that strays and comes back, is not.
    #[test]
    fn a_long_click_is_a_still_press_held_half_a_second() {
        assert_eq!(long_click(0.6, 2.0), Some(Pos2::new(100.0, 100.0)));
        assert_eq!(long_click(1.5, 0.0), Some(Pos2::new(100.0, 100.0)));
        assert_eq!(long_click(0.3, 0.0), None, "a short press is a click");
        assert_eq!(
            long_click(0.6, 6.0),
            None,
            "a press that strayed 6 pt is a drag"
        );
    }
}
