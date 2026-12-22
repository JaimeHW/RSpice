//! Which way round the part that replaces another is placed.
//!
//! Its wires stay where they are, so it is turned and flipped to put its
//! pins where they end, as a reader placing it by hand would.

use rspice_design_model::Point;

use super::clipboard_edit::snapped_to_grid;
use super::component::Component;
use super::component_edit::SelectionTransform;
use super::label_position::LabelPosition;
use super::replacement::SchematicReplacementTerminal;

/// The turns and flips that take a part to each of its eight orientations,
/// fewest first.
const WAYS_ROUND: [&[SelectionTransform]; 8] = {
    use SelectionTransform::{
        MirrorHorizontal, MirrorVertical, RotateClockwise, RotateCounterClockwise,
    };
    [
        &[],
        &[RotateClockwise],
        &[RotateCounterClockwise],
        &[MirrorHorizontal],
        &[MirrorVertical],
        &[RotateClockwise, RotateClockwise],
        &[MirrorHorizontal, RotateClockwise],
        &[MirrorHorizontal, RotateCounterClockwise],
    ]
};

/// `part` placed each way round, the ways whose wired pins stand nearest to
/// where their wires end first, and of those as near the ones it is turned
/// the least for. `wired` gives each wired pin with where its wire ends.
///
/// It turns about its position, and moves from there only where that brings
/// the pins nearer: the position of an imported part can be a corner of it,
/// and two parts can have the same pins at different heights.
pub(super) fn ways_round(
    part: &Component,
    wired: &[(&SchematicReplacementTerminal, Point)],
    grid: i32,
) -> Vec<Component> {
    if wired.is_empty() {
        return vec![part.clone()];
    }
    let mut ways = Vec::with_capacity(2 * WAYS_ROUND.len());
    for turns in WAYS_ROUND {
        let mut way = part.clone();
        for turn in turns {
            turn.orient(&mut way);
        }
        // How far each pin is from its wire, across and down.
        let apart = |along: fn(Point) -> i32| {
            (wired.iter())
                .map(|(pin, end)| {
                    let pin = way.transform_point(pin.offset());
                    i64::from(along(*end)) - i64::from(along(pin)) - i64::from(along(part.pos))
                })
                .collect::<Vec<_>>()
        };
        let (across, down) = (apart(|point| point.x), apart(|point| point.y));
        let nearest = snapped_to_grid(
            Point::new(
                moved(part.pos.x, middle(across.clone())),
                moved(part.pos.y, middle(down.clone())),
            ),
            grid,
        );
        for at in std::iter::once(part.pos).chain((nearest != part.pos).then_some(nearest)) {
            let left = |apart: &[i64], from: i32, to: i32| {
                let moved = i64::from(to) - i64::from(from);
                apart.iter().map(|apart| (apart - moved).abs()).sum::<i64>()
            };
            let away = left(&across, part.pos.x, at.x) + left(&down, part.pos.y, at.y);
            let mut way = way.clone();
            way.pos = at;
            keep_texts(&mut way, part);
            ways.push((away, way));
        }
    }
    ways.sort_by_key(|(away, _)| *away);
    ways.into_iter().map(|(_, way)| way).collect()
}

/// Letters `way` where `part` was: what the reader placed beside the wires is
/// still beside them, since those have not turned.
fn keep_texts(way: &mut Component, part: &Component) {
    let gone = Point::new(
        way.pos.x.saturating_sub(part.pos.x),
        way.pos.y.saturating_sub(part.pos.y),
    );
    let kept = |mut position: LabelPosition| {
        if let LabelPosition::Placed { offset, .. } = &mut position {
            *offset = Point::new(
                offset.x.saturating_sub(gone.x),
                offset.y.saturating_sub(gone.y),
            );
        }
        position
    };
    way.name_label_pos = kept(part.name_label_pos);
    way.value_label_pos = kept(part.value_label_pos);
    for (piece, was) in way.value_pieces.iter_mut().zip(&part.value_pieces) {
        piece.position = kept(was.position);
    }
}

/// The middle one of `values`, or halfway between the middle two: the move
/// that leaves the least of them in all.
fn middle(mut values: Vec<i64>) -> i64 {
    values.sort_unstable();
    values[(values.len() - 1) / 2].midpoint(values[values.len() / 2])
}

fn moved(from: i32, by: i64) -> i32 {
    i32::try_from(i64::from(from) + by).unwrap_or(from)
}
