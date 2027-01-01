//! Bus-tap geometry and type checks over the active schematic sheet.

use super::{
    design_view::DesignView,
    drawing::{BusHit, nearest_bus_hit},
};
use crate::session::bus::PendingBusTap;
use rspice_design::schematic::bus::{
    Bus, BusDeclaration, BusSlice, BusTapOrientation, BusTargetKind,
};
use rspice_design_model::Point;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusTapCandidate {
    pub bus_id: u64,
    pub bus_point: Point,
    pub connection_point: Point,
    pub orientation: BusTapOrientation,
    /// Whether the tap ends on something. A tap of one bit with no wire in
    /// its path keeps an open end, which a wire is drawn from.
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusTapCandidateError {
    MissingConfiguration,
    NoSourceBus,
    SourceDeclarationConflict(String),
    /// A range found no bus declared by it in its path, only another bus,
    /// a wire or nothing; `tap` is the range as written.
    NoCompatibleBus {
        tap: String,
    },
    /// The place the tap would end is on a wire and a bus at once.
    MixedScalarBusTarget,
    /// Another bus runs where the open end of the tap would be.
    BusInTheWay,
}

impl BusTapCandidateError {
    pub fn message(&self) -> String {
        match self {
            Self::MissingConfiguration => {
                "Open Place bus tap and validate the bus declaration first.".to_owned()
            }
            Self::NoSourceBus => "Move the pointer onto the source bus.".to_owned(),
            Self::SourceDeclarationConflict(found) => {
                format!("The selected source is declared {found}; it does not match the armed bus.")
            }
            Self::NoCompatibleBus { tap } => {
                format!("No {tap} bus in this tap's path; to tap a wire, enter one bit.")
            }
            Self::MixedScalarBusTarget => {
                "A wire and a bus meet where this tap would end; place it where it meets one of them."
                    .to_owned()
            }
            Self::BusInTheWay => {
                "Another bus is in the way of this tap; place it further along the bus.".to_owned()
            }
        }
    }
}

/// Where a tap of `pending` goes for a pointer at `requested`. The pointer
/// chooses the bus; along it the tap stands on the grid, or in line with a
/// wire end within `source_hit_radius` of the pointer.
pub fn resolve_bus_tap_candidate(
    view: &DesignView<'_>,
    pending: Option<&PendingBusTap>,
    requested: Point,
    source_hit_radius: i32,
) -> Result<BusTapCandidate, BusTapCandidateError> {
    let pending = pending.ok_or(BusTapCandidateError::MissingConfiguration)?;
    let visible_buses = view.objects_on_active_sheet(&view.document.buses, |bus| bus.id);
    let hit = nearest_bus_hit(visible_buses.as_ref(), requested, source_hit_radius.max(0))
        .ok_or(BusTapCandidateError::NoSourceBus)?;
    let source = view
        .document
        .buses
        .iter()
        .find(|bus| bus.id == hit.bus_id)
        .ok_or(BusTapCandidateError::NoSourceBus)?;

    if let Some(declaration) = &source.declaration
        && declaration != &pending.bus_declaration
    {
        return Err(BusTapCandidateError::SourceDeclarationConflict(
            declaration.to_string(),
        ));
    }
    pending
        .bus_declaration
        .validate_slice(&pending.slice)
        .map_err(|_| {
            BusTapCandidateError::SourceDeclarationConflict(pending.bus_declaration.to_string())
        })?;

    let directions = candidate_directions(
        pending.orientation,
        requested,
        hit.point,
        hit.segment_start,
        hit.segment_end,
    );
    let on_grid = grid_place(&hit, requested, view.document.grid_size);
    match pending.slice.target_kind() {
        BusTargetKind::Wire => resolve_scalar_target(
            view,
            &hit,
            requested,
            on_grid,
            source_hit_radius,
            &directions,
        ),
        BusTargetKind::Bus => {
            let (connection_point, orientation) =
                resolve_bus_target(view, hit.bus_id, on_grid, &directions, &pending.slice)?;
            Ok(BusTapCandidate {
                bus_id: hit.bus_id,
                bus_point: on_grid,
                connection_point,
                orientation,
                connected: true,
            })
        }
    }
}

/// The place on the bus under `hit` in line with the grid point nearest to
/// `requested`. A bus drawn at a slant keeps the exact place.
fn grid_place(hit: &BusHit, requested: Point, grid: i32) -> Point {
    let grid = i64::from(grid.max(1));
    let nearest = |value: i32, a: i32, b: i32| {
        let value = (i64::from(value) + grid / 2).div_euclid(grid) * grid;
        value.clamp(a.min(b).into(), a.max(b).into()) as i32
    };
    let (start, end) = (hit.segment_start, hit.segment_end);
    if start.y == end.y {
        Point::new(nearest(requested.x, start.x, end.x), start.y)
    } else if start.x == end.x {
        Point::new(start.x, nearest(requested.y, start.y, end.y))
    } else {
        hit.point
    }
}

/// The place on the bus under `hit` in line with the wire end nearest to the
/// bus towards `orientation`, of those within `reach` of `requested`.
fn wire_end_place(
    view: &DesignView<'_>,
    hit: &BusHit,
    requested: Point,
    reach: i32,
    orientation: BusTapOrientation,
) -> Option<Point> {
    let (start, end) = (hit.segment_start, hit.segment_end);
    let within = |value: i32, at: i32, a: i32, b: i32| {
        (a.min(b)..=a.max(b)).contains(&value)
            && (i64::from(value) - i64::from(at)).abs() <= i64::from(reach)
    };
    view.document
        .wires
        .iter()
        .filter(|wire| view.object_is_visible(wire.id))
        .flat_map(|wire| [wire.points.first(), wire.points.last()])
        .flatten()
        .filter_map(|&point| {
            let place = if start.y == end.y && within(point.x, requested.x, start.x, end.x) {
                Point::new(point.x, start.y)
            } else if start.x == end.x && within(point.y, requested.y, start.y, end.y) {
                Point::new(start.x, point.y)
            } else {
                return None;
            };
            let along = (i64::from(place.x) - i64::from(requested.x)).abs()
                + (i64::from(place.y) - i64::from(requested.y)).abs();
            let away = (i64::from(place.x) - i64::from(point.x)).abs()
                + (i64::from(place.y) - i64::from(point.y)).abs();
            (away > 0 && direction_accepts(place, point, orientation))
                .then_some((away, along, place))
        })
        .min_by_key(|(away, along, _)| (*away, *along))
        .map(|(_, _, place)| place)
}

/// How many grid steps from its bus a tap takes the wire in its path. Farther
/// off, the first wire it meets may be any net of the sheet, and joining it
/// would short the bit.
const WIRE_REACH_STEPS: i64 = 4;

/// A tap of one bit ends on the first wire in its path near the bus, and
/// stands one grid step long with an open end where there is none.
fn resolve_scalar_target(
    view: &DesignView<'_>,
    hit: &BusHit,
    requested: Point,
    on_grid: Point,
    reach: i32,
    directions: &[BusTapOrientation],
) -> Result<BusTapCandidate, BusTapCandidateError> {
    let tap = |bus_point, connection_point, orientation, connected| BusTapCandidate {
        bus_id: hit.bus_id,
        bus_point,
        connection_point,
        orientation,
        connected,
    };
    let step = view.document.grid_size.max(1);
    for &orientation in directions {
        // Of the two places, the one with the nearer wire: on the grid, where
        // both are as near.
        let in_line = wire_end_place(view, hit, requested, reach, orientation);
        let nearest = [Some(on_grid), in_line]
            .into_iter()
            .flatten()
            .filter_map(|source| {
                let (distance, point) = nearest_wire_in_path(view, source, orientation)?;
                Some((distance, source, point))
            })
            .filter(|(distance, ..)| *distance <= WIRE_REACH_STEPS * i64::from(step))
            .min_by_key(|(distance, ..)| *distance);
        let Some((_, source, point)) = nearest else {
            continue;
        };
        if view
            .document
            .buses
            .iter()
            .any(|bus| view.object_is_visible(bus.id) && bus.contains_point(point))
        {
            return Err(BusTapCandidateError::MixedScalarBusTarget);
        }
        return Ok(tap(source, point, orientation, true));
    }

    directions
        .iter()
        .find_map(|&orientation| {
            let end = match orientation {
                BusTapOrientation::Left => Point::new(on_grid.x.checked_sub(step)?, on_grid.y),
                BusTapOrientation::Right => Point::new(on_grid.x.checked_add(step)?, on_grid.y),
                BusTapOrientation::Up => Point::new(on_grid.x, on_grid.y.checked_sub(step)?),
                BusTapOrientation::Down => Point::new(on_grid.x, on_grid.y.checked_add(step)?),
                BusTapOrientation::Automatic => return None,
            };
            let clear = !view.document.buses.iter().any(|bus| {
                view.object_is_visible(bus.id)
                    && bus.points.windows(2).any(|segment| {
                        ray_segment_intersection(on_grid, orientation, segment[0], segment[1])
                            .is_some_and(|(distance, _)| distance <= i64::from(step))
                    })
            });
            clear.then(|| tap(on_grid, end, orientation, false))
        })
        .ok_or(BusTapCandidateError::BusInTheWay)
}

fn nearest_wire_in_path(
    view: &DesignView<'_>,
    source: Point,
    orientation: BusTapOrientation,
) -> Option<(i64, Point)> {
    view.document
        .wires
        .iter()
        .filter(|wire| view.object_is_visible(wire.id))
        .flat_map(|wire| wire.points.windows(2))
        .filter_map(|segment| ray_segment_intersection(source, orientation, segment[0], segment[1]))
        .min_by_key(|(distance, point)| (*distance, point.x, point.y))
}

fn resolve_bus_target(
    view: &DesignView<'_>,
    source_bus_id: u64,
    source: Point,
    directions: &[BusTapOrientation],
    slice: &BusSlice,
) -> Result<(Point, BusTapOrientation), BusTapCandidateError> {
    let tap = slice.to_string();
    let expected = BusDeclaration::new(slice.name.clone(), slice.msb, slice.lsb, slice.notation)
        .map_err(|_| BusTapCandidateError::NoCompatibleBus { tap: tap.clone() })?;
    for &orientation in directions {
        let mut candidates: Vec<(i64, Point, &Bus)> = view
            .document
            .buses
            .iter()
            .filter(|bus| bus.id != source_bus_id && view.object_is_visible(bus.id))
            .flat_map(|bus| {
                bus.points.windows(2).filter_map(move |segment| {
                    ray_segment_intersection(source, orientation, segment[0], segment[1])
                        .map(|(distance, point)| (distance, point, bus))
                })
            })
            .collect();
        candidates.sort_by_key(|candidate| (candidate.0, candidate.2.id));
        if let Some((_, point, bus)) = candidates.into_iter().next() {
            if bus.declaration.as_ref() != Some(&expected) {
                return Err(BusTapCandidateError::NoCompatibleBus { tap });
            }
            if view
                .document
                .wires
                .iter()
                .any(|wire| view.object_is_visible(wire.id) && wire.contains_point(point))
            {
                return Err(BusTapCandidateError::MixedScalarBusTarget);
            }
            return Ok((point, orientation));
        }
    }

    // A wire in its way takes one bit, which is the advice either way.
    Err(BusTapCandidateError::NoCompatibleBus { tap })
}

fn candidate_directions(
    configured: BusTapOrientation,
    cursor: Point,
    source: Point,
    segment_start: Point,
    segment_end: Point,
) -> Vec<BusTapOrientation> {
    if configured != BusTapOrientation::Automatic {
        return vec![configured];
    }

    let mut directions = if segment_start.y == segment_end.y {
        if cursor.y < source.y {
            vec![BusTapOrientation::Up, BusTapOrientation::Down]
        } else {
            vec![BusTapOrientation::Down, BusTapOrientation::Up]
        }
    } else if segment_start.x == segment_end.x {
        if cursor.x < source.x {
            vec![BusTapOrientation::Left, BusTapOrientation::Right]
        } else {
            vec![BusTapOrientation::Right, BusTapOrientation::Left]
        }
    } else {
        vec![
            BusTapOrientation::Right,
            BusTapOrientation::Down,
            BusTapOrientation::Left,
            BusTapOrientation::Up,
        ]
    };

    // If the cursor is exactly on the source, search all remaining directions
    // after the segment-normal pair. This keeps Automatic useful at a snapped
    // coordinate without changing an explicitly requested orientation.
    if cursor == source {
        for orientation in [
            BusTapOrientation::Left,
            BusTapOrientation::Right,
            BusTapOrientation::Up,
            BusTapOrientation::Down,
        ] {
            if !directions.contains(&orientation) {
                directions.push(orientation);
            }
        }
    }
    directions
}

fn ray_segment_intersection(
    source: Point,
    orientation: BusTapOrientation,
    start: Point,
    end: Point,
) -> Option<(i64, Point)> {
    let candidate = match orientation {
        BusTapOrientation::Left | BusTapOrientation::Right => {
            if start.y == end.y && start.y == source.y {
                let x = match orientation {
                    BusTapOrientation::Left => start.x.max(end.x).min(source.x.saturating_sub(1)),
                    BusTapOrientation::Right => start.x.min(end.x).max(source.x.saturating_add(1)),
                    _ => unreachable!(),
                };
                let low = start.x.min(end.x);
                let high = start.x.max(end.x);
                (low..=high).contains(&x).then_some(Point::new(x, source.y))
            } else {
                exact_horizontal_intersection(source.y, start, end)
            }
        }
        BusTapOrientation::Up | BusTapOrientation::Down => {
            if start.x == end.x && start.x == source.x {
                let y = match orientation {
                    BusTapOrientation::Up => start.y.max(end.y).min(source.y.saturating_sub(1)),
                    BusTapOrientation::Down => start.y.min(end.y).max(source.y.saturating_add(1)),
                    _ => unreachable!(),
                };
                let low = start.y.min(end.y);
                let high = start.y.max(end.y);
                (low..=high).contains(&y).then_some(Point::new(source.x, y))
            } else {
                exact_vertical_intersection(source.x, start, end)
            }
        }
        BusTapOrientation::Automatic => None,
    }?;

    let distance = (i64::from(candidate.x) - i64::from(source.x)).abs()
        + (i64::from(candidate.y) - i64::from(source.y)).abs();
    (distance > 0 && direction_accepts(source, candidate, orientation))
        .then_some((distance, candidate))
}

fn exact_horizontal_intersection(y: i32, start: Point, end: Point) -> Option<Point> {
    let dy = i128::from(end.y) - i128::from(start.y);
    if dy == 0 {
        return None;
    }
    let offset = i128::from(y) - i128::from(start.y);
    if !ratio_is_on_segment(offset, dy) {
        return None;
    }
    let dx = i128::from(end.x) - i128::from(start.x);
    let x_numerator = i128::from(start.x) * dy + offset * dx;
    if x_numerator % dy != 0 {
        return None;
    }
    Some(Point::new(i32::try_from(x_numerator / dy).ok()?, y))
}

fn exact_vertical_intersection(x: i32, start: Point, end: Point) -> Option<Point> {
    let dx = i128::from(end.x) - i128::from(start.x);
    if dx == 0 {
        return None;
    }
    let offset = i128::from(x) - i128::from(start.x);
    if !ratio_is_on_segment(offset, dx) {
        return None;
    }
    let dy = i128::from(end.y) - i128::from(start.y);
    let y_numerator = i128::from(start.y) * dx + offset * dy;
    if y_numerator % dx != 0 {
        return None;
    }
    Some(Point::new(x, i32::try_from(y_numerator / dx).ok()?))
}

fn ratio_is_on_segment(numerator: i128, denominator: i128) -> bool {
    if denominator > 0 {
        (0..=denominator).contains(&numerator)
    } else {
        (denominator..=0).contains(&numerator)
    }
}

fn direction_accepts(source: Point, candidate: Point, orientation: BusTapOrientation) -> bool {
    match orientation {
        BusTapOrientation::Left => candidate.x < source.x && candidate.y == source.y,
        BusTapOrientation::Right => candidate.x > source.x && candidate.y == source.y,
        BusTapOrientation::Up => candidate.y < source.y && candidate.x == source.x,
        BusTapOrientation::Down => candidate.y > source.y && candidate.x == source.x,
        BusTapOrientation::Automatic => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::{document::SchematicDocument, wire::Wire};
    use rspice_design_model::design_management::{SheetCatalog, SheetDefinition};

    fn view(document: &SchematicDocument) -> DesignView<'_> {
        DesignView {
            document,
            canvas_cache: None,
            sheet_catalog: None,
            parameter_labels: Default::default(),
        }
    }

    fn armed_state(slice: &str) -> (SchematicDocument, PendingBusTap) {
        let declaration = BusDeclaration::parse("DATA[7:0]").unwrap();
        let mut document = SchematicDocument::default();
        document.buses.push(
            Bus::segment(
                1,
                Point::new(0, 0),
                Point::new(40, 0),
                Some(declaration.clone()),
            )
            .unwrap(),
        );
        let pending = PendingBusTap::new(
            declaration,
            BusSlice::parse(slice).unwrap(),
            BusTapOrientation::Automatic,
        )
        .unwrap();
        (document, pending)
    }

    #[test]
    fn scalar_tap_resolves_only_to_scalar_wire() {
        let (mut document, pending) = armed_state("DATA[3]");
        document
            .wires
            .push(Wire::segment(2, Point::new(20, 10), Point::new(30, 10)));

        let candidate =
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(20, 1), 2)
                .unwrap();

        assert_eq!(candidate.bus_point, Point::new(20, 0));
        assert_eq!(candidate.connection_point, Point::new(20, 10));
        assert_eq!(candidate.orientation, BusTapOrientation::Down);
    }

    #[test]
    fn hidden_nearer_target_cannot_intercept_bus_tap_resolution() {
        let (mut document, pending) = armed_state("DATA[3]");
        document
            .wires
            .push(Wire::segment(2, Point::new(10, 5), Point::new(30, 5)));
        document
            .wires
            .push(Wire::segment(3, Point::new(10, 10), Point::new(30, 10)));

        let mut catalog = SheetCatalog::default();
        let mut sheets = Vec::new();
        for page in [1, 2] {
            sheets.push(
                catalog
                    .create_sheet(
                        SheetDefinition {
                            name: format!("Sheet {page}"),
                        },
                        sheets.last().copied(),
                    )
                    .unwrap(),
            );
        }
        catalog
            .assign_objects(catalog.revision(), sheets[1], [2])
            .unwrap();
        catalog.set_active(sheets[0]).unwrap();
        let active = DesignView {
            sheet_catalog: Some(&catalog),
            ..view(&document)
        };
        let candidate =
            resolve_bus_tap_candidate(&active, Some(&pending), Point::new(20, 1), 2).unwrap();

        assert_eq!(candidate.bus_id, 1);
        assert_eq!(candidate.connection_point, Point::new(20, 10));
    }

    #[test]
    fn multi_bit_tap_rejects_scalar_target_instead_of_collapsing() {
        let (mut document, pending) = armed_state("DATA[3:0]");
        document
            .wires
            .push(Wire::segment(2, Point::new(20, 10), Point::new(30, 10)));

        assert_eq!(
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(20, 1), 2),
            Err(BusTapCandidateError::NoCompatibleBus {
                tap: "DATA[3:0]".to_owned()
            })
        );
    }

    #[test]
    fn multi_bit_tap_requires_exact_destination_declaration() {
        let (mut document, pending) = armed_state("DATA[3:0]");
        document.buses.push(
            Bus::segment(
                2,
                Point::new(0, 10),
                Point::new(40, 10),
                Some(BusDeclaration::parse("ADDR[3:0]").unwrap()),
            )
            .unwrap(),
        );

        assert_eq!(
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(20, 1), 2),
            Err(BusTapCandidateError::NoCompatibleBus {
                tap: "DATA[3:0]".to_owned()
            })
        );
    }

    #[test]
    fn explicit_orientation_is_never_auto_flipped() {
        let (mut document, mut pending) = armed_state("DATA[3]");
        pending.orientation = BusTapOrientation::Up;
        document
            .wires
            .push(Wire::segment(2, Point::new(20, 10), Point::new(30, 10)));

        let candidate =
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(20, 1), 2)
                .unwrap();
        assert_eq!(candidate.connection_point, Point::new(20, -10));
        assert!(!candidate.connected);
    }

    /// At 65 % zoom one screen pixel is one and a half units, so no pixel
    /// may stand exactly over the wire. Every one near it finds it.
    #[test]
    fn a_tap_over_a_wire_end_is_placed_from_any_pixel_near_it() {
        for x in [20, 25] {
            let (mut document, pending) = armed_state("DATA[3]");
            document
                .wires
                .push(Wire::segment(2, Point::new(x, 20), Point::new(x, 60)));
            // A longer wire further down is not the one pointed at.
            document
                .wires
                .push(Wire::segment(3, Point::new(0, 80), Point::new(40, 80)));
            for pixel in -3..=3 {
                let at = |offset: f64| (f64::from(pixel) / 0.65 + offset).round() as i32;
                let pointer = Point::new(at(f64::from(x)), at(0.0));
                let candidate =
                    resolve_bus_tap_candidate(&view(&document), Some(&pending), pointer, 10)
                        .unwrap();
                assert_eq!(candidate.bus_point, Point::new(x, 0), "{pointer:?}");
                assert_eq!(candidate.connection_point, Point::new(x, 20), "{pointer:?}");
                assert!(candidate.connected);
            }
        }
    }

    #[test]
    fn a_tap_with_no_wire_in_its_path_stands_on_the_grid_with_an_open_end() {
        let (mut document, pending) = armed_state("DATA[3]");
        let resolve = |document: &SchematicDocument, pointer| {
            resolve_bus_tap_candidate(&view(document), Some(&pending), pointer, 10)
        };
        let candidate = resolve(&document, Point::new(17, 2)).unwrap();
        assert_eq!(candidate.bus_point, Point::new(20, 0));
        assert_eq!(candidate.connection_point, Point::new(20, 10));
        assert!(!candidate.connected);

        // A wire across the sheet is another net's, and is not reached for.
        document
            .wires
            .push(Wire::segment(9, Point::new(0, 170), Point::new(40, 170)));
        let candidate = resolve(&document, Point::new(17, 2)).unwrap();
        assert_eq!(candidate.connection_point, Point::new(20, 10));
        assert!(!candidate.connected);

        // Another bus one step below turns it up, and one on each side of
        // this bus leaves no room.
        let other = |id, y| {
            let declaration = BusDeclaration::parse("ADDR[7:0]").ok();
            Bus::segment(id, Point::new(0, y), Point::new(40, y), declaration).unwrap()
        };
        document.buses.push(other(4, 10));
        let candidate = resolve(&document, Point::new(17, 2)).unwrap();
        assert_eq!(candidate.connection_point, Point::new(20, -10));
        document.buses.push(other(5, -10));
        assert_eq!(
            resolve(&document, Point::new(17, 2)),
            Err(BusTapCandidateError::BusInTheWay)
        );
    }

    #[test]
    fn source_hit_radius_does_not_capture_a_nearby_bus() {
        let (mut document, pending) = armed_state("DATA[3]");
        document.buses.push(
            Bus::segment(
                3,
                Point::new(0, 6),
                Point::new(40, 6),
                Some(BusDeclaration::parse("ADDR[7:0]").unwrap()),
            )
            .unwrap(),
        );
        document
            .wires
            .push(Wire::segment(2, Point::new(20, 10), Point::new(30, 10)));

        assert_eq!(
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(20, 4), 1),
            Err(BusTapCandidateError::NoSourceBus)
        );
    }

    #[test]
    fn ray_intersection_is_safe_at_extreme_coordinates() {
        assert_eq!(
            ray_segment_intersection(
                Point::new(i32::MIN, 0),
                BusTapOrientation::Left,
                Point::new(i32::MIN, 0),
                Point::new(i32::MAX, 0),
            ),
            None
        );
        assert_eq!(
            ray_segment_intersection(
                Point::new(i32::MIN, 0),
                BusTapOrientation::Right,
                Point::new(i32::MAX, i32::MIN),
                Point::new(i32::MAX, i32::MAX),
            ),
            Some((i64::from(u32::MAX), Point::new(i32::MAX, 0)))
        );
    }

    #[test]
    fn scalar_tap_resolves_an_exact_lattice_crossing_on_a_diagonal_wire() {
        let (mut document, pending) = armed_state("DATA[3]");
        document
            .wires
            .push(Wire::segment(2, Point::new(0, 10), Point::new(20, 20)));

        let candidate =
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(10, 1), 2)
                .unwrap();

        assert_eq!(candidate.bus_point, Point::new(10, 0));
        assert_eq!(candidate.connection_point, Point::new(10, 15));
        assert_eq!(candidate.orientation, BusTapOrientation::Down);
    }

    #[test]
    fn a_slanted_wire_met_between_two_lattice_points_is_not_joined() {
        let (mut document, pending) = armed_state("DATA[3]");
        document
            .wires
            .push(Wire::segment(2, Point::new(0, 15), Point::new(30, 26)));

        let candidate =
            resolve_bus_tap_candidate(&view(&document), Some(&pending), Point::new(10, 1), 2)
                .unwrap();
        assert!(!candidate.connected);
    }
}
