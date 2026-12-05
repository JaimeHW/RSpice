//! The fields ISO 7200 gives a title block, and the sheets and sealed
//! organization templates written before the field set last changed.

use super::*;

#[test]
fn paper_size_names_the_sheet_as_iso_7200_writes_it() {
    let field = DrawingSheetTitleFieldId::PaperSize;
    assert!(DrawingSheetTitleFieldId::ALL.contains(&field));
    assert_eq!(field.display_label(), "Paper size");
    assert!(!field.policy().required_visible);
    assert_eq!(
        field.policy().value_authority,
        DrawingSheetTitleFieldValueAuthority::Automatic
    );
    assert!(
        !field.visible_by_default(),
        "an optional field that restates the sheet in hand waits until a sheet asks for it"
    );

    // ISO 7200 gives the field four characters and writes the A series by
    // its bare designation.
    assert_eq!(DrawingSheetStandard::IsoA4.paper_size(), "A4");
    assert_eq!(DrawingSheetStandard::IsoA0.paper_size(), "A0");
    // The other series keep their prefix, since B4 alone would not say
    // whose B4 it is.
    assert_eq!(DrawingSheetStandard::JisB4.paper_size(), "JIS B4");
    assert_eq!(DrawingSheetStandard::AnsiB.paper_size(), "ANSI B");
    assert_eq!(DrawingSheetStandard::ArchD.paper_size(), "ARCH D");
    for standard in DrawingSheetStandard::ALL {
        assert!(
            standard.paper_size().chars().count() <= 7,
            "{standard:?} is called {:?}",
            standard.paper_size()
        );
    }
    assert_eq!(
        SchematicSheetFormat::default().authored_size.paper_size(),
        "A4"
    );
    let custom = SchematicSheetFormat::try_custom(
        "Review strip",
        210_000,
        594_000,
        SchematicPageOrientation::Portrait,
    )
    .unwrap();
    assert_eq!(custom.authored_size.paper_size(), "Review strip");
}

#[test]
fn document_type_says_what_kind_of_document_a_sheet_is() {
    let field = DrawingSheetTitleFieldId::DocumentType;
    assert!(DrawingSheetTitleFieldId::ALL.contains(&field));
    assert_eq!(field.display_label(), "Document type");
    assert_eq!(
        field.policy().value_authority,
        DrawingSheetTitleFieldValueAuthority::Authored
    );
    assert!(!field.policy().required_visible);
    assert!(
        field.visible_by_default(),
        "ISO 7200 makes the document type mandatory"
    );

    let value = |format: &SchematicSheetFormat| {
        resolve_drawing_sheet_title_fields(format, &BTreeMap::new())
            .into_iter()
            .find(|resolved| resolved.id == field)
            .map(|resolved| resolved.value)
    };
    let format = iso_a4();
    assert_eq!(value(&format).as_deref(), Some("Circuit diagram"));
    // A sheet that is some other kind of document says so.
    let wiring = format
        .try_update(|draft| {
            draft.title_block.fields.get_mut(&field).unwrap().value = "Wiring diagram".to_owned();
        })
        .unwrap();
    assert_eq!(value(&wiring).as_deref(), Some("Wiring diagram"));
}

#[test]
fn document_status_holds_the_release_state_revision_and_date_used_to() {
    let field = DrawingSheetTitleFieldId::DocumentStatus;
    assert!(DrawingSheetTitleFieldId::ALL.contains(&field));
    assert_eq!(field.display_label(), "Document status");
    assert_eq!(
        field.policy().value_authority,
        DrawingSheetTitleFieldValueAuthority::Automatic
    );
    assert!(field.visible_by_default());

    // An unreleased document letters its status in its own field, and the
    // index and date fields hold nothing rather than a status word.
    let control = DrawingSheetDocumentControl::default();
    let authority_values = [
        (
            DrawingSheetTitleFieldId::Revision,
            control.revision_index().to_owned(),
        ),
        (
            DrawingSheetTitleFieldId::Date,
            control.revision_date_utc.clone(),
        ),
        (field, control.status.label().to_owned()),
    ]
    .into_iter()
    .collect();
    let resolved = resolve_drawing_sheet_title_fields(&iso_a4(), &authority_values);
    let value = |id| {
        resolved
            .iter()
            .find(|resolved| resolved.id == id)
            .map(|resolved| resolved.value.as_str())
    };
    assert_eq!(value(field), Some("In preparation"));
    assert_eq!(value(DrawingSheetTitleFieldId::Revision), Some("—"));
    assert_eq!(value(DrawingSheetTitleFieldId::Date), Some("—"));
}

#[test]
fn an_empty_authored_field_letters_blank_and_an_unknown_automatic_one_a_dash() {
    // A title block is a form: an empty Drawn by, Checked by or Approved by,
    // and an empty project identity, is a box to fill in or sign on the
    // print. A dash there would read as an answer — in Approved by, as no
    // approval needed.
    let authored = [
        DrawingSheetTitleFieldId::DrawnBy,
        DrawingSheetTitleFieldId::CheckedBy,
        DrawingSheetTitleFieldId::ApprovedBy,
        DrawingSheetTitleFieldId::Organization,
        DrawingSheetTitleFieldId::DocumentId,
        DrawingSheetTitleFieldId::Classification,
    ];
    let format = iso_a4()
        .try_update(|draft| {
            for field in authored {
                draft.title_block.fields.get_mut(&field).unwrap().visible = true;
            }
        })
        .unwrap();
    let resolved = resolve_drawing_sheet_title_fields(&format, &BTreeMap::new());
    let value = |id| {
        resolved
            .iter()
            .find(|resolved| resolved.id == id)
            .map(|resolved| resolved.value.as_str())
    };
    for field in authored {
        assert_eq!(
            field.policy().value_authority,
            DrawingSheetTitleFieldValueAuthority::Authored
        );
        assert_eq!(value(field), Some(""), "{field:?} must letter blank");
    }
    // A value RSpice fills in and does not have yet, such as the revision and
    // date of a document never issued, reads as not yet known.
    for field in [
        DrawingSheetTitleFieldId::Revision,
        DrawingSheetTitleFieldId::Date,
        DrawingSheetTitleFieldId::DocumentStatus,
    ] {
        assert_eq!(value(field), Some("—"), "{field:?}");
    }
    // A filled-in field letters what it holds.
    let signed = format
        .try_update(|draft| {
            draft
                .title_block
                .fields
                .get_mut(&DrawingSheetTitleFieldId::ApprovedBy)
                .unwrap()
                .value = "J. Whitfield".to_owned();
        })
        .unwrap();
    assert_eq!(
        resolve_drawing_sheet_title_fields(&signed, &BTreeMap::new())
            .into_iter()
            .find(|resolved| resolved.id == DrawingSheetTitleFieldId::ApprovedBy)
            .map(|resolved| resolved.value)
            .as_deref(),
        Some("J. Whitfield")
    );
}

#[test]
fn a_new_schematic_starts_on_the_compact_block_and_an_iso_size_on_iso_7200s() {
    // The compact block, 110 by 32 mm, whose title row holds a 40-character
    // title on one line.
    let format = SchematicSheetFormat::default();
    assert_eq!(
        format.title_block.template,
        DrawingSheetTitleBlockTemplate::Compact
    );
    assert!(!format.title_block_substituted());
    let geometry = format.geometry().unwrap();
    let block = geometry.title_block.unwrap();
    assert_eq!((block.width_um, block.height_um), (110_000, 32_000));
    let layout = drawing_sheet_title_layout(&format, &geometry).unwrap();
    for (field, chars) in [
        (DrawingSheetTitleFieldId::SheetTitle, 40),
        (DrawingSheetTitleFieldId::DocumentId, 16),
    ] {
        let held = layout.value(field).unwrap().capacity();
        assert!(held >= chars, "{field:?} holds {held} characters");
    }

    // A sheet started from the ISO size carries ISO 7200's 180 mm block.
    // ISO 7200 recommends 25 characters for a title and 16 for the document
    // identifier, and its cells hold both.
    let format = iso_a4();
    assert_eq!(
        format.title_block.template,
        DrawingSheetTitleBlockTemplate::Standard
    );
    assert!(!format.title_block_substituted());
    let geometry = format.geometry().unwrap();
    assert_eq!(geometry.title_block.unwrap().width_um, 180_000);
    let layout = drawing_sheet_title_layout(&format, &geometry).unwrap();
    for (field, chars) in [
        (DrawingSheetTitleFieldId::SheetTitle, 25),
        (DrawingSheetTitleFieldId::DocumentId, 16),
    ] {
        let held = layout.value(field).unwrap().capacity();
        assert!(held >= chars, "{field:?} holds {held} characters");
    }

    // The compact block fits every standard size in either orientation.
    for standard in DrawingSheetStandard::ALL {
        for orientation in [
            SchematicPageOrientation::Landscape,
            SchematicPageOrientation::Portrait,
        ] {
            let sheet = SchematicSheetFormat::from_standard(standard, orientation)
                .try_update(|draft| {
                    draft.title_block.template = DrawingSheetTitleBlockTemplate::Compact;
                })
                .unwrap();
            assert_eq!(
                sheet.geometry().unwrap().effective_title_block_template,
                DrawingSheetTitleBlockTemplate::Compact,
                "{standard:?} {orientation:?}"
            );
        }
    }

    // Every sheet ISO 5457 frames starts on the block, in either
    // orientation, and draws it or none.
    for standard in DrawingSheetStandard::ALL.into_iter().filter(|standard| {
        matches!(
            standard.series(),
            DrawingSheetStandardSeries::Iso | DrawingSheetStandardSeries::Jis
        )
    }) {
        for orientation in [
            SchematicPageOrientation::Landscape,
            SchematicPageOrientation::Portrait,
        ] {
            let sheet = SchematicSheetFormat::from_standard(standard, orientation);
            assert_eq!(
                sheet.title_block.template,
                DrawingSheetTitleBlockTemplate::Standard,
                "{standard:?} {orientation:?}"
            );
            assert!(matches!(
                sheet.geometry().unwrap().effective_title_block_template,
                DrawingSheetTitleBlockTemplate::Standard | DrawingSheetTitleBlockTemplate::None
            ));
        }
    }

    // A custom sheet whose drawing area cannot hold that block still asks for
    // it, and carries none; one whose drawing area holds it draws it,
    // whatever its paper is called.
    let narrow =
        crate::custom_format("Panel", 200_000, 400_000, crate::StartingFrame::IsoA).unwrap();
    assert!(narrow.geometry().unwrap().drawing_area.width_um < 180_000);
    assert_eq!(
        narrow.title_block.template,
        DrawingSheetTitleBlockTemplate::Standard
    );
    assert_eq!(
        narrow.effective_title_block_template(),
        DrawingSheetTitleBlockTemplate::None
    );
    // An ANSI sheet, and a size started from one, starts on ASME Y14.1's
    // form instead.
    for (wide, template) in [
        (
            SchematicSheetFormat::from_standard(
                DrawingSheetStandard::AnsiA,
                SchematicPageOrientation::Landscape,
            ),
            DrawingSheetTitleBlockTemplate::AsmeY141,
        ),
        (
            crate::custom_format("Panel", 250_000, 400_000, crate::StartingFrame::IsoA).unwrap(),
            DrawingSheetTitleBlockTemplate::Standard,
        ),
        (
            crate::custom_format("Panel", 420_000, 297_000, crate::StartingFrame::AnsiA).unwrap(),
            DrawingSheetTitleBlockTemplate::AsmeY141,
        ),
    ] {
        assert_eq!(wide.title_block.template, template);
        assert!(!wide.title_block_substituted());
    }

    let project = DrawingSheetTitleFieldId::Project;
    // A new sheet leaves Project off, since Cell / view leads with the same
    // name, but a sheet saved showing it keeps showing it.
    assert!(!format.title_block.fields[&project].visible);
    let mut saved = serde_json::to_value(&format).unwrap();
    saved["title_block"]["fields"]["project"]["visible"] = serde_json::json!(true);
    let reopened: SchematicSheetFormat = serde_json::from_value(saved).unwrap();
    assert!(reopened.title_block.fields[&project].visible);
}

#[test]
fn a_title_block_gives_way_only_when_it_does_not_fit_its_drawing_area() {
    // A5 portrait's drawing area is 118 mm across, too narrow for ISO 7200's
    // 180 mm block. The block is the same on every size, so it gives way to
    // no block at all, and it is not turned: the drawing reads the way its
    // title block does.
    let a5_portrait = SchematicSheetFormat::from_standard(
        DrawingSheetStandard::IsoA5,
        SchematicPageOrientation::Portrait,
    );
    assert_eq!(
        a5_portrait.geometry().unwrap().drawing_area.width_um,
        118_000
    );
    assert_eq!(
        a5_portrait.title_block.template,
        DrawingSheetTitleBlockTemplate::Standard
    );
    assert!(a5_portrait.title_block_substituted());
    let geometry = a5_portrait.geometry().unwrap();
    assert_eq!(
        geometry.effective_title_block_template,
        DrawingSheetTitleBlockTemplate::None
    );
    assert_eq!(geometry.title_block, None);
    assert!(drawing_sheet_title_layout(&a5_portrait, &geometry).is_none());

    // What decides is the drawing area, not the paper: a binding margin
    // leaves a sheet started from ANSI A too narrow for the block, and
    // without it the block fits again.
    let ansi_portrait =
        crate::custom_format("Narrow ANSI", 208_000, 279_400, crate::StartingFrame::AnsiA)
            .unwrap()
            .try_update(|draft| {
                draft.title_block.template = DrawingSheetTitleBlockTemplate::Standard;
                draft.binding_margin = true;
            })
            .unwrap();
    assert!(ansi_portrait.geometry().unwrap().drawing_area.width_um < 180_000);
    assert!(ansi_portrait.title_block_substituted());
    assert_eq!(
        ansi_portrait
            .geometry()
            .unwrap()
            .effective_title_block_template,
        DrawingSheetTitleBlockTemplate::None
    );
    let unbound = ansi_portrait
        .try_update(|draft| draft.binding_margin = false)
        .unwrap();
    assert!(unbound.geometry().unwrap().drawing_area.width_um >= 180_000);
    assert!(!unbound.title_block_substituted());

    // A drawing area too short for the block gives way as well.
    let short = SchematicSheetFormat::try_custom(
        "Strip",
        60_000,
        297_000,
        SchematicPageOrientation::Landscape,
    )
    .unwrap()
    .try_update(|draft| {
        draft.apply_border_template(DrawingSheetBorderTemplate::Standard);
        draft.title_block.template = DrawingSheetTitleBlockTemplate::Standard;
    })
    .unwrap();
    assert!(short.geometry().unwrap().drawing_area.height_um < 45_000);
    assert!(short.title_block_substituted());
    assert_eq!(
        short.geometry().unwrap().effective_title_block_template,
        DrawingSheetTitleBlockTemplate::None
    );
}

/// ISO 5457 sets A4's frame 20 mm from the filing edge and 10 mm from the
/// others, which leaves exactly the 180 mm ISO 7200's block is sized for.
#[test]
fn a4_portrait_carries_the_whole_iso_7200_block() {
    let a4_portrait = SchematicSheetFormat::from_standard(
        DrawingSheetStandard::IsoA4,
        SchematicPageOrientation::Portrait,
    );
    let geometry = a4_portrait.geometry().unwrap();
    assert_eq!(geometry.drawing_area.width_um, 180_000);
    assert!(!a4_portrait.title_block_substituted());
    assert_eq!(
        geometry.effective_title_block_template,
        DrawingSheetTitleBlockTemplate::Standard
    );
    assert_eq!(geometry.title_block.unwrap().width_um, 180_000);
}

#[test]
fn the_language_code_is_an_optional_project_field() {
    let field = DrawingSheetTitleFieldId::Language;
    assert!(DrawingSheetTitleFieldId::ALL.contains(&field));
    assert!(DrawingSheetTitleFieldId::PROJECT_OWNED.contains(&field));
    assert!(field.is_project_owned());
    assert!(!field.visible_by_default());
    assert!(!field.policy().required_visible);
    assert_eq!(
        field.policy().value_authority,
        DrawingSheetTitleFieldValueAuthority::Authored
    );
    assert_eq!(field.display_label(), "Language");
    assert_eq!(
        serde_json::to_value(field).unwrap(),
        serde_json::json!("language")
    );

    // A new sheet hides it.
    let format = iso_a4();
    assert!(!format.title_block.fields[&field].visible);

    // Shown, the form letters it in its own cell beside the sheet number.
    let shown = format
        .try_update(|draft| draft.title_block.fields.get_mut(&field).unwrap().visible = true)
        .unwrap();
    let layout = drawing_sheet_title_layout(&shown, &shown.geometry().unwrap()).unwrap();
    assert_eq!(
        layout.cell(field).unwrap().letter_caption(),
        "Lang.",
        "ISO 7200's figures abbreviate it"
    );
    assert!(!layout.value(field).unwrap().elides("en"));
}

#[test]
fn the_document_status_reads_in_iso_7200s_words() {
    assert_eq!(
        DrawingSheetReleaseStatus::ALL.map(DrawingSheetReleaseStatus::label),
        ["In preparation", "Under approval", "Released", "Withdrawn"]
    );
    // Stored under the names it was saved with.
    assert_eq!(
        serde_json::to_value(DrawingSheetReleaseStatus::ALL).unwrap(),
        serde_json::json!(["draft", "in-review", "released", "obsolete"])
    );
    for status in DrawingSheetReleaseStatus::ALL {
        assert!(status.label().chars().count() <= 20, "ISO 7200 gives it 20");
    }
}

#[test]
fn a_revision_index_iso_7200_advises_against_is_flagged_not_refused() {
    for advised in ["A", "B", "12", "AB", ""] {
        assert_eq!(drawing_sheet_revision_advisory(advised), None, "{advised}");
    }
    for letter in ["I", "O", "AO", "i"] {
        assert_eq!(
            drawing_sheet_revision_advisory(letter),
            Some("ISO 7200 advises against I and O in a revision index: they read as 1 and 0."),
            "{letter}"
        );
    }
    assert_eq!(
        drawing_sheet_revision_advisory("ABC"),
        Some("ISO 7200 gives a revision index two characters.")
    );
    // Advice, not a refusal: a document issued under such an index keeps it.
    let control = DrawingSheetDocumentControl {
        revision: "O".to_owned(),
        revision_date_utc: "2026-10-18".to_owned(),
        status: DrawingSheetReleaseStatus::Released,
        change_reference: String::new(),
    };
    control.validate().unwrap();
    assert!(control.revision_advisory().is_some());
}

#[test]
fn an_organization_template_names_every_current_field() {
    let mut missing = DrawingSheetTitleFieldId::ALL.to_vec();
    missing.retain(|field| *field != DrawingSheetTitleFieldId::PaperSize);
    assert!(
        DrawingSheetManagedTemplateSnapshot::try_new(
            "example.release-title-block",
            "2026.10",
            180_000,
            50_000,
            5,
            missing,
            Vec::new(),
        )
        .is_err()
    );
}

#[test]
fn text_enters_composed_and_a_decomposed_file_value_is_named_as_such() {
    assert_eq!(entered_text("  Cafe\u{301} "), "Caf\u{e9}");
    assert_eq!(entered_text(" Sheet 1 "), "Sheet 1");
    assert_eq!(entered_text("\u{2126}"), "\u{3a9}");
    assert!(matches!(
        validate_value("title", "Cafe\u{301}", false),
        Err(DesignManagementError::TextNotComposed { field: "title", .. })
    ));
    assert!(validate_value("title", "Caf\u{e9}", false).is_ok());
    assert!(matches!(
        validate_value("title", " Caf\u{e9}", false),
        Err(DesignManagementError::InvalidText { field: "title", .. })
    ));
}
