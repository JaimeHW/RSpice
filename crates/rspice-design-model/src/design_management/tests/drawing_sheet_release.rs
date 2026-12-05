//! Drawing-sheet numbering and release-control compatibility tests.
//!
//! These cases keep catalog page authority and strict calendar validation
//! together without growing the broader design-management test module.

use super::*;

#[test]
fn sheet_page_numbers_follow_catalog_order() {
    let mut catalog = SheetCatalog::default();
    let first = catalog.create_sheet(sheet("Input"), None).unwrap();
    let second = catalog.create_sheet(sheet("Output"), Some(first)).unwrap();

    assert_eq!(catalog.page_number_and_count(first), Some((1, 2)));
    assert_eq!(catalog.page_number_and_count(second), Some((2, 2)));

    catalog
        .reorder(catalog.revision(), vec![second, first])
        .unwrap();

    assert_eq!(catalog.page_number_and_count(second), Some((1, 2)));
    assert_eq!(catalog.page_number_and_count(first), Some((2, 2)));
}

#[test]
fn drawing_sheet_document_control_is_calendar_strict() {
    // An unreleased document has no revision index and no date yet; its
    // Document status says where it stands.
    let control = DrawingSheetDocumentControl::default();
    assert_eq!(control.revision_index(), "");
    assert_eq!(control.revision_date_utc, "");
    control.validate().unwrap();

    let invalid_date = DrawingSheetDocumentControl {
        revision: "A".to_owned(),
        revision_date_utc: "2026-02-30".to_owned(),
        status: DrawingSheetReleaseStatus::InReview,
        change_reference: "ECO-1042".to_owned(),
    };
    assert_eq!(
        invalid_date.validate().unwrap_err().to_string(),
        "The date must be a calendar date written YYYY-MM-DD."
    );

    let released_draft = DrawingSheetDocumentControl {
        revision_date_utc: "2026-08-04".to_owned(),
        status: DrawingSheetReleaseStatus::Released,
        ..DrawingSheetDocumentControl::default()
    };
    assert_eq!(
        released_draft.validate().unwrap_err().to_string(),
        "A released or withdrawn document needs a revision."
    );
    let undated = DrawingSheetDocumentControl {
        revision: "B".to_owned(),
        status: DrawingSheetReleaseStatus::Obsolete,
        ..DrawingSheetDocumentControl::default()
    };
    assert_eq!(
        undated.validate().unwrap_err().to_string(),
        "A released or withdrawn document needs a date."
    );

    let released = DrawingSheetDocumentControl {
        revision: "B".to_owned(),
        revision_date_utc: "2026-08-04".to_owned(),
        status: DrawingSheetReleaseStatus::Released,
        change_reference: "ECO-1042".to_owned(),
    };
    released.validate().unwrap();
    assert_eq!(released.revision_index(), "B");

    // A released document must name its index.
    let unindexed = DrawingSheetDocumentControl {
        revision: String::new(),
        ..released.clone()
    };
    assert!(matches!(
        unindexed.validate(),
        Err(DesignManagementError::DocumentControl(message)) if message.contains("revision")
    ));
}

/// A size name is refused in the words the person naming the size can act
/// on: which characters it cannot hold, or how long it can be.
#[test]
fn a_size_name_is_refused_in_plain_words() {
    let named = |name: &str| {
        SchematicSheetFormat::try_custom(name, 300_000, 500_000, SchematicPageOrientation::Portrait)
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    assert_eq!(
        named("Panel A/B"),
        Err(r#"A size name cannot contain \ / : * ? " < > or |."#.to_owned())
    );
    let longest = "P".repeat(MAX_DRAWING_SHEET_PRESET_NAME_CHARS);
    assert_eq!(named(&longest), Ok(()));
    assert_eq!(
        named(&format!("{longest}Q")),
        Err("A size name can be at most 48 characters long.".to_owned())
    );
}
