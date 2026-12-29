//! Where a probe's flag stands: its tag in the free room nearest its dot,
//! clear of every label, name, value, note, other flag, body and wire, on a
//! stem that crosses no text. With no room beside the dot the stem grows
//! into a thin leader to the nearest free spot, looking twice as far each
//! time out to the drawing's edge.

use super::super::{
    design_view::DesignView, drawing::probe_flag_name, symbol_context::SchematicSymbolContext,
};
use super::annotations::{
    Grid, LEADER_TEXT_INSET_WU, Obstacle, grid_cell, obstacles, segment_meets,
};
use egui::{Pos2, Rect, Vec2};
use rspice_design::schematic::{
    label_layout::LayoutPoint,
    probe::{PROBE_FLAG_STEM, PROBE_TAG_PAD, flag_tag_at, flag_text_size},
};
use rspice_design_model::Point;
use std::collections::HashMap;

/// A flag's tag stands this far clear of anything, in world units.
const FLAG_CLEARANCE_WU: f32 = 2.0;
/// The pitch of the stem ends tried nearest the dot, in world units.
const STEM_STEP_WU: i32 = 5;
/// How far a stem first looks for room, in tag heights.
const NEAR_REACH_HEIGHTS: f32 = 6.0;

/// Where the stem of a flag whose dot is at `dot` and whose name is
/// `label_characters` long ends, from the dot: in the free room nearest it
/// on the active sheet of `view`.
#[must_use]
pub fn place_probe_flag(
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    dot: Point,
    label_characters: usize,
) -> Point {
    // A connector's page reference gives way to the flag, not the flag to it.
    let obstacles = obstacles(view, symbols, &HashMap::new(), &|probe| {
        probe_flag_name(probe).chars().count()
    });
    flag_stem_among(&obstacles, dot, flag_text_size(label_characters))
}

/// [`place_probe_flag`] among `obstacles`, for a name `text` big. The
/// first stem whose tag, grown by the clearance, meets nothing and which
/// crosses no text wins, the shortest first: up and right, up and left,
/// down and right, then down and left. With no free room anywhere, the
/// short stem whose tag covers the least text.
pub(super) fn flag_stem_among(obstacles: &[Obstacle], dot: Point, text: LayoutPoint) -> Point {
    let mut grid = Grid::new(grid_cell(obstacles));
    let mut extent = Rect::NOTHING;
    for (index, obstacle) in obstacles.iter().enumerate() {
        let bounds = obstacle.shape.bounds();
        grid.insert(bounds, index);
        if bounds.is_finite() {
            extent = extent.union(bounds);
        }
    }
    let from = Pos2::new(dot.x as f32, dot.y as f32);
    let tag = |stem: Point| {
        let tag = flag_tag_at(dot, stem, text);
        Rect::from_min_max(
            Pos2::new(tag.min.x, tag.min.y),
            Pos2::new(tag.max.x, tag.max.y),
        )
    };
    let free = |stem: Point| {
        let grown = tag(stem).expand(FLAG_CLEARANCE_WU);
        let end = from + Vec2::new(stem.x as f32, stem.y as f32);
        grown.is_finite()
            && !grid
                .near(grown)
                .any(|at| obstacles[at].shape.meets(grown, false))
            && !grid.near(Rect::from_two_pos(from, end)).any(|at| {
                let obstacle = &obstacles[at];
                obstacle.text
                    && segment_meets(
                        from,
                        end,
                        obstacle.shape.bounds().shrink(LEADER_TEXT_INSET_WU),
                    )
            })
    };
    let height = text.y + 2.0 * PROBE_TAG_PAD.y;
    let farthest = if extent.is_finite() && !extent.is_negative() {
        [
            extent.left_top(),
            extent.right_top(),
            extent.left_bottom(),
            extent.right_bottom(),
        ]
        .into_iter()
        .map(|corner| corner.distance(from))
        .fold(0.0, f32::max)
            + tag(PROBE_FLAG_STEM).size().length()
    } else {
        0.0
    };
    let (mut inner, mut outer, mut step) = (-1.0, NEAR_REACH_HEIGHTS * height, STEM_STEP_WU);
    loop {
        if let Some(stem) = stems(inner, outer, step)
            .into_iter()
            .find(|&stem| free(stem))
        {
            return stem;
        }
        if !(outer > 0.0 && outer < farthest) {
            break;
        }
        (inner, outer, step) = (outer, outer * 2.0, step.saturating_mul(2));
    }
    let covered = |stem: Point| -> f32 {
        let grown = tag(stem).expand(FLAG_CLEARANCE_WU);
        grid.near(grown)
            .filter(|&at| obstacles[at].text)
            .map(|at| obstacles[at].shape.covered(grown))
            .sum()
    };
    short_stems()
        .into_iter()
        .min_by(|left, right| covered(*left).total_cmp(&covered(*right)))
        .unwrap_or(PROBE_FLAG_STEM)
}

/// The four short stems, one to each side, in the order they are preferred.
fn short_stems() -> [Point; 4] {
    let (x, y) = (PROBE_FLAG_STEM.x.abs(), PROBE_FLAG_STEM.y.abs());
    [
        Point::new(x, -y),
        Point::new(-x, -y),
        Point::new(x, y),
        Point::new(-x, y),
    ]
}

/// The stem ends past `inner` and within `outer` of the dot, the shortest
/// first: each short stem lengthened outward along a lattice `step` apart.
/// Of stems equally long, the side preferred first comes first.
fn stems(inner: f32, outer: f32, step: i32) -> Vec<Point> {
    let (x, y) = (PROBE_FLAG_STEM.x.abs(), PROBE_FLAG_STEM.y.abs());
    let step = step.max(1);
    let count = |base: i32| ((outer - base as f32) / step as f32).floor().max(0.0) as i32;
    let mut stems: Vec<(f32, Point)> = Vec::new();
    for across in 0..=count(x) {
        for down in 0..=count(y) {
            let (dx, dy) = (x + across * step, y + down * step);
            let length = Vec2::new(dx as f32, dy as f32).length();
            if length > inner && length <= outer {
                stems.extend(short_stems().into_iter().map(|short| {
                    (
                        length,
                        Point::new(dx * short.x.signum(), dy * short.y.signum()),
                    )
                }));
            }
        }
    }
    stems.sort_by(|left, right| left.0.total_cmp(&right.0));
    stems.into_iter().map(|(_, stem)| stem).collect()
}

#[cfg(test)]
mod tests {
    use super::super::annotations::{ObstacleOwner, ObstacleShape};
    use super::*;

    const NAME: LayoutPoint = LayoutPoint::new(40.0, 11.7);

    fn text_box(min: Pos2, size: Vec2) -> Obstacle {
        Obstacle {
            owner: Some(ObstacleOwner::Label(1)),
            shape: ObstacleShape::Box(Rect::from_min_size(min, size)),
            text: true,
        }
    }

    fn tag_rect(dot: Point, stem: Point) -> Rect {
        let tag = flag_tag_at(dot, stem, NAME);
        Rect::from_min_max(
            Pos2::new(tag.min.x, tag.min.y),
            Pos2::new(tag.max.x, tag.max.y),
        )
    }

    fn stem_line(dot: Point, stem: Point) -> (Pos2, Pos2) {
        let from = Pos2::new(dot.x as f32, dot.y as f32);
        (from, from + Vec2::new(stem.x as f32, stem.y as f32))
    }

    /// With nothing near, a flag stands up and to the right of its dot, as
    /// it always has.
    #[test]
    fn a_flag_with_room_stands_up_and_right() {
        assert_eq!(
            flag_stem_among(&[], Point::new(100, 100), NAME),
            PROBE_FLAG_STEM
        );
    }

    /// A net label where the flag would stand sends the flag to the next
    /// free side; its tag covers no part of the label.
    #[test]
    fn a_flag_never_stands_over_a_net_label() {
        let dot = Point::new(100, 100);
        let label = text_box(Pos2::new(104.0, 70.0), Vec2::new(30.0, 25.0));
        let stem = flag_stem_among(&[label], dot, NAME);
        assert_ne!(stem, PROBE_FLAG_STEM, "the label holds the up-right side");
        assert!(
            !tag_rect(dot, stem).intersects(label.shape.bounds()),
            "the tag is clear of the label: {stem:?}"
        );
        assert_eq!(stem, Point::new(-6, -8), "the next side is up and left");
    }

    /// Text on every side of the dot: the flag takes the nearest free spot
    /// past it, and its stem, the leader, crosses no text.
    #[test]
    fn a_crowded_flag_takes_the_nearest_free_spot_on_a_leader_through_no_text() {
        let dot = Point::new(100, 100);
        // A ring of names round the dot, 40 units across, with a gap in
        // the wall below and to the right.
        let names = [
            text_box(Pos2::new(60.0, 60.0), Vec2::new(80.0, 20.0)),
            text_box(Pos2::new(60.0, 80.0), Vec2::new(20.0, 60.0)),
            text_box(Pos2::new(120.0, 80.0), Vec2::new(20.0, 20.0)),
            text_box(Pos2::new(60.0, 120.0), Vec2::new(60.0, 20.0)),
        ];
        let stem = flag_stem_among(&names, dot, NAME);
        let tag = tag_rect(dot, stem);
        let (from, to) = stem_line(dot, stem);
        for name in &names {
            let bounds = name.shape.bounds();
            assert!(
                !tag.expand(FLAG_CLEARANCE_WU).intersects(bounds),
                "the tag covers no name: {stem:?}"
            );
            assert!(
                !segment_meets(from, to, bounds.shrink(LEADER_TEXT_INSET_WU)),
                "the leader crosses no name: {stem:?}"
            );
        }
        assert!(
            stem.x > 0 && stem.y > 0,
            "out through the gap, below and right: {stem:?}"
        );
        let length = Vec2::new(stem.x as f32, stem.y as f32).length();
        assert!(length < 60.0, "as near as the room allows: {stem:?}");
    }

    /// A body or a wire in the way is not text: a leader may cross it, but
    /// a tag still stands clear of it.
    #[test]
    fn a_leader_may_cross_a_body_but_a_tag_never_stands_on_one() {
        let dot = Point::new(0, 0);
        let body = Obstacle {
            owner: Some(ObstacleOwner::Instance(1)),
            shape: ObstacleShape::Box(Rect::from_min_max(
                Pos2::new(-40.0, -40.0),
                Pos2::new(40.0, 40.0),
            )),
            text: false,
        };
        let stem = flag_stem_among(&[body], dot, NAME);
        assert!(
            !tag_rect(dot, stem)
                .expand(FLAG_CLEARANCE_WU)
                .intersects(body.shape.bounds()),
            "the tag stands off the body: {stem:?}"
        );
    }
}
