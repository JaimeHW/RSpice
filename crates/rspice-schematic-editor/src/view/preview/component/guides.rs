//! Alignment hints only. Never snap, change a terminal, or draw up to it.
use super::*;
use rspice_design::symbol_generation::inward_step;

// Hard per-frame limits, independent of document size, pin fanout and zoom.
const MAX_PARTS: usize = 1024;
const MAX_PINS: usize = 4096;
const MAX_HINTS: usize = 3;
const REACH: u32 = 360;

#[derive(Clone, Copy)]
struct Tip {
    at: Point,
    inward: Point,
}

impl Tip {
    // Opposing terminals on one row (or column) share a key when the
    // moving one's direction is reversed.
    fn key(self) -> (i32, i32, i32) {
        (
            self.inward.x,
            self.inward.y,
            if self.inward.x == 0 {
                self.at.x
            } else {
                self.at.y
            },
        )
    }

    fn distance_to(self, other: Point) -> Option<u32> {
        let (a, b, direction) = if self.inward.x == 0 {
            (self.at.y, other.y, self.inward.y)
        } else {
            (self.at.x, other.x, self.inward.x)
        };
        let distance = a.abs_diff(b);
        (distance > 0 && distance <= REACH && (a > b) == (direction > 0)).then_some(distance)
    }
}

fn tips<'a>(part: &'a Component, symbol: &'a ResolvedCellSymbol) -> impl Iterator<Item = Tip> + 'a {
    symbol.connectable_pins().map(move |pin| Tip {
        at: part.pos + part.transform_point(symbol.effective_pin_offset(pin)),
        inward: part.transform_point(inward_step(pin.side)),
    })
}

fn guides(
    moving: impl Iterator<Item = Tip>,
    placed: impl Iterator<Item = Tip>,
) -> Vec<(u32, Point, Point)> {
    let mut rows: Vec<_> = moving
        .take(512)
        .map(|tip| {
            let facing = Tip {
                inward: Point::origin() - tip.inward,
                ..tip
            };
            (facing.key(), tip.at)
        })
        .collect();
    if rows.is_empty() {
        return vec![];
    }
    rows.sort_unstable_by_key(|(key, _)| *key);
    let mut best: Vec<(u32, Point, Point)> = Vec::with_capacity(MAX_HINTS + 1);
    for tip in placed.take(MAX_PINS) {
        let Ok(index) = rows.binary_search_by_key(&tip.key(), |(key, _)| *key) else {
            continue;
        };
        let from = rows[index].1;
        let Some(distance) = tip.distance_to(from) else {
            continue;
        };
        if let Some(at) = best.iter().position(|&(_, start, _)| start == from) {
            if best[at].0 <= distance {
                continue;
            }
            best.remove(at);
        }
        let at = best.partition_point(|&(d, _, _)| d <= distance);
        if at < MAX_HINTS {
            best.insert(at, (distance, from, tip.at));
            best.truncate(MAX_HINTS);
        }
    }
    best
}

pub(super) fn paint(
    painter: &Painter,
    viewport: &Viewport,
    view: &PreviewView<'_>,
    symbols: &SchematicSymbolContext,
    ghost: &Component,
    symbol: &ResolvedCellSymbol,
) {
    let placed = view
        .design
        .document
        .components
        .iter()
        .rev()
        .take(MAX_PARTS)
        .filter(|part| part.kind == ComponentType::CellInstance)
        .filter_map(|part| {
            let symbol = symbols.placed_symbol(part.id)?;
            view.design
                .object_is_visible(part.id)
                .then_some(tips(part, symbol))
        })
        .flatten();
    let ink = rspice_ui_kit::tokens::Tokens::get(painter.ctx())
        .color
        .canvas_select
        .gamma_multiply(0.65);
    for (_, from, to) in guides(tips(ghost, symbol), placed) {
        let a = viewport.schematic_to_screen(from);
        let b = viewport.schematic_to_screen(to);
        if !(28.0..=640.0).contains(&a.distance(b)) {
            continue;
        }
        // Keep an open gap at each end even at high magnification.
        let margin = (b - a).normalized() * 9.0;
        painter.extend(egui::Shape::dotted_line(
            &[a + margin, b - margin],
            ink,
            6.0,
            1.0,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::rotation::Rotation;
    use rspice_design_model::port::PortDirection;

    #[test]
    fn only_the_nearest_opposing_tip_on_each_row_gets_a_guide() {
        let moving = |y| Tip {
            at: Point::new(100, y),
            inward: Point::new(1, 0),
        };
        let placed = |x, y| Tip {
            at: Point::new(x, y),
            inward: Point::new(-1, 0),
        };
        let targets = [
            placed(0, 10),
            placed(20, 10),
            placed(100, 10),
            placed(101, 10),
            placed(90, 11),
            placed(-500, 10),
            moving(10),
            placed(20, 20),
            placed(40, 30),
            placed(70, 40),
        ];
        let hints = guides(
            [10, 20, 30, 40].into_iter().map(moving),
            targets.into_iter(),
        );
        assert_eq!(
            hints,
            vec![
                (30, Point::new(100, 40), Point::new(70, 40)),
                (60, Point::new(100, 30), Point::new(40, 30)),
                (80, Point::new(100, 10), Point::new(20, 10)),
            ]
        );
    }

    #[test]
    fn mirrored_rotated_block_uses_its_rendered_terminal_and_side() {
        let symbol = ResolvedCellSymbol::from_generated(&[PortSpec {
            name: "data".to_owned(),
            direction: PortDirection::In,
        }]);
        let ghost = Component::new(1, ComponentType::CellInstance, Point::new(100, 200))
            .with_mirror_h(true)
            .with_rotation(Rotation::R90);
        let tip = tips(&ghost, &symbol).next().unwrap();
        assert_eq!(tip.inward, Point::new(0, -1));
        let facing = Tip {
            at: tip.at + Point::new(0, 100),
            inward: Point::new(0, 1),
        };
        assert_eq!(
            guides(tips(&ghost, &symbol), std::iter::once(facing)),
            vec![(100, tip.at, facing.at)]
        );
    }
}
