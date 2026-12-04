//! Allocation respects kept names, and each drawing is numbered on its own.

use super::*;

fn request(objects: Vec<AnnotationObject>) -> RenumberRequest {
    RenumberRequest {
        scope: RenumberScope::All,
        order: RenumberOrder::AcrossThenDown,
        objects,
    }
}

#[test]
fn a_kept_name_is_taken_before_any_other_part_is_numbered() {
    for order in [RenumberOrder::AcrossThenDown, RenumberOrder::DownThenAcross] {
        let mut state = AnnotationState::default();
        let mut kept = annotation_object(2, "r1", 20);
        kept.keep = true;
        let mut request = request(vec![kept, annotation_object(1, "R10", 10)]);
        request.order = order;
        let before = state.clone();
        let preview = state.preview_renumbering(&request).unwrap();
        assert_eq!(state, before, "preview must not publish");
        assert_eq!(preview.mappings.len(), 1);
        assert_eq!(preview.mappings[&object_key(1)].new_reference, "R2");
        assert!(!preview.mappings.contains_key(&object_key(2)));
        state.commit_renumbering(&preview, &request).unwrap();
        assert_eq!(
            state.effective_mappings()[&object_key(1)].new_reference,
            "R2"
        );
        assert_eq!(
            serde_json::from_str::<AnnotationState>(&serde_json::to_string(&state).unwrap())
                .unwrap(),
            state
        );
    }
}

/// A block's `R1` and the `R1` of the drawing that places it are two
/// parts: each drawing is numbered from 1, whatever the others hold.
#[test]
fn each_drawing_is_numbered_on_its_own() {
    for owner in ["work/child/schematic", "work/top/extracted"] {
        let mut state = AnnotationState::default();
        let root = annotation_object(1, "R7", 10);
        let mut child = annotation_object(1, "R9", 20);
        child.object = SchematicObjectKey::new(owner, 1).unwrap();
        let request = request(vec![root, child]);
        let preview = state.preview_renumbering(&request).unwrap();
        assert_eq!(preview.mappings[&object_key(1)].new_reference, "R1");
        assert_eq!(
            preview.mappings[&request.objects[1].object].new_reference,
            "R1"
        );
        state.commit_renumbering(&preview, &request).unwrap();
        state.validate().unwrap();
    }
}

/// Two parts of one drawing that share a name are given two names.
#[test]
fn parts_that_share_a_name_are_given_their_own() {
    let mut duplicate = annotation_object(2, "r1", 20);
    duplicate.object = SchematicObjectKey::new("WORK/TOP/SCHEMATIC", 2).unwrap();
    let request = request(vec![annotation_object(1, "R1", 10), duplicate]);
    let preview = AnnotationState::default()
        .preview_renumbering(&request)
        .unwrap();
    assert!(!preview.mappings.contains_key(&object_key(1)));
    assert_eq!(preview.mappings[&object_key(2)].new_reference, "R2");
}

/// A part whose name is already the one it would get is left out of the
/// change, and names that already run in order change nothing.
#[test]
fn names_already_in_order_change_nothing() {
    let state = AnnotationState::default();
    let in_order = request(vec![
        annotation_object(1, "R1", 10),
        annotation_object(2, "R2", 20),
    ]);
    assert!(matches!(
        state.preview_renumbering(&in_order),
        Err(DesignManagementError::NoChanges(_))
    ));
    let gap = request(vec![
        annotation_object(1, "R1", 10),
        annotation_object(2, "R3", 20),
    ]);
    let preview = state.preview_renumbering(&gap).unwrap();
    assert_eq!(preview.mappings.len(), 1);
    assert_eq!(preview.mappings[&object_key(2)].new_reference, "R2");
}

/// The new name each part gets under `order`, in the order the parts were
/// listed.
fn renumbered(objects: Vec<AnnotationObject>, order: RenumberOrder) -> Vec<String> {
    let keys = objects
        .iter()
        .map(|object| object.object.clone())
        .collect::<Vec<_>>();
    let mut request = request(objects);
    request.order = order;
    let preview = AnnotationState::default()
        .preview_renumbering(&request)
        .unwrap();
    keys.iter()
        .map(|key| preview.mappings[key].new_reference.clone())
        .collect()
}

fn placed(id: u64, page: u32, zone: Option<(u32, u32)>, x: i64, y: i64) -> AnnotationObject {
    let mut object = annotation_object(id, &format!("R{}", 100 + id), x);
    object.position = AnnotationPosition { page, zone, x, y };
    object
}

/// A part a little higher at the far right of a zone row is numbered after
/// the parts to its left in that row, not before them: across then down
/// reads the sheet's zone rows, down then across its zone columns.
#[test]
fn the_two_orders_read_a_zoned_sheet_by_its_rows_or_its_columns() {
    let parts = || {
        vec![
            // Zone row 0: low at the left, a step higher at the far right.
            placed(1, 0, Some((0, 0)), 10, 40),
            placed(2, 0, Some((0, 2)), 400, 30),
            // Zone row 1, columns 0 and 1.
            placed(3, 0, Some((1, 0)), 10, 240),
            placed(4, 0, Some((1, 1)), 200, 230),
        ]
    };
    assert_eq!(
        renumbered(parts(), RenumberOrder::AcrossThenDown),
        ["R1", "R2", "R3", "R4"]
    );
    assert_eq!(
        renumbered(parts(), RenumberOrder::DownThenAcross),
        ["R1", "R4", "R2", "R3"]
    );
}

/// Without zones the coordinate itself is the band: across then down is
/// top to bottom, then left to right; down then across the other way.
#[test]
fn a_sheet_without_zones_is_ordered_by_coordinate() {
    let parts = || {
        vec![
            placed(1, 0, None, 10, 40),
            placed(2, 0, None, 400, 30),
            placed(3, 0, None, 200, 40),
        ]
    };
    assert_eq!(
        renumbered(parts(), RenumberOrder::AcrossThenDown),
        ["R2", "R1", "R3"]
    );
    assert_eq!(
        renumbered(parts(), RenumberOrder::DownThenAcross),
        ["R1", "R3", "R2"]
    );
}

/// Sheets are numbered in page order, whatever their identities sort as:
/// the top of the second page comes after the bottom of the first.
#[test]
fn sheets_are_numbered_in_page_order() {
    let [first, second] = [SheetId::new(), SheetId::new()];
    let on = |id, sheet, page, y| {
        let mut object = placed(id, page, None, 10, y);
        object.sheet_id = Some(sheet);
        object
    };
    for order in [RenumberOrder::AcrossThenDown, RenumberOrder::DownThenAcross] {
        assert_eq!(
            renumbered(
                vec![
                    on(1, second, 1, 0),
                    on(2, first, 0, 900),
                    on(3, first, 0, 10)
                ],
                order
            ),
            ["R3", "R2", "R1"]
        );
    }
}
