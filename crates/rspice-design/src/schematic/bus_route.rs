//! Shared presentation geometry for buses and typed bus taps.
//!
//! The canvas, hit testing, selection and the printed page all consume
//! this one tap route, so the visible angled breakout can never
//! disagree with interaction geometry or with paper. Electrical connectivity
//! remains defined only by the durable `bus_point` and `connection_point`
//! endpoints.
//!
//! A bus has one wide path with a short taper where a pin meets its end.

use super::bus::{Bus, BusTap, BusTapOrientation, declared_vector};
use super::component::Component;
use super::component_type::ComponentType;
use crate::symbol::SymbolDocument;
use rspice_design_model::Point;

const TAP_LEAD: i32 = 10;
const BREAKOUT_OFFSET: i32 = 4;

pub fn bus_tap_route_points(tap: &BusTap) -> Vec<Point> {
    let orientation = resolved_orientation(tap);
    // A final lead cannot fit when the target is at, behind, or no farther
    // than one lead length from the source in the requested direction.
    // A direct segment is the only non-retracing representation in that
    // geometry and is preferable to drawing a decorative loop.
    if orientation_progress(tap, orientation) <= i64::from(TAP_LEAD) {
        return vec![tap.bus_point, tap.connection_point];
    }
    let knee = match orientation {
        BusTapOrientation::Left => Point::new(
            tap.connection_point.x.saturating_add(TAP_LEAD),
            tap.connection_point.y,
        ),
        BusTapOrientation::Right => Point::new(
            tap.connection_point.x.saturating_sub(TAP_LEAD),
            tap.connection_point.y,
        ),
        BusTapOrientation::Up => Point::new(
            tap.connection_point.x,
            tap.connection_point.y.saturating_add(TAP_LEAD),
        ),
        BusTapOrientation::Down => Point::new(
            tap.connection_point.x,
            tap.connection_point.y.saturating_sub(TAP_LEAD),
        ),
        BusTapOrientation::Automatic => unreachable!("automatic orientation is resolved"),
    };

    let mut points = vec![tap.bus_point];
    let first_is_angled = tap.bus_point.x != knee.x && tap.bus_point.y != knee.y;
    if !first_is_angled {
        let breakout = match orientation {
            BusTapOrientation::Left | BusTapOrientation::Right => Point::new(
                midpoint_away_from_start(tap.bus_point.x, knee.x),
                tap.bus_point.y.saturating_sub(BREAKOUT_OFFSET),
            ),
            BusTapOrientation::Up | BusTapOrientation::Down => Point::new(
                tap.bus_point.x.saturating_add(BREAKOUT_OFFSET),
                midpoint_away_from_start(tap.bus_point.y, knee.y),
            ),
            BusTapOrientation::Automatic => unreachable!("automatic orientation is resolved"),
        };
        push_unique(&mut points, breakout);
    }
    push_unique(&mut points, knee);
    push_unique(&mut points, tap.connection_point);
    points
}

fn orientation_progress(tap: &BusTap, orientation: BusTapOrientation) -> i64 {
    match orientation {
        BusTapOrientation::Left => i64::from(tap.bus_point.x) - i64::from(tap.connection_point.x),
        BusTapOrientation::Right => i64::from(tap.connection_point.x) - i64::from(tap.bus_point.x),
        BusTapOrientation::Up => i64::from(tap.bus_point.y) - i64::from(tap.connection_point.y),
        BusTapOrientation::Down => i64::from(tap.connection_point.y) - i64::from(tap.bus_point.y),
        BusTapOrientation::Automatic => unreachable!("automatic orientation is resolved"),
    }
}

fn resolved_orientation(tap: &BusTap) -> BusTapOrientation {
    if tap.orientation != BusTapOrientation::Automatic {
        return tap.orientation;
    }
    let dx = i64::from(tap.connection_point.x) - i64::from(tap.bus_point.x);
    let dy = i64::from(tap.connection_point.y) - i64::from(tap.bus_point.y);
    if dx.unsigned_abs() >= dy.unsigned_abs() {
        if dx < 0 {
            BusTapOrientation::Left
        } else {
            BusTapOrientation::Right
        }
    } else if dy < 0 {
        BusTapOrientation::Up
    } else {
        BusTapOrientation::Down
    }
}

fn midpoint_away_from_start(start: i32, end: i32) -> i32 {
    let midpoint = ((i64::from(start) + i64::from(end)) / 2) as i32;
    if midpoint == start && end != start {
        end
    } else {
        midpoint
    }
}

fn push_unique(points: &mut Vec<Point>, point: Point) {
    if points.last() != Some(&point) {
        points.push(point);
    }
}

/// The vector pins visible on one sheet, indexed once for all its buses.
/// A bend or a join between segments keeps the full stroke width.
#[derive(Debug, Default)]
pub struct BusPinEnds {
    instances: crate::fast_hash::FastSet<(Point, usize)>,
    ports: crate::fast_hash::FastMap<Point, super::bus::BusDeclaration>,
}

impl BusPinEnds {
    pub fn include(&mut self, part: &Component, symbol: Option<&SymbolDocument>) {
        if part.kind == ComponentType::Port {
            if let Some(port) = part.port_spec()
                && let Some(vector) = declared_vector(&port.name)
                && let Some((_, point)) = part.terminal_positions().first()
            {
                self.ports.insert(*point, vector);
            }
            return;
        }
        if part.kind != ComponentType::CellInstance {
            return;
        }
        let order = part
            .library_cell
            .as_ref()
            .map_or(&[][..], |binding| binding.terminal_order.as_slice());
        let symbol = part
            .source_symbol()
            .map(|symbol| symbol.document())
            .or(symbol);
        if let Some(symbol) = symbol {
            for (index, pin) in symbol.pins.iter().enumerate() {
                let Some(at) = pin.position else { continue };
                let name = if order.len() == symbol.pins.len() {
                    &order[index]
                } else {
                    &pin.name
                };
                if name.contains(':')
                    && let Some(vector) = declared_vector(name)
                {
                    let point = part.pos + part.transform_point(at - symbol.origin);
                    self.instances.insert((point, vector.width()));
                }
            }
        } else if order.iter().any(|name| name.contains(':')) {
            for (name, (_, point)) in order.iter().zip(part.terminal_positions()) {
                if let Some(vector) = declared_vector(name) {
                    self.instances.insert((point, vector.width()));
                }
            }
        }
    }

    pub fn meets(&self, bus: &Bus, point: Point) -> bool {
        bus.declaration.as_ref().is_some_and(|declaration| {
            self.instances.contains(&(point, declaration.width()))
                || self.ports.get(&point) == Some(declaration)
        })
    }
}

/// Coordinates are in the caller's units (screen points or micrometres).
/// Keep the heel on the first straight run and leave a full-width span
/// between two tapers, even on a very short connection.
pub struct BusTaper {
    pub heel: (f64, f64),
    pub corners: [(f64, f64); 4],
}

pub fn pin_taper(
    tip: (f64, f64),
    next: (f64, f64),
    width: f64,
    pin_width: f64,
    units_per_world: f64,
) -> Option<BusTaper> {
    let (dx, dy) = (next.0 - tip.0, next.1 - tip.1);
    let length = dx.hypot(dy);
    if length <= f64::EPSILON || width <= pin_width || units_per_world <= 0.0 {
        return None;
    }
    let reach = (10.0 * units_per_world).min(length * 0.4);
    let (x, y) = (dx / length, dy / length);
    let heel = (tip.0 + x * reach, tip.1 + y * reach);
    let edge = |at: (f64, f64), span: f64| (at.0 - y * span / 2.0, at.1 + x * span / 2.0);
    Some(BusTaper {
        heel,
        corners: [
            edge(tip, -pin_width),
            edge(heel, -width),
            edge(heel, width),
            edge(tip, pin_width),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::bus::{Bus, BusDeclaration, BusSlice};

    #[test]
    fn bus_tapers_match_both_weights_and_leave_room_for_bends() {
        for next in [(5.0, 0.0), (0.0, -5.0), (-3.0, 4.0)] {
            let taper = pin_taper((0.0, 0.0), next, 3.5, 1.0, 1.0).unwrap();
            let [a, b, c, d] = taper.corners;
            assert!(((a.0 - d.0).hypot(a.1 - d.1) - 1.0).abs() < 1e-9);
            assert!(((b.0 - c.0).hypot(b.1 - c.1) - 3.5).abs() < 1e-9);
            assert!((taper.heel.0.hypot(taper.heel.1) - 2.0).abs() < 1e-9);
        }
        assert!(pin_taper((0.0, 0.0), (0.0, 0.0), 3.5, 1.0, 1.0).is_none());
    }

    fn tap(orientation: BusTapOrientation, connection: Point) -> BusTap {
        let bus = Bus::segment(
            1,
            Point::new(0, 0),
            Point::new(40, 0),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        BusTap::new(
            2,
            &bus,
            Point::new(20, 0),
            connection,
            BusSlice::parse("DATA[3]").unwrap(),
            orientation,
        )
        .unwrap()
    }

    #[test]
    fn right_tap_has_angled_breakout_and_horizontal_final_run() {
        let points = bus_tap_route_points(&tap(BusTapOrientation::Right, Point::new(40, 10)));
        assert!(points.len() >= 3);
        let first = &points[0..2];
        assert_ne!(first[0].x, first[1].x);
        assert_ne!(first[0].y, first[1].y);
        let final_segment = &points[points.len() - 2..];
        assert_eq!(final_segment[0].y, final_segment[1].y);
        assert!(final_segment[1].x > final_segment[0].x);
    }

    #[test]
    fn automatic_orientation_is_stable_from_endpoint_geometry() {
        let points = bus_tap_route_points(&tap(BusTapOrientation::Automatic, Point::new(40, 10)));
        let final_segment = &points[points.len() - 2..];
        assert_eq!(final_segment[0].y, final_segment[1].y);
        assert!(final_segment[1].x > final_segment[0].x);
    }

    #[test]
    fn each_orientation_has_a_non_retracing_breakout_when_space_allows() {
        for (orientation, connection) in [
            (BusTapOrientation::Left, Point::new(0, 0)),
            (BusTapOrientation::Right, Point::new(40, 0)),
            (BusTapOrientation::Up, Point::new(20, -20)),
            (BusTapOrientation::Down, Point::new(20, 20)),
        ] {
            let points = bus_tap_route_points(&tap(orientation, connection));
            assert!(points.len() >= 3, "{orientation:?}: {points:?}");
            assert!(points.windows(2).all(|pair| pair[0] != pair[1]));
            assert_ne!(points[0].x, points[1].x, "{orientation:?}: {points:?}");
            assert_ne!(points[0].y, points[1].y, "{orientation:?}: {points:?}");
        }
    }

    #[test]
    fn short_and_exact_lead_routes_degrade_to_one_direct_segment() {
        for distance in [TAP_LEAD - 1, TAP_LEAD] {
            for (orientation, connection) in [
                (BusTapOrientation::Left, Point::new(20 - distance, 0)),
                (BusTapOrientation::Right, Point::new(20 + distance, 0)),
                (BusTapOrientation::Up, Point::new(20, -distance)),
                (BusTapOrientation::Down, Point::new(20, distance)),
            ] {
                let points = bus_tap_route_points(&tap(orientation, connection));
                assert_eq!(points, vec![Point::new(20, 0), connection]);
            }
        }
    }

    #[test]
    fn extreme_coordinates_do_not_overflow_route_geometry() {
        let bus = Bus::segment(
            1,
            Point::new(i32::MIN, i32::MIN),
            Point::new(i32::MAX, i32::MAX),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        let tap = BusTap::new(
            2,
            &bus,
            Point::new(i32::MIN, i32::MIN),
            Point::new(i32::MAX, i32::MAX),
            BusSlice::parse("DATA[3]").unwrap(),
            BusTapOrientation::Automatic,
        )
        .unwrap();

        let points = bus_tap_route_points(&tap);

        assert_eq!(points.first(), Some(&tap.bus_point));
        assert_eq!(points.last(), Some(&tap.connection_point));
    }
}
