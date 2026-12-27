//! Electrical net identity and conductor membership.

use rspice_design_model::Point;
use std::collections::HashSet;

/// Represents an electrical net (set of connected points)

#[derive(Debug, Clone)]
pub struct Net {
    /// Unique identifier for this net
    pub id: usize,

    /// All grid points that belong to this net
    pub points: HashSet<Point>,

    /// The name the drawing gives it: of the names written on it, the one it
    /// carries. `None` for a net nobody named.
    pub label: Option<String>,

    /// Whether that name is one node in every cell that writes it.
    pub global: bool,

    /// The number an unnamed net is called by: its identity, unless a name
    /// written in the drawing reads the same.
    pub number: usize,

    /// Conductors belonging to this net, for a finding or a highlight that has
    /// to name the drawn object rather than the node.
    pub wires: Vec<u64>,
}

impl Net {
    /// Create a new empty net
    pub fn new(id: usize) -> Self {
        Self {
            id,
            points: HashSet::new(),
            label: None,
            global: false,
            number: id,
            wires: Vec::new(),
        }
    }

    /// Add a point to this net
    pub fn add_point(&mut self, point: Point) {
        self.points.insert(point);
    }

    /// Get SPICE node name
    ///
    /// Returns:
    /// - "0" for ground nets
    /// - User label if provided
    /// - "net{number}" otherwise
    pub fn spice_name(&self) -> String {
        if let Some(ref label) = self.label {
            // The extractor merges these same nets into the ground net.
            if crate::schematic::ground_names::is_ground_reference(label) {
                return "0".to_string();
            }
            return label.clone();
        }
        format!("net{}", self.number)
    }
}
