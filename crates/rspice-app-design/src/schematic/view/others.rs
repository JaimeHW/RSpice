//! The others of a live session on the drawing: what each has selected or is
//! editing, outlined in their colour under their name, and their pointers.
//!
//! This is painted over the canvas in the window and nowhere else, so an
//! export or a print of the drawing holds nothing of it.

use std::collections::{HashMap, HashSet};

use egui::{Color32, Id, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2, pos2, vec2};
use rspice_schematic_editor::view::scene::{ObjectShape, object_shapes};

use super::{
    CanvasFrame, drawing::ProbeVisualStatus, frame_symbol_context, viewport::Viewport,
    viewport_from_camera,
};
use crate::ui::people::{TAG_HEIGHT, paint_tag, tag_size};
use crate::ui::tokens::Tokens;
use crate::workbench::framework::feature::LivePerson;

/// From an object to the outline around it.
const AROUND: f32 = 7.0;
/// From one person's outline to the next person's around it.
const APART: f32 = 4.0;
const LINE: f32 = 1.6;
const DASH: f32 = 5.0;
const GAP: f32 = 3.0;
/// What a name gets of a tag at most.
const NAME: f32 = 180.0;
/// A pointer this near to its person's tag needs no name of its own.
const NEAR: f32 = 160.0;

/// How long a pointer takes to where it was last seen. The next place arrives
/// about then.
const GLIDE: f64 = 0.08;
/// A pointer that rests this long begins to fade.
const RESTS: f64 = 4.0;
const FADES: f64 = 0.4;

/// Where a pointer was, and where it is going, on the drawing.
#[derive(Clone, Copy)]
struct Moving {
    from: Vec2,
    to: Vec2,
    since: f64,
}

impl Moving {
    fn at(&self, now: f64) -> Vec2 {
        let part = ((now - self.since) / GLIDE).clamp(0.0, 1.0) as f32;
        self.from + (self.to - self.from) * part
    }

    fn alpha(&self, now: f64) -> f32 {
        1.0 - ((now - self.since - RESTS) / FADES).clamp(0.0, 1.0) as f32
    }
}

/// The pointers on the drawing under one key, by window.
#[derive(Clone, Default)]
struct Pointers {
    view: String,
    moving: HashMap<u128, Moving>,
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
        ui.data_mut(|data| data.remove::<Pointers>(id));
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
        let mut first: Option<Rect> = None;
        for object in objects {
            let Some(shape) = shapes.get(&object) else {
                continue;
            };
            let inside = taken.entry(object).or_default();
            let away = AROUND + APART * *inside as f32;
            *inside += 1;
            let path = outline(shape, &viewport, away);
            let bounds = Rect::from_points(&path);
            if !area.intersects(bounds) {
                continue;
            }
            let held = holds.contains(&object);
            draw_outline(&painter, path, Stroke::new(LINE, line), held);
            let higher = |other: Rect| (bounds.top(), bounds.left()) < (other.top(), other.left());
            if first.is_none_or(higher) {
                first = Some(bounds);
            }
        }
        if let Some(bounds) = first {
            let words = tag_words(ui, &person.name, edits);
            let tag = room_for_tag(tag_size(&painter, &words), bounds, area, &tags);
            paint_tag(&painter, tag.min, &words, (line, ink));
            tags.push(tag);
            tag_of.insert(person.window, tag);
        }
    }

    let now = ui.input(|input| input.time);
    let mut pointers = ui
        .data(|data| data.get_temp::<Pointers>(id))
        .filter(|pointers| pointers.view == view)
        .unwrap_or_else(|| Pointers {
            view: view.to_owned(),
            ..Pointers::default()
        });
    let there: HashMap<u128, Moving> = (people.iter())
        .filter_map(|person| {
            let to = Vec2::from(person.pointer?);
            let moving = match pointers.moving.get(&person.window) {
                Some(moving) if moving.to == to => *moving,
                Some(moving) => Moving {
                    from: moving.at(now),
                    to,
                    since: now,
                },
                None => Moving {
                    from: to,
                    to,
                    since: now,
                },
            };
            Some((person.window, moving))
        })
        .collect();
    pointers.moving = there;
    let grid = canvas.model.schematic.document().grid_size.max(1) as f32;
    for person in people {
        let Some(moving) = pointers.moving.get(&person.window) else {
            continue;
        };
        let alpha = moving.alpha(now);
        let rested = now - moving.since;
        if rested < GLIDE || (RESTS..RESTS + FADES).contains(&rested) {
            ui.ctx().request_repaint();
        } else if rested < RESTS {
            let rests = std::time::Duration::from_secs_f64(RESTS - rested);
            ui.ctx().request_repaint_after(rests);
        }
        let tip = area.min + viewport.offset.to_vec2() + moving.at(now) * grid * viewport.zoom;
        if alpha <= 0.0 || !area.contains(tip) {
            continue;
        }
        let (line, ink) = person.color.on_canvas(&palette);
        let faded = |color: Color32| color.gamma_multiply(alpha);
        paint_pointer(&painter, tip, faded(line), faded(palette.canvas_bg));
        let near = (tag_of.get(&person.window)).is_some_and(|tag| tag.distance_to_pos(tip) < NEAR);
        if !near {
            let words = tag_words(ui, &person.name, false);
            let size = tag_size(&painter, &words);
            let at = pos2(
                (tip.x + 13.0).min(area.right() - size.x).max(area.left()),
                (tip.y + 13.0).min(area.bottom() - size.y).max(area.top()),
            );
            paint_tag(&painter, at, &words, (faded(line), faded(ink)));
        }
    }
    ui.data_mut(|data| data.insert_temp(id, pointers));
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

/// The closed line around an object, `away` from it.
fn outline(shape: &ObjectShape, viewport: &Viewport, away: f32) -> Vec<Pos2> {
    match shape {
        ObjectShape::Box(min, max) => {
            let rect = Rect::from_two_pos(
                viewport.schematic_to_screen(*min),
                viewport.schematic_to_screen(*max),
            )
            .expand(away);
            corners(rect)
        }
        ObjectShape::Line(points) => {
            let mut points: Vec<Pos2> = (points.iter())
                .map(|point| viewport.schematic_to_screen(*point))
                .collect();
            points.dedup();
            around_line(&points, away)
        }
    }
}

/// The outline of a line with corners, `away` from it on either side.
fn around_line(points: &[Pos2], away: f32) -> Vec<Pos2> {
    if let [] | [_] = points {
        let around =
            |point: &Pos2| corners(Rect::from_center_size(*point, Vec2::splat(2.0 * away)));
        return points.first().map(around).unwrap_or_default();
    }
    let runs: Vec<Vec2> = (points.windows(2))
        .map(|pair| (pair[1] - pair[0]).normalized())
        .collect();
    let corner = |at: usize| {
        let before = runs[at.saturating_sub(1)].rot90();
        let after = runs[at.min(runs.len() - 1)].rot90();
        // A line that turns back on itself has no corner to go around.
        (before + after) / (1.0 + before.dot(after)).max(0.2)
    };
    let beside = |at: usize, sign: f32| {
        let end = if at == 0 {
            -runs[0]
        } else if at == points.len() - 1 {
            runs[runs.len() - 1]
        } else {
            Vec2::ZERO
        };
        points[at] + (corner(at) * sign + end) * away
    };
    let there = (0..points.len()).map(|at| beside(at, 1.0));
    let back = (0..points.len()).rev().map(|at| beside(at, -1.0));
    there.chain(back).collect()
}

fn corners(rect: Rect) -> Vec<Pos2> {
    vec![
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ]
}

fn draw_outline(painter: &Painter, mut path: Vec<Pos2>, stroke: Stroke, dashed: bool) {
    if dashed {
        path.extend(path.first().copied());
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

fn paint_pointer(painter: &Painter, tip: Pos2, fill: Color32, edge: Color32) {
    let corner = |x, y| tip + vec2(x, y);
    let points = [tip, corner(4.6, 14.0), corner(7.5, 8.6), corner(13.3, 6.6)];
    // The arrow is hollow at its back: two halves that meet in the middle.
    for half in [
        [points[0], points[1], points[2]],
        [points[0], points[2], points[3]],
    ] {
        painter.add(Shape::convex_polygon(half.to_vec(), fill, Stroke::NONE));
    }
    painter.add(Shape::closed_line(points.to_vec(), Stroke::new(1.0, edge)));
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
