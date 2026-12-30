//! Typed bus documents, exact geometry and vector connectivity.

use serde::{Deserialize, Serialize};

pub use rspice_design_model::bus::{
    BusDeclaration, BusDirection, BusMember, BusNotation, BusParseError, BusSlice, BusTargetKind,
    MAX_BUS_MEMBER_INDEX, declared_vector, declared_width,
};

use super::component::Component;
use super::component_type::ComponentType;
use rspice_design_model::Point;

/// Exact mutation scope resolved for one bus-property transaction.
///
/// The GUI uses the same domain plan that will commit the edit, so a
/// connected-network refactor is never presented as a single-object change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BusPropertyImpact {
    pub connected_buses: usize,
    pub buses_changed: usize,
    pub taps_changed: usize,
    /// Labels that write a bit of the bus, on every sheet.
    pub labels_changed: usize,
    /// Interface ports that name the bus or a bit of it.
    pub ports_changed: usize,
}

impl BusPropertyImpact {
    pub const fn has_changes(self) -> bool {
        self.buses_changed != 0 || self.taps_changed != 0
    }
}

/// User-controlled orientation of a bus tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusTapOrientation {
    #[default]
    Automatic,
    Left,
    Right,
    Up,
    Down,
}

/// A durable polyline carrying an optional typed declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bus {
    pub id: u64,
    pub points: Vec<Point>,
    pub declaration: Option<BusDeclaration>,
}

impl Bus {
    pub fn new(
        id: u64,
        points: Vec<Point>,
        declaration: Option<BusDeclaration>,
    ) -> Result<Self, BusParseError> {
        let bus = Self {
            id,
            points,
            declaration,
        };
        bus.validate()?;
        Ok(bus)
    }

    pub fn segment(
        id: u64,
        start: Point,
        end: Point,
        declaration: Option<BusDeclaration>,
    ) -> Result<Self, BusParseError> {
        Self::new(id, vec![start, end], declaration)
    }

    pub fn validate(&self) -> Result<(), BusParseError> {
        if self.points.len() < 2 || self.points.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(BusParseError::InvalidGeometry);
        }
        if let Some(declaration) = &self.declaration {
            declaration.validate()?;
        }
        Ok(())
    }

    pub fn contains_point(&self, point: Point) -> bool {
        self.points
            .windows(2)
            .any(|pair| point_on_segment(point, pair[0], pair[1]))
    }

    pub fn translate(&mut self, delta: Point) {
        for point in &mut self.points {
            point.x = point.x.saturating_add(delta.x);
            point.y = point.y.saturating_add(delta.y);
        }
    }
}

/// A typed scalar or slice connection emerging from a declared bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusTap {
    pub id: u64,
    pub bus_id: u64,
    pub bus_point: Point,
    pub connection_point: Point,
    pub slice: BusSlice,
    pub orientation: BusTapOrientation,
}

impl BusTap {
    pub fn new(
        id: u64,
        bus: &Bus,
        bus_point: Point,
        connection_point: Point,
        slice: BusSlice,
        orientation: BusTapOrientation,
    ) -> Result<Self, BusParseError> {
        let tap = Self {
            id,
            bus_id: bus.id,
            bus_point,
            connection_point,
            slice,
            orientation,
        };
        tap.validate_against_bus(bus)?;
        Ok(tap)
    }

    pub fn validate_against_bus(&self, bus: &Bus) -> Result<(), BusParseError> {
        if self.bus_id != bus.id || !bus.contains_point(self.bus_point) {
            return Err(BusParseError::InvalidBusReference);
        }
        if self.bus_point == self.connection_point {
            return Err(BusParseError::InvalidGeometry);
        }
        let declaration = bus
            .declaration
            .as_ref()
            .ok_or(BusParseError::UndeclaredBus)?;
        declaration.validate_slice(&self.slice)
    }

    pub fn width(&self) -> usize {
        self.slice.width()
    }

    pub fn members(&self) -> Vec<BusMember> {
        self.slice.members()
    }

    pub fn target_kind(&self) -> BusTargetKind {
        self.slice.target_kind()
    }

    pub fn translate(&mut self, delta: Point) {
        self.bus_point.x = self.bus_point.x.saturating_add(delta.x);
        self.bus_point.y = self.bus_point.y.saturating_add(delta.y);
        self.connection_point.x = self.connection_point.x.saturating_add(delta.x);
        self.connection_point.y = self.connection_point.y.saturating_add(delta.y);
    }
}

/// Whether `point` lies on the closed segment `start`..`end`, computed exactly.
pub(crate) fn point_on_segment(point: Point, start: Point, end: Point) -> bool {
    let px = i128::from(point.x);
    let py = i128::from(point.y);
    let ax = i128::from(start.x);
    let ay = i128::from(start.y);
    let bx = i128::from(end.x);
    let by = i128::from(end.y);
    let cross = (px - ax) * (by - ay) - (py - ay) * (bx - ax);
    cross == 0 && px >= ax.min(bx) && px <= ax.max(bx) && py >= ay.min(by) && py <= ay.max(by)
}

pub fn nearest_lattice_point_on_segment(point: Point, start: Point, end: Point) -> Point {
    let dx = i64::from(end.x) - i64::from(start.x);
    let dy = i64::from(end.y) - i64::from(start.y);
    let steps = gcd_u64(dx.unsigned_abs(), dy.unsigned_abs());
    if steps == 0 {
        return start;
    }
    let dx128 = i128::from(dx);
    let dy128 = i128::from(dy);
    let denominator = dx128 * dx128 + dy128 * dy128;
    let numerator = (i128::from(point.x) - i128::from(start.x)) * dx128
        + (i128::from(point.y) - i128::from(start.y)) * dy128;
    let steps128 = i128::from(steps);
    let step = if numerator <= 0 {
        0
    } else if numerator >= denominator {
        steps128
    } else {
        (numerator * steps128 + denominator / 2) / denominator
    };
    let x = i128::from(start.x) + dx128 * step / steps128;
    let y = i128::from(start.y) + dy128 * step / steps128;
    Point::new(
        i32::try_from(x).expect("lattice projection remains inside its i32 segment"),
        i32::try_from(y).expect("lattice projection remains inside its i32 segment"),
    )
}

fn gcd_u64(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left
}

/// One vector net: a declaration and every point that joins it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorNet {
    pub declaration: BusDeclaration,
    /// Bus vertices and vector terminals that resolve to this net. A point is
    /// listed once, and every point of one net carries the same declaration.
    pub attachments: Vec<Point>,
    /// The vector terminals among them: the points where an interface port
    /// meets a bus of its own declaration, or a placed terminal meets a bus
    /// of its own width.
    pub terminals: Vec<Point>,
}

/// A vector connection whose two ends declare different conductors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorWidthMismatch {
    pub point: Point,
    /// The placed component whose terminal it is.
    pub component: u64,
    /// What owns the attachment, in the words the drawing uses.
    pub owner: String,
    /// Declaration the attachment carries, and its width.
    pub declared: String,
    pub declared_width: usize,
    /// Declarations the bus geometry under that point carries, joined for
    /// display, and the widest of them.
    pub found: String,
    pub found_width: usize,
}

impl VectorWidthMismatch {
    /// One sentence naming both sums, so a reader never has to count bits.
    pub fn message(&self) -> String {
        format!(
            "{} declares {} ({} bits) but the bus it meets declares {} ({} bits)",
            self.owner, self.declared, self.declared_width, self.found, self.found_width
        )
    }
}

/// A matched terminal keeps its own bit order and name. A port named
/// data[0:7] can meet a bus called RX[7:0] by width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VectorTerminal {
    pub net_index: usize,
    pub declaration: BusDeclaration,
}

/// Vector connectivity of one schematic: its vector nets and the attachments
/// that disagree about width.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VectorConnectivity {
    pub nets: Vec<VectorNet>,
    pub mismatches: Vec<VectorWidthMismatch>,
    /// Only terminals that actually matched the declaration. A scalar pin
    /// at the same point as a vector terminal does not join every bit.
    pub(crate) terminal_net: crate::fast_hash::FastMap<(u64, Point), VectorTerminal>,
}

/// Extract the schematic's vector nets in one union-find pass.
///
/// Declared buses are the seeds. Two buses are one vector net when their
/// geometry touches AND their declarations are identical — a touching pair
/// that disagrees is a range conflict, reported by the bus-tap projection
/// rather than silently fused here.
///
/// A placed instance's vector terminal joins the bus under it when the two
/// are as wide, bit for bit in the order each declares, whatever the bus is
/// called: a terminal is a place on the instance, and the net wired to it is
/// its net, as Virtuoso connects an instance terminal. An interface port is
/// the net it names, so it joins only a bus of its own declaration. Any
/// other attachment is reported as a width mismatch.
///
/// `terminals_of` supplies each component's terminal names and positions, so a
/// caller that can resolve authored symbol geometry uses it and one that
/// cannot still sees the same rule applied to the placed geometry.
pub fn vector_connectivity(
    buses: &[Bus],
    components: &[Component],
    mut terminals_of: impl FnMut(&Component) -> Vec<(String, Point)>,
) -> VectorConnectivity {
    let declared: Vec<(&Bus, &BusDeclaration)> = buses
        .iter()
        .filter(|bus| bus.validate().is_ok())
        .filter_map(|bus| {
            bus.declaration
                .as_ref()
                .map(|declaration| (bus, declaration))
        })
        .collect();
    // With no declared bus, no terminal has one under it to join or to
    // disagree with, so nobody's terminals need resolving.
    if declared.is_empty() {
        return VectorConnectivity::default();
    }

    let mut parents: Vec<usize> = (0..declared.len()).collect();
    for index in 0..declared.len() {
        for other in (index + 1)..declared.len() {
            if declared[index].1 == declared[other].1
                && buses_touch(declared[index].0, declared[other].0)
            {
                union(&mut parents, index, other);
            }
        }
    }

    let mut nets: Vec<VectorNet> = Vec::new();
    let mut net_of_root: Vec<Option<usize>> = vec![None; declared.len()];
    for (index, &(bus, declaration)) in declared.iter().enumerate() {
        let root = find(&mut parents, index);
        let net_index = match net_of_root[root] {
            Some(net_index) => net_index,
            None => {
                nets.push(VectorNet {
                    declaration: declaration.clone(),
                    attachments: Vec::new(),
                    terminals: Vec::new(),
                });
                net_of_root[root] = Some(nets.len() - 1);
                nets.len() - 1
            }
        };
        for point in &bus.points {
            attach(&mut nets[net_index], *point);
        }
    }

    let mut mismatches = Vec::new();
    let mut terminal_net = crate::fast_hash::FastMap::default();
    for component in components {
        for (owner, declaration, point, by_width) in vector_terminals(component, &mut terminals_of)
        {
            let candidates: Vec<usize> = (0..declared.len())
                .filter(|index| declared[*index].0.contains_point(point))
                .collect();
            if candidates.is_empty() {
                continue;
            }
            let joins = |index: &usize| {
                let bus = declared[*index].1;
                *bus == declaration || (by_width && bus.width() == declaration.width())
            };
            let matching = candidates
                .iter()
                .copied()
                .find(|index| *declared[*index].1 == declaration)
                .or_else(|| candidates.iter().copied().find(joins));
            match matching {
                Some(index) => {
                    let root = find(&mut parents, index);
                    if let Some(net_index) = net_of_root[root] {
                        terminal_net.insert(
                            (component.id, point),
                            VectorTerminal {
                                net_index,
                                declaration,
                            },
                        );
                        attach(&mut nets[net_index], point);
                        if !nets[net_index].terminals.contains(&point) {
                            nets[net_index].terminals.push(point);
                        }
                    }
                }
                None => {
                    let found = candidates
                        .iter()
                        .map(|index| declared[*index].1.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let found_width = candidates
                        .iter()
                        .map(|index| declared[*index].1.width())
                        .max()
                        .unwrap_or(0);
                    mismatches.push(VectorWidthMismatch {
                        point,
                        component: component.id,
                        owner,
                        declared: declaration.to_string(),
                        declared_width: declaration.width(),
                        found,
                        found_width,
                    });
                }
            }
        }
    }

    VectorConnectivity {
        nets,
        mismatches,
        terminal_net,
    }
}

/// The vector-declaring terminals of one component, named as the drawing names
/// them, each with whether it joins a bus by width alone.
///
/// An interface port declares through the name it carries as a net, so it
/// joins only a bus of that name. A placed instance declares through its bound
/// interface: the frozen terminal order is what holds the port names, because
/// the generic terminal labels a placement falls back to when no authored
/// symbol resolves would declare nothing at all. Its terminals join by width.
fn vector_terminals(
    component: &Component,
    terminals_of: &mut impl FnMut(&Component) -> Vec<(String, Point)>,
) -> Vec<(String, BusDeclaration, Point, bool)> {
    if component.kind == ComponentType::Port {
        let Some(spec) = component.port_spec() else {
            return Vec::new();
        };
        let Some(declaration) = declared_vector(&spec.name) else {
            return Vec::new();
        };
        return terminals_of(component)
            .into_iter()
            .next()
            .map(|(_, point)| {
                vec![(
                    format!("Interface port {}", spec.name),
                    declaration,
                    point,
                    false,
                )]
            })
            .unwrap_or_default();
    }
    let drawn = terminals_of(component);
    let bound = component
        .library_cell
        .as_ref()
        .map(|binding| binding.terminal_order.as_slice())
        .filter(|order| order.len() == drawn.len());
    drawn
        .iter()
        .enumerate()
        .filter_map(|(index, (drawn_name, point))| {
            let name = bound.map_or(drawn_name.as_str(), |order| order[index].as_str());
            let declaration = declared_vector(name)?;
            Some((
                format!("Terminal {name} of {}", component.spice_instance_name()),
                declaration,
                *point,
                true,
            ))
        })
        .collect()
}

fn attach(net: &mut VectorNet, point: Point) {
    if !net.attachments.contains(&point) {
        net.attachments.push(point);
    }
}

/// Endpoint contact, exactly as scalar wires join: a shared endpoint or a
/// T-contact connects, and two strokes that merely cross do not.
fn buses_touch(left: &Bus, right: &Bus) -> bool {
    left.points.iter().any(|point| right.contains_point(*point))
        || right.points.iter().any(|point| left.contains_point(*point))
}

fn find(parents: &mut [usize], mut node: usize) -> usize {
    while parents[node] != node {
        parents[node] = parents[parents[node]];
        node = parents[node];
    }
    node
}

fn union(parents: &mut [usize], left: usize, right: usize) {
    let left_root = find(parents, left);
    let right_root = find(parents, right);
    if left_root != right_root {
        parents[right_root.max(left_root)] = right_root.min(left_root);
    }
}

impl Bus {
    /// Nearest grid point on the polyline and its squared distance.
    pub fn nearest_point(&self, point: Point) -> Option<(Point, i128)> {
        self.points
            .windows(2)
            .map(|pair| nearest_lattice_point_on_segment(point, pair[0], pair[1]))
            .map(|candidate| {
                let dx = i128::from(candidate.x) - i128::from(point.x);
                let dy = i128::from(candidate.y) - i128::from(point.y);
                (candidate, dx * dx + dy * dy)
            })
            .min_by_key(|(_, distance)| *distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_validation_checks_source_geometry_and_type() {
        let declaration = BusDeclaration::parse("DATA[7:0]").unwrap();
        let bus = Bus::segment(4, Point::new(0, 0), Point::new(20, 0), Some(declaration)).unwrap();
        let tap = BusTap::new(
            5,
            &bus,
            Point::new(10, 0),
            Point::new(10, 5),
            BusSlice::parse("DATA[3]").unwrap(),
            BusTapOrientation::Down,
        )
        .unwrap();
        assert_eq!(tap.target_kind(), BusTargetKind::Wire);
        assert_eq!(tap.members()[0].to_string(), "DATA[3]");
        assert!(
            BusTap::new(
                6,
                &bus,
                Point::new(10, 1),
                Point::new(10, 5),
                BusSlice::parse("DATA[3]").unwrap(),
                BusTapOrientation::Automatic,
            )
            .is_err()
        );
    }

    #[test]
    fn durable_models_preserve_stable_ids_and_types_through_serde() {
        let bus = Bus::segment(
            41,
            Point::new(-5, 2),
            Point::new(15, 2),
            Some(BusDeclaration::parse("CTRL<0:3>").unwrap()),
        )
        .unwrap();
        let tap = BusTap::new(
            42,
            &bus,
            Point::new(5, 2),
            Point::new(5, 8),
            BusSlice::parse("CTRL<2>").unwrap(),
            BusTapOrientation::Down,
        )
        .unwrap();
        let encoded = serde_json::to_string(&(bus.clone(), tap.clone())).unwrap();
        let decoded: (Bus, BusTap) = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, (bus, tap));
    }

    #[test]
    fn extreme_coordinate_geometry_does_not_overflow() {
        let diagonal = Bus::segment(
            1,
            Point::new(i32::MIN, i32::MIN),
            Point::new(i32::MAX, i32::MAX),
            None,
        )
        .unwrap();
        assert!(diagonal.contains_point(Point::origin()));
        let bus = Bus::segment(
            2,
            Point::new(i32::MIN, i32::MIN),
            Point::new(i32::MAX, i32::MIN),
            None,
        )
        .unwrap();
        let (nearest, distance) = bus.nearest_point(Point::new(i32::MIN, i32::MAX)).unwrap();
        assert!(distance > i128::from(i64::MAX));
        assert_eq!(nearest, Point::new(i32::MIN, i32::MIN));
    }

    #[test]
    fn nearest_point_on_any_angle_bus_is_always_an_exact_lattice_member() {
        let sparse = Bus::segment(20, Point::new(0, 0), Point::new(10, 3), None).unwrap();
        let (sparse_hit, _) = sparse.nearest_point(Point::new(5, 2)).unwrap();
        assert!(sparse.contains_point(sparse_hit));
        assert!(matches!(
            sparse_hit,
            Point { x: 0, y: 0 } | Point { x: 10, y: 3 }
        ));

        let dense = Bus::segment(21, Point::new(0, 0), Point::new(10, 4), None).unwrap();
        let (dense_hit, _) = dense.nearest_point(Point::new(6, 3)).unwrap();
        assert_eq!(dense_hit, Point::new(5, 2));
        assert!(dense.contains_point(dense_hit));
    }
}
