//! The others of a live session on the drawing: what each has selected or is
//! editing, marked in their colour under their name, and their pointers. Whom
//! this window follows has no name here: the status bar says it.
//!
//! This is painted over the canvas in the window and nowhere else, so an
//! export or a print of the drawing holds nothing of it.

use std::collections::{BTreeMap, HashMap, HashSet};

use egui::{Color32, Id, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2, pos2, vec2};
use rspice_schematic_editor::view::scene::{ObjectShape, object_shapes};

use super::{
    CanvasFrame,
    drawing::{ProbeVisualStatus, chain_conductors, paint_conductor},
    frame_symbol_context,
    viewport::Viewport,
    viewport_from_camera,
};
use crate::state::Point;
use crate::ui::people::{Pointers, TAG_HEIGHT, paint_pointer, paint_press, paint_tag, tag_size};
use crate::ui::tokens::Tokens;
use crate::workbench::framework::feature::LivePerson;

/// From an object to the outline around it.
const AROUND: f32 = 7.0;
/// From one person's outline to the next person's around it.
const APART: f32 = 4.0;
const LINE: f32 = 1.6;
const DASH: f32 = 5.0;
const GAP: f32 = 3.0;
/// The band under a wire, which lets the colour of the wire through.
const BAND: f32 = 8.0;
const BAND_OPACITY: f32 = 0.35;
/// What a name gets of a tag at most.
const NAME: f32 = 180.0;
/// A pointer this near to its person's tag needs no name of its own.
const NEAR: f32 = 160.0;

/// The pointers on the drawing under one key.
#[derive(Clone, Default)]
struct OnDrawing {
    view: String,
    pointers: Pointers,
}

/// Paint `people` over the canvas that was drawn in `area`. Their tags stay
/// clear of `covered`.
pub(crate) fn paint_others(
    ui: &Ui,
    canvas: &mut CanvasFrame<'_>,
    area: Rect,
    covered: &[Rect],
    view: &str,
    people: &[LivePerson],
) {
    let id = Id::new("design.live-pointers");
    if people.is_empty() {
        ui.data_mut(|data| data.remove::<OnDrawing>(id));
        return;
    }
    let palette = Tokens::get(ui.ctx()).color;
    let symbols = frame_symbol_context(canvas.model);
    let editor = &canvas.model.schematic.session.editor;
    let viewport = viewport_from_camera(editor.pan, editor.zoom, area, ui.ctx().pixels_per_point());
    let facts = canvas.facts();
    let design = facts.design_view();
    let painter = ui.painter_at(area);

    let shown: HashSet<u64> = (people.iter())
        .flat_map(|person| person.holds.iter().chain(&person.selected))
        .copied()
        .collect();
    let shapes = object_shapes(&design, &symbols, &shown, &|_| {
        ProbeVisualStatus::Materialized
    });
    let mut taken: HashMap<u64, usize> = HashMap::new();
    let mut tags = covered.to_vec();
    let mut tag_of: HashMap<u128, Rect> = HashMap::new();
    for person in people {
        let (line, ink) = person.color.on_canvas(&palette);
        let edits = !person.holds.is_empty();
        let holds: HashSet<u64> = person.holds.iter().copied().collect();
        let mut objects: Vec<u64> = person
            .holds
            .iter()
            .chain(&person.selected)
            .copied()
            .collect();
        objects.sort_unstable();
        objects.dedup();
        // The name belongs on a part before a wire that only goes along.
        let mut first: Option<(bool, Rect)> = None;
        // Wires by how many others have them too, who each widen the band.
        let mut wires: BTreeMap<usize, Vec<&[Point]>> = BTreeMap::new();
        for object in objects {
            let Some(shape) = shapes.get(&object) else {
                continue;
            };
            let inside = taken.entry(object).or_default();
            let others = *inside;
            *inside += 1;
            let bounds = marked(shape, &viewport, APART * others as f32);
            if !area.intersects(bounds) {
                continue;
            }
            let wire = match shape {
                ObjectShape::Box(..) => {
                    paint_box(&painter, bounds, line, holds.contains(&object));
                    false
                }
                ObjectShape::Line(points) => {
                    wires.entry(others).or_default().push(points);
                    true
                }
            };
            let place = |(wire, bounds): (bool, Rect)| (wire, bounds.top(), bounds.left());
            let here = (wire, bounds);
            if first.is_none_or(|other| place(here) < place(other)) {
                first = Some(here);
            }
        }
        for (others, wires) in wires {
            let width = BAND + 2.0 * APART * others as f32;
            let stroke = Stroke::new(width, line.gamma_multiply(BAND_OPACITY));
            // Wires that meet in a corner share one band, which has neither a
            // notch nor a brighter spot there.
            for way in chain_conductors(wires) {
                paint_conductor(&painter, on_screen(&way, &viewport), stroke);
            }
        }
        if let Some((_, bounds)) = first
            && !person.followed
        {
            let words = tag_words(ui, &person.name, edits);
            let tag = room_for_tag(tag_size(&painter, &words), bounds, area, &tags);
            paint_tag(&painter, tag.min, &words, (line, ink));
            tags.push(tag);
            tag_of.insert(person.window, tag);
        }
    }

    let now = ui.input(|input| input.time);
    let mut there = ui
        .data(|data| data.get_temp::<OnDrawing>(id))
        .filter(|there| there.view == view)
        .unwrap_or_else(|| OnDrawing {
            view: view.to_owned(),
            ..OnDrawing::default()
        });
    let points = people.iter().filter_map(|person| {
        let (x, y, presses) = person.pointer?;
        Some((person.window, vec2(x, y), presses))
    });
    there.pointers.point(points, now);
    let grid = canvas.model.schematic.document().grid_size.max(1) as f32;
    let on_canvas = |at: Vec2| area.min + viewport.offset.to_vec2() + at * grid * viewport.zoom;
    for person in people {
        let window = (person.window, person.followed);
        let Some(shown) = there.pointers.show(ui.ctx(), window, now) else {
            continue;
        };
        let tip = on_canvas(shown.at);
        let alpha = shown.alpha;
        if let Some((at, part)) = shown.ring {
            let (line, _) = person.color.on_canvas(&palette);
            paint_press(&painter, on_canvas(at), part, line);
        }
        if alpha <= 0.0 || !area.contains(tip) {
            continue;
        }
        let (line, ink) = person.color.on_canvas(&palette);
        let faded = |color: Color32| color.gamma_multiply(alpha);
        paint_pointer(&painter, tip, faded(line), faded(palette.canvas_bg));
        let near = (tag_of.get(&person.window)).is_some_and(|tag| tag.distance_to_pos(tip) < NEAR);
        if !near && !person.followed {
            let words = tag_words(ui, &person.name, false);
            let size = tag_size(&painter, &words);
            let at = pos2(
                (tip.x + 13.0).min(area.right() - size.x).max(area.left()),
                (tip.y + 13.0).min(area.bottom() - size.y).max(area.top()),
            );
            paint_tag(&painter, at, &words, (faded(line), faded(ink)));
        }
    }
    ui.data_mut(|data| data.insert_temp(id, there));
    tell(ui, area, people);
}

/// `name`, and that they are editing.
fn tag_words(ui: &Ui, name: &str, edits: bool) -> String {
    let font = crate::ui::people::tag_font();
    let name = crate::ui::panels::elide_text(ui, name, &font, NAME);
    if edits {
        format!("{name} \u{b7} editing")
    } else {
        name
    }
}

fn on_screen(points: &[Point], viewport: &Viewport) -> Vec<Pos2> {
    (points.iter())
        .map(|point| viewport.schematic_to_screen(*point))
        .collect()
}

/// What the mark of `shape` takes up: the line around a part or the band along
/// a wire, `apart` from the one that another person has there.
fn marked(shape: &ObjectShape, viewport: &Viewport, apart: f32) -> Rect {
    match shape {
        ObjectShape::Box(min, max) => {
            Rect::from_points(&on_screen(&[*min, *max], viewport)).expand(AROUND + apart)
        }
        ObjectShape::Line(points) => {
            Rect::from_points(&on_screen(points, viewport)).expand(BAND * 0.5 + apart)
        }
    }
}

/// The line around a part, dashed while somebody holds it.
fn paint_box(painter: &Painter, rect: Rect, color: Color32, held: bool) {
    let stroke = Stroke::new(LINE, color);
    let mut path = vec![
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    if held {
        path.push(path[0]);
        painter.extend(Shape::dashed_line(&path, stroke, DASH, GAP));
    } else {
        painter.add(Shape::closed_line(path, stroke));
    }
}

/// Where a tag of `size` goes: on top of the outline it belongs to, at its
/// left end, or where the tags that are there leave room.
fn room_for_tag(size: Vec2, bounds: Rect, area: Rect, tags: &[Rect]) -> Rect {
    let free =
        |tag: &Rect| area.contains_rect(*tag) && !tags.iter().any(|other| meet(*tag, *other));
    let left = bounds.left() - LINE * 0.5;
    let above = bounds.top() - LINE * 0.5 - TAG_HEIGHT;
    let below = bounds.bottom() + LINE * 0.5;
    let rows = (0..4).flat_map(|row| {
        let row = row as f32 * (TAG_HEIGHT + 1.0);
        [above - row, below + row]
    });
    for top in rows {
        let mut tag = Rect::from_min_size(pos2(left.max(area.left()), top), size);
        while !free(&tag) {
            let Some(other) = tags.iter().find(|other| meet(tag, **other)) else {
                break;
            };
            tag = Rect::from_min_size(pos2(other.right() + 1.0, top), size);
        }
        if free(&tag) && tag.left() <= bounds.right().max(left + size.x) {
            return tag;
        }
    }
    // The outline fills the canvas, or the canvas is smaller than the tag.
    let corner = pos2(left, above).min(area.max - size).max(area.min);
    Rect::from_min_size(corner, size)
}

fn meet(one: Rect, other: Rect) -> bool {
    one.shrink(0.25).intersects(other)
}

/// Say who is on the drawing to a reader who does not see it.
fn tell(ui: &Ui, area: Rect, people: &[LivePerson]) {
    let says: Vec<String> = (people.iter())
        .map(|person| {
            let does = if person.holds.is_empty() {
                "is on this sheet"
            } else {
                "is editing on this sheet"
            };
            format!("{} {does}", person.name)
        })
        .collect();
    let response = ui.interact(
        Rect::from_min_size(area.min, Vec2::splat(1.0)),
        Id::new("design.live-people"),
        Sense::hover(),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        node.set_label(says.join(". "));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_that_is_wider_than_the_canvas_starts_at_its_edge() {
        let canvas = Rect::from_min_size(pos2(40.0, 60.0), vec2(90.0, 12.0));
        let part = Rect::from_min_size(pos2(70.0, 62.0), vec2(20.0, 8.0));
        let tag = room_for_tag(vec2(180.0, TAG_HEIGHT), part, canvas, &[]);
        assert_eq!(tag.min, canvas.min);
    }
}
