//! Count matching occurrences on the compact hierarchy graph. Only the
//! requested page materializes occurrence paths and editable rows.

use super::{Part, ToleranceTarget};
use crate::state::{CellViewRef, InstancePath, workspace::DesignProjection};
use rspice_design::schematic::tolerance::{part_tolerance, supports_tolerance};
use std::collections::HashMap;
use std::sync::Arc;

// A refused configuration can leave the root drawing without a graph node.
type Node = Option<usize>;

#[derive(Debug)]
struct Definition {
    row: Part,
    name: String,
    value: String,
}

#[derive(Debug, Default)]
pub(super) struct Index {
    parts: HashMap<Node, Arc<[Definition]>>,
    configured: bool,
}

impl Index {
    pub(super) fn new(design: &DesignProjection) -> Self {
        let graph = &design.hierarchy_resolution().occurrences;
        let mut drawings = HashMap::new();
        let mut include = |view: &CellViewRef, node: Node, count: usize| {
            let (_, nodes, placements) = drawings
                .entry(view.key().to_ascii_lowercase())
                .or_insert_with(|| (view.clone(), Vec::new(), 0_usize));
            nodes.push(node);
            *placements = placements.saturating_add(count);
        };
        include(design.root(), graph.root(), 1);
        for binding in design.plan().distinct_bindings() {
            let path = binding.instance_path();
            if !path.is_root()
                && let Some((node, _)) = graph.find(path)
            {
                include(
                    binding.resolved_reference(),
                    Some(node),
                    graph.occurrences_of(node),
                );
            }
        }
        let mut index = Self::default();
        for (key, sheet) in design.schematic_buffers() {
            let Some((view, nodes, placements)) = drawings.remove(&key.to_ascii_lowercase()) else {
                continue;
            };
            let mut parts = Vec::new();
            for c in &sheet.document().components {
                if !supports_tolerance(c.kind) {
                    continue;
                }
                let row = Part {
                    path: String::new(),
                    value: c.value.clone(),
                    setting: part_tolerance(&rspice_design::parameters::parse_params_string(
                        &c.params,
                    )),
                    target: ToleranceTarget {
                        cell_view: view.clone(),
                        occurrence: None,
                        component_id: c.id,
                        name: c.name.clone(),
                        params: c.params.clone(),
                        placements,
                    },
                };
                index.configured |= row.configured();
                parts.push(Definition {
                    row,
                    name: c.name.to_lowercase(),
                    value: c.value.to_lowercase(),
                });
            }
            if !parts.is_empty() {
                let parts: Arc<[Definition]> = parts.into();
                for node in nodes {
                    index.parts.insert(node, Arc::clone(&parts));
                }
            }
        }
        index
    }

    pub(super) fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    pub(super) fn has_configured(&self) -> bool {
        self.configured
    }

    pub(super) fn page(
        &self,
        design: &DesignProjection,
        all: bool,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> (Vec<Part>, usize) {
        let root = design.hierarchy_resolution().occurrences.root();
        let mut page = Page {
            design,
            index: self,
            filter: Filter {
                all,
                query: query.trim().to_lowercase(),
                scratch: String::new(),
            },
            counts: HashMap::new(),
            skip: offset,
            limit,
            rows: Vec::new(),
        };
        let total = page.count(root, 0);
        if offset < total && limit != 0 {
            page.emit(root, 0, &InstancePath::root());
        }
        (page.rows, total)
    }
}

struct Filter {
    all: bool,
    query: String,
    scratch: String,
}

impl Filter {
    // Every path passed to the next level ends in slash. The only part
    // that can still match across that boundary is its longest suffix
    // that starts the query. The full length means a match already found.
    fn child(&mut self, prefix: usize, root: bool, name: &str) -> usize {
        if prefix == self.query.len() {
            return prefix;
        }
        self.scratch.clear();
        self.scratch.push_str(&self.query[..prefix]);
        if root {
            self.scratch.push('/');
        }
        self.scratch
            .extend(name.chars().flat_map(char::to_lowercase));
        self.scratch.push('/');
        if self.scratch.contains(&self.query) {
            return self.query.len();
        }
        self.query
            .match_indices('/')
            .rev()
            .map(|(at, _)| at + 1)
            .find(|&len| self.scratch.ends_with(&self.query[..len]))
            .unwrap_or(0)
    }

    fn matches(&mut self, prefix: usize, part: &Definition) -> bool {
        if !self.all && !part.row.configured() {
            return false;
        }
        if prefix == self.query.len() || part.value.contains(&self.query) {
            return true;
        }
        if prefix == 0 {
            return part.name.contains(&self.query);
        }
        self.scratch.clear();
        self.scratch.push_str(&self.query[..prefix]);
        self.scratch.push_str(&part.name);
        self.scratch.contains(&self.query)
    }
}

struct Page<'a> {
    design: &'a DesignProjection,
    index: &'a Index,
    filter: Filter,
    counts: HashMap<(Node, usize), usize>,
    skip: usize,
    limit: usize,
    rows: Vec<Part>,
}

impl Page<'_> {
    fn count(&mut self, node: Node, prefix: usize) -> usize {
        if let Some(&known) = self.counts.get(&(node, prefix)) {
            return known;
        }
        let mut total = self
            .index
            .parts
            .get(&node)
            .into_iter()
            .flat_map(|parts| parts.iter())
            .filter(|part| self.filter.matches(prefix, part))
            .count();
        let graph = &self.design.hierarchy_resolution().occurrences;
        if let Some(id) = node {
            for (name, child) in graph.placed(id) {
                let next = self.filter.child(prefix, node == graph.root(), name);
                total = total.saturating_add(self.count(Some(child), next));
            }
        }
        self.counts.insert((node, prefix), total);
        total
    }

    fn emit(&mut self, node: Node, prefix: usize, path: &InstancePath) {
        if let Some(parts) = self.index.parts.get(&node) {
            for part in parts.iter() {
                if !self.filter.matches(prefix, part) {
                    continue;
                }
                if self.skip != 0 {
                    self.skip -= 1;
                    continue;
                }
                let mut row = part.row.clone();
                if path.is_root() {
                    row.path.clone_from(&row.target.name);
                } else {
                    row.path = format!("{path}/{}", row.target.name);
                    row.target.occurrence = Some(path.clone());
                    if let Some(binding) = self.design.plan().binding(path) {
                        row.target
                            .cell_view
                            .clone_from(binding.resolved_reference());
                    }
                }
                self.rows.push(row);
                if self.rows.len() == self.limit {
                    return;
                }
            }
        }
        let graph = &self.design.hierarchy_resolution().occurrences;
        if let Some(id) = node {
            for (name, child) in graph.placed(id) {
                let next = self.filter.child(prefix, path.is_root(), name);
                let count = self.counts[&(Some(child), next)];
                if self.skip >= count {
                    self.skip -= count;
                } else if let Ok(at) = path.child(name) {
                    self.emit(Some(child), next, &at);
                    if self.rows.len() == self.limit {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        Cell, ComponentType, LibraryCellInstance, Point, SchematicState, View, ViewType,
    };
    use crate::workbench::simulate::test_host::SimulateTestHost;

    // Four nested levels, one shared resistor at the bottom. The top has
    // an unconfigured capacitor so root addressing and both scopes matter.
    fn nested(width: i32) -> Arc<DesignProjection> {
        let mut model = SimulateTestHost::default().model;
        let library = model.workspace.content.project.root_library.clone();
        let mut sheet = SchematicState::default();
        sheet.add_component(ComponentType::Resistor, Point::new(50, 0));
        let resistor = &mut sheet.document_mut_for_test().components[0];
        resistor.params = "tol=3 tol_dist=uniform".into();
        resistor.value = "17k".into();
        for depth in (1..=4).rev() {
            let name = format!("layer{depth}");
            let mut cell = Cell::new(&name);
            cell.add_view(View::new("schematic", ViewType::Schematic));
            model
                .library_manager
                .edit_library(&library)
                .expect("project library")
                .add_cell(cell);
            model.workspace.insert_schematic_editor(
                CellViewRef::new(&library, &name, "schematic").key(),
                sheet,
            );
            sheet = SchematicState::default();
            for i in 0..width {
                sheet.add_library_cell_component(
                    Point::new(i * 100, 0),
                    LibraryCellInstance::new(&library, &name, "schematic"),
                );
            }
        }
        sheet.add_component(ComponentType::Capacitor, Point::new(50, 200));
        model.schematic = sheet;
        model
            .plan_inspect_design_projection()
            .expect("nested design")
    }

    #[test]
    fn last_page_and_exact_lookup_of_a_million_shared_occurrences() {
        let design = nested(32);
        let index = Index::new(&design);
        assert!(!index.is_empty());
        assert!(index.has_configured());
        let total = 32_usize.pow(4);
        let (last, count) = index.page(&design, false, "", total - 1, 10);
        assert_eq!(count, total);
        assert_eq!(last.len(), 1);
        let row = &last[0];
        assert_eq!(row.path, "/X32/X32/X32/X32/R1");
        assert_eq!(row.target.placements, total);
        assert_eq!(
            row.target.occurrence.as_ref().unwrap().to_string(),
            "/X32/X32/X32/X32"
        );
        let (exact, count) = index.page(&design, false, " /x32/X32/x32/x32/R1 ", 0, 8);
        assert_eq!(count, 1);
        assert_eq!(exact[0].target, row.target);
        assert_eq!(index.page(&design, true, "17K", 0, 0).1, total);
        assert_eq!(index.page(&design, true, "missing", 0, 8).1, 0);
        assert!(index.page(&design, true, "", usize::MAX, 8).0.is_empty());
        let (first, count) = index.page(&design, true, "", 0, 1);
        assert_eq!(count, total + 1);
        assert_eq!(first[0].path, "C1");
        assert_eq!(first[0].target.occurrence, None);
        assert_eq!(first[0].target.placements, 1);
    }

    #[test]
    fn filtered_pages_follow_literal_path_and_value_matches_in_placement_order() {
        let design = nested(3);
        let index = Index::new(&design);
        let (rows, count) = index.page(&design, true, "", 0, usize::MAX);
        assert_eq!(count, 82);
        for query in [
            "", "x2", "x1/x1/x2", "3/x1/x2", "/x2/x2/", "x2/r", "17k", "c1",
        ] {
            for all in [false, true] {
                let expected: Vec<_> = rows
                    .iter()
                    .filter(|row| {
                        (all || row.configured())
                            && (row.path.to_lowercase().contains(query)
                                || row.value.to_lowercase().contains(query))
                    })
                    .map(|row| &row.path)
                    .collect();
                let (page, count) = index.page(&design, all, query, 1, 5);
                assert_eq!(count, expected.len(), "{query}");
                assert!(
                    page.iter()
                        .map(|row| &row.path)
                        .eq(expected.into_iter().skip(1).take(5)),
                    "{query}"
                );
            }
        }
    }
}
