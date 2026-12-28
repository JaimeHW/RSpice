//! What the drawing's points and wires join by touching.
//!
//! The one rule for contact: a wire joins every pin, wire vertex, dot, label
//! and tap end that stands on it. Wires whose runs only cross stay apart.
//! Names join nets too, and come after: see [`super::names`].

use rspice_design_model::Point;

use crate::fast_hash::{FastMap, FastSet, xy_order};
use crate::schematic::wire::{Wire, WireSegment};

/// The points of a drawing that can be nodes, and which of them touch.
pub(crate) struct Contacts {
    /// In order by (x, y), each once.
    points: Vec<Point>,
    /// Whether a point is a conductor: a wire's vertex or a pin, or anything
    /// else that one of those touches.
    is_node: Vec<bool>,
    parent: Vec<usize>,
}

impl Contacts {
    /// Trace `wires` with the `pins` and the `marks` on them. A pin is a node
    /// even on its own; a mark, a dot, label or tap end, only where a wire or
    /// pin is. Nothing joins at a point of `apart`.
    ///
    /// Only the points something stands at are looked at: a wire's own run
    /// between them holds nothing that could join it.
    pub(crate) fn trace<'a>(
        wires: impl Iterator<Item = &'a Wire> + Clone,
        pins: impl Iterator<Item = Point>,
        marks: impl Iterator<Item = Point>,
        apart: &FastSet<Point>,
    ) -> Self {
        let mut marked: Vec<(Point, bool)> = wires
            .clone()
            .flat_map(|wire| wire.points.iter().copied())
            .chain(pins)
            .map(|point| (point, true))
            .chain(marks.map(|point| (point, false)))
            .collect();
        marked.sort_unstable_by_key(|&(point, _)| xy_order(point));
        let mut points: Vec<Point> = Vec::with_capacity(marked.len());
        let mut is_node: Vec<bool> = Vec::with_capacity(marked.len());
        for (point, conductor) in marked {
            if points.last() == Some(&point) {
                if let Some(node) = is_node.last_mut() {
                    *node |= conductor;
                }
            } else {
                points.push(point);
                is_node.push(conductor);
            }
        }
        let parent = (0..points.len()).collect();
        let mut contacts = Self {
            points,
            is_node,
            parent,
        };
        contacts.join_along(wires, apart);
        contacts
    }

    /// Join the points on each run of `wires`, one to the next along it. Both
    /// ends of a run are among them.
    fn join_along<'a>(&mut self, wires: impl Iterator<Item = &'a Wire>, apart: &FastSet<Point>) {
        // The points that join a run when they lie on it, by row and by
        // column, each in order along its line because the points are.
        let mut by_row: FastMap<i32, Vec<(i32, usize)>> = FastMap::default();
        let mut by_column: FastMap<i32, Vec<(i32, usize)>> = FastMap::default();
        let mut joining: Vec<usize> = Vec::new();
        for (index, point) in self.points.iter().enumerate() {
            if apart.contains(point) {
                continue;
            }
            by_row.entry(point.y).or_default().push((point.x, index));
            by_column.entry(point.x).or_default().push((point.y, index));
            joining.push(index);
        }
        let between = |line: Option<&Vec<(i32, usize)>>, from: i32, to: i32| {
            let line = line.map_or(&[][..], Vec::as_slice);
            let low = line.partition_point(|&(at, _)| at < from.min(to));
            let high = line.partition_point(|&(at, _)| at <= from.max(to));
            line[low..high]
                .iter()
                .map(|&(_, index)| index)
                .collect::<Vec<_>>()
        };
        for run in wires.flat_map(|wire| wire.points.windows(2)) {
            let (a, b) = (run[0], run[1]);
            let on_run = if a.y == b.y {
                between(by_row.get(&a.y), a.x, b.x)
            } else if a.x == b.x {
                between(by_column.get(&a.x), a.y, b.y)
            } else {
                // A slanted run joins what stands on it just the same.
                #[cfg(feature = "work-observation")]
                rspice_design_model::work_tally::record(|work| {
                    work.connectivity_steps += joining.len();
                });
                let segment = WireSegment::new(a, b);
                joining
                    .iter()
                    .copied()
                    .filter(|&index| segment.contains_point(self.points[index]))
                    .collect()
            };
            for pair in on_run.windows(2) {
                self.link(pair[0], pair[1]);
            }
        }
    }

    fn link(&mut self, a: usize, b: usize) {
        #[cfg(feature = "work-observation")]
        rspice_design_model::work_tally::record(|work| work.connectivity_steps += 1);
        self.is_node[a] = true;
        self.is_node[b] = true;
        let (a, b) = (self.root(a), self.root(b));
        if a != b {
            self.parent[a.max(b)] = a.min(b);
        }
    }

    fn root(&mut self, mut node: usize) -> usize {
        while self.parent[node] != node {
            #[cfg(feature = "work-observation")]
            rspice_design_model::work_tally::record(|work| work.connectivity_steps += 1);
            self.parent[node] = self.parent[self.parent[node]];
            node = self.parent[node];
        }
        node
    }

    /// Every node with the number of the net it is on. Nets are numbered from
    /// 1 in the order of each one's first point by (x, y): the names of the
    /// nets nobody named follow from it.
    pub(crate) fn into_nets(mut self) -> (FastMap<Point, usize>, usize) {
        let mut number_of_root: Vec<usize> = vec![0; self.points.len()];
        let mut count = 0;
        let mut net_of: FastMap<Point, usize> = FastMap::default();
        net_of.reserve(self.points.len());
        for index in 0..self.points.len() {
            if !self.is_node[index] {
                continue;
            }
            let root = self.root(index);
            if number_of_root[root] == 0 {
                count += 1;
                number_of_root[root] = count;
            }
            net_of.insert(self.points[index], number_of_root[root]);
        }
        (net_of, count)
    }
}
