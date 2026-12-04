//! Borrowed geometry and visibility for the active schematic sheet.

use super::symbol_context::SchematicSymbolContext;
use crate::session::{canvas_cache::CanvasCache, visibility::SchematicReviewMarkerVisibility};
use rspice_design::schematic::{
    component_display::SchematicParameterLabelVisibility,
    design_note::{DesignNote, DesignNoteKind, DesignReviewState},
    document::SchematicDocument,
    junction_candidates::{collect_junction_candidates, nearest_junction_candidate},
};
use rspice_design_model::{Point, design_management::SheetCatalog};
use std::borrow::Cow;

#[derive(Clone, Copy)]
pub struct DesignView<'a> {
    pub document: &'a SchematicDocument,
    pub canvas_cache: Option<&'a CanvasCache>,
    pub sheet_catalog: Option<&'a SheetCatalog>,
    pub review_markers: SchematicReviewMarkerVisibility,
    /// Which instance names and values the canvas letters, so a click finds
    /// a part's name or value only where one is drawn.
    pub parameter_labels: SchematicParameterLabelVisibility,
}

/// Unassigned objects belong to the active sheet; legacy views without an
/// active sheet expose their whole document.
pub fn object_is_on_active_sheet(catalog: Option<&SheetCatalog>, object_id: u64) -> bool {
    let Some(catalog) = catalog else {
        return true;
    };
    let Some(active) = catalog.active_sheet_id() else {
        return true;
    };
    catalog.sheet_for_object(object_id).unwrap_or(active) == active
}

impl<'a> DesignView<'a> {
    pub fn object_is_visible(&self, object_id: u64) -> bool {
        object_is_on_active_sheet(self.sheet_catalog, object_id)
    }

    /// [`Self::object_is_visible`] for a pass over every object: the objects
    /// the catalog assigns to another sheet are listed once, in id order, so
    /// each question searches that list rather than the catalog's map.
    pub fn visibility_test(&self) -> impl Fn(u64) -> bool + use<> {
        let elsewhere = self
            .sheet_catalog
            .and_then(|catalog| {
                let active = catalog.active_sheet_id()?;
                Some(
                    catalog
                        .object_assignments()
                        .iter()
                        .filter(|&(_, &sheet)| sheet != active)
                        .map(|(&id, _)| id)
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        move |object_id| elsewhere.binary_search(&object_id).is_err()
    }

    pub fn objects_on_active_sheet<'b, T: Clone>(
        &self,
        objects: &'b [T],
        id: impl Fn(&T) -> u64,
    ) -> Cow<'b, [T]> {
        if objects
            .iter()
            .all(|object| self.object_is_visible(id(object)))
        {
            Cow::Borrowed(objects)
        } else {
            Cow::Owned(
                objects
                    .iter()
                    .filter(|object| self.object_is_visible(id(object)))
                    .cloned()
                    .collect(),
            )
        }
    }

    /// The objects the active sheet draws, borrowed in authored order. Unlike
    /// [`Self::objects_on_active_sheet`] it never copies an object, so a
    /// per-frame query over a multi-sheet drawing allocates only the list.
    pub fn visible_objects<'b, T>(&self, objects: &'b [T], id: impl Fn(&T) -> u64) -> Vec<&'b T> {
        objects
            .iter()
            .filter(|object| self.object_is_visible(id(object)))
            .collect()
    }

    pub fn active_wire_at(&self, point: Point) -> Option<u64> {
        if let Some(cache) = self.canvas_cache {
            return cache
                .wire_indices_at_point(point)
                .into_iter()
                .filter_map(|index| self.document.wires.get(index))
                .find(|wire| self.object_is_visible(wire.id) && wire.contains_point(point))
                .map(|wire| wire.id);
        }
        self.document.wires.iter().find_map(|wire| {
            (self.object_is_visible(wire.id) && wire.contains_point(point)).then_some(wire.id)
        })
    }

    /// Whether `point` is on a signal of this sheet a net label can name: a
    /// wire, a bus or a pin end.
    pub fn names_a_signal_at(&self, symbols: &SchematicSymbolContext, point: Point) -> bool {
        self.active_wire_at(point).is_some()
            || self
                .document
                .buses
                .iter()
                .any(|bus| self.object_is_visible(bus.id) && bus.contains_point(point))
            || self.pin_end_near(symbols, point, 0).is_some()
    }

    pub fn active_junction_at(&self, point: Point) -> Option<u64> {
        self.document
            .junctions
            .iter()
            .find(|junction| junction.pos == point && self.object_is_visible(junction.id))
            .map(|junction| junction.id)
    }

    /// Only visible conductors contribute explicit-junction targets, so the
    /// crossings are found among the active sheet's conductors and held per
    /// sheet scope; a set found across the whole document could not tell
    /// which crossings one sheet draws.
    pub fn nearest_junction_candidate(&self, point: Point, radius: i32) -> Option<Point> {
        let find = || {
            let wires = self.objects_on_active_sheet(&self.document.wires, |wire| wire.id);
            collect_junction_candidates(wires.as_ref())
        };
        let candidates = match self.canvas_cache {
            Some(cache) => {
                let scope = self
                    .sheet_catalog
                    .map(|catalog| (catalog.active_sheet_id(), catalog.revision()));
                cache.junction_candidates(scope, find)
            }
            None => std::sync::Arc::new(find()),
        };
        nearest_junction_candidate(&candidates, point, radius)
    }

    /// The pin end nearest `point` within `radius`, of a part on this sheet,
    /// as its part's id and the pin's terminal name, with each part's pins
    /// resolved through the symbols the canvas draws.
    pub fn pin_end_near(
        &self,
        symbols: &SchematicSymbolContext,
        point: Point,
        radius: i32,
    ) -> Option<(u64, String)> {
        let reach = i64::from(radius.max(0)).pow(2);
        self.document
            .components
            .iter()
            .filter(|component| self.object_is_visible(component.id))
            .flat_map(|component| {
                symbols
                    .named_terminal_points(component)
                    .into_iter()
                    .map(move |(pin, end)| (component.id, pin, end))
            })
            .map(|(id, pin, end)| {
                let (dx, dy) = (
                    i64::from(end.x) - i64::from(point.x),
                    i64::from(end.y) - i64::from(point.y),
                );
                (dx * dx + dy * dy, id, pin)
            })
            .filter(|(distance, ..)| *distance <= reach)
            .min_by_key(|(distance, ..)| *distance)
            .map(|(_, id, pin)| (id, pin))
    }

    pub fn active_wire_point_is_draggable(&self, point: Point) -> bool {
        self.active_junction_at(point).is_some()
            || self
                .document
                .wires
                .iter()
                .any(|wire| self.object_is_visible(wire.id) && wire.points.contains(&point))
    }

    pub fn visible_design_notes(&self) -> Cow<'a, [DesignNote]> {
        let active = self.objects_on_active_sheet(&self.document.design_notes, |note| note.id);
        if self.review_markers == SchematicReviewMarkerVisibility::All {
            return active;
        }
        Cow::Owned(
            active
                .iter()
                .filter(|note| design_note_visible(note, self.review_markers))
                .cloned()
                .collect(),
        )
    }
}

pub fn design_note_visible(note: &DesignNote, visibility: SchematicReviewMarkerVisibility) -> bool {
    if note.kind != DesignNoteKind::ReviewNote {
        return true;
    }
    match visibility {
        SchematicReviewMarkerVisibility::Hidden => false,
        SchematicReviewMarkerVisibility::All => true,
        SchematicReviewMarkerVisibility::OpenAndAssigned => {
            note.review.as_ref().is_some_and(|review| {
                review.state == DesignReviewState::Open || review.assignee.is_some()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::wire::Wire;
    use rspice_design_model::design_management::SheetDefinition;

    fn view(document: &SchematicDocument) -> DesignView<'_> {
        DesignView {
            document,
            canvas_cache: None,
            sheet_catalog: None,
            review_markers: SchematicReviewMarkerVisibility::All,
            parameter_labels: Default::default(),
        }
    }

    #[test]
    fn junction_candidates_use_only_active_sheet_conductors() {
        let document = SchematicDocument {
            wires: vec![
                Wire::new(1, vec![Point::new(0, 20), Point::new(40, 20)]),
                Wire::new(2, vec![Point::new(20, 0), Point::new(20, 40)]),
                Wire::new(3, vec![Point::new(0, 0), Point::new(40, 40)]),
            ],
            ..Default::default()
        };
        assert_eq!(
            view(&document).nearest_junction_candidate(Point::new(19, 21), 4),
            Some(Point::new(20, 20))
        );
        assert_eq!(
            view(&document).nearest_junction_candidate(Point::new(100, 100), 4),
            None
        );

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
            .assign_objects(catalog.revision(), sheets[1], [2, 3])
            .unwrap();
        catalog.set_active(sheets[0]).unwrap();
        assert_eq!(
            DesignView {
                sheet_catalog: Some(&catalog),
                ..view(&document)
            }
            .nearest_junction_candidate(Point::new(20, 20), 4),
            None,
            "hidden conductors cannot create a visible crossing"
        );
        catalog
            .assign_objects(catalog.revision(), sheets[0], [2])
            .unwrap();
        assert_eq!(
            DesignView {
                sheet_catalog: Some(&catalog),
                ..view(&document)
            }
            .nearest_junction_candidate(Point::new(20, 20), 4),
            Some(Point::new(20, 20))
        );
    }

    /// Crossings held by the canvas cache are found once per sheet scope, and
    /// afresh when the scope changes: a conductor assigned to the active
    /// sheet, or the other sheet opened.
    #[test]
    fn held_junction_candidates_follow_the_sheet_scope() {
        let document = SchematicDocument {
            wires: vec![
                Wire::new(1, vec![Point::new(0, 20), Point::new(40, 20)]),
                Wire::new(2, vec![Point::new(20, 0), Point::new(20, 40)]),
                Wire::new(3, vec![Point::new(0, 0), Point::new(40, 40)]),
            ],
            ..Default::default()
        };
        let mut session = crate::session::EditorSession::default();
        session.ensure_canvas_cache(&document, 1);
        let cache = session.canvas_cache(1).expect("built for this topology");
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
        // An unassigned conductor belongs to whichever sheet is active, so
        // every wire is placed: Sheet 1 holds the horizontal, Sheet 2 the
        // vertical and the diagonal.
        catalog
            .assign_objects(catalog.revision(), sheets[0], [1])
            .unwrap();
        catalog
            .assign_objects(catalog.revision(), sheets[1], [2, 3])
            .unwrap();
        catalog.set_active(sheets[0]).unwrap();
        let nearest = |catalog: &SheetCatalog| {
            DesignView {
                document: &document,
                canvas_cache: Some(cache),
                sheet_catalog: Some(catalog),
                review_markers: SchematicReviewMarkerVisibility::All,
                parameter_labels: Default::default(),
            }
            .nearest_junction_candidate(Point::new(20, 20), 4)
        };

        assert_eq!(nearest(&catalog), None);
        let scope = Some((catalog.active_sheet_id(), catalog.revision()));
        let _ = cache.junction_candidates(scope, || unreachable!("held for this scope"));

        catalog
            .assign_objects(catalog.revision(), sheets[0], [2])
            .unwrap();
        assert_eq!(nearest(&catalog), Some(Point::new(20, 20)));
        catalog.set_active(sheets[1]).unwrap();
        assert_eq!(nearest(&catalog), None, "Sheet 2 holds only the diagonal");

        // A conductor drawn on Sheet 2 is a new topology; the cache rebuilt
        // for it finds the new crossing rather than the scope's held set.
        let mut grown = document.clone();
        grown
            .wires
            .push(Wire::new(4, vec![Point::new(0, 20), Point::new(40, 20)]));
        session.ensure_canvas_cache(&grown, 2);
        let view = DesignView {
            document: &grown,
            canvas_cache: Some(session.canvas_cache(2).expect("rebuilt")),
            sheet_catalog: Some(&catalog),
            review_markers: SchematicReviewMarkerVisibility::All,
            parameter_labels: Default::default(),
        };
        assert_eq!(
            view.nearest_junction_candidate(Point::new(20, 20), 4),
            Some(Point::new(20, 20))
        );
    }

    #[test]
    fn endpoint_and_t_contacts_are_not_explicit_junction_targets() {
        let document = SchematicDocument {
            wires: vec![
                Wire::new(1, vec![Point::new(0, 20), Point::new(40, 20)]),
                Wire::new(2, vec![Point::new(20, 20), Point::new(20, 40)]),
            ],
            ..Default::default()
        };
        assert_eq!(
            view(&document).nearest_junction_candidate(Point::new(20, 20), 4),
            None
        );
    }

    #[test]
    fn review_marker_visibility_preserves_non_review_documentation() {
        let plain = DesignNote::new(
            10,
            Point::origin(),
            DesignNoteKind::PlainText,
            "Bias network",
        )
        .expect("plain note");
        let mut review = DesignNote::new(
            11,
            Point::origin(),
            DesignNoteKind::ReviewNote,
            "Check startup margin",
        )
        .expect("review note");

        assert!(design_note_visible(
            &plain,
            SchematicReviewMarkerVisibility::Hidden
        ));
        assert!(design_note_visible(
            &review,
            SchematicReviewMarkerVisibility::OpenAndAssigned
        ));
        review
            .assign_review(Some("Analog design"))
            .expect("assign note");
        review
            .set_review_state(DesignReviewState::Resolved)
            .expect("resolve note");
        assert!(design_note_visible(
            &review,
            SchematicReviewMarkerVisibility::OpenAndAssigned
        ));
        review
            .assign_review(None::<String>)
            .expect("clear assignment");
        assert!(!design_note_visible(
            &review,
            SchematicReviewMarkerVisibility::OpenAndAssigned
        ));
        assert!(design_note_visible(
            &review,
            SchematicReviewMarkerVisibility::All
        ));
        assert!(!design_note_visible(
            &review,
            SchematicReviewMarkerVisibility::Hidden
        ));
    }
}
