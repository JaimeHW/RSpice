//! Tests for what a hardcopy source will and will not resolve to.
//!
//! Most cases pin a refusal: oversized input is rejected before parsing, a
//! stale results registry is not read, and the resolver never guesses a
//! background document when no source is active.

use super::*;

use crate::results::visualization_document::AxisScale;
use rspice_hardcopy_contract::sources::HardcopySourceSet;

fn identity(key: &str) -> HardcopySourceIdentity {
    HardcopySourceIdentity::try_new(
        key,
        HardcopyDocumentId::new(),
        ObjectRevision::INITIAL,
        "Active document",
    )
    .unwrap()
}

#[test]
fn schematic_digest_ignores_viewport_state_but_changes_with_authored_content() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().wires.push(Wire::segment(
        1,
        Point::new(-10, 0),
        Point::new(20, 0),
    ));
    let topology = schematic.topology_version();
    let first = resolve_schematic_source(SchematicHardcopySource {
        parameter_labels: Default::default(),
        stimulus_marks: Default::default(),
        pages_before: 0,
        solved_values: Default::default(),
        identity: identity("schematic"),
        schematic: schematic.editor_ref().design,
        selection: None,
        expected_topology_version: topology,
        symbol_resolver: None,
        sheet_catalog: None,
        sheet_id: None,
        project_default_drawing_sheet: None,
        project_title_block_field_values: None,
        project_owner_logo: None,
        scope: HardcopyScope::CurrentSheet,
    })
    .unwrap();

    schematic.session.editor.zoom = 7.5;
    schematic.session.editor.pan = (123.0, -44.0);
    let second = resolve_schematic_source(SchematicHardcopySource {
        parameter_labels: Default::default(),
        stimulus_marks: Default::default(),
        pages_before: 0,
        solved_values: Default::default(),
        identity: HardcopySourceIdentity {
            document_id: first.authority().document_id(),
            ..identity("schematic")
        },
        schematic: schematic.editor_ref().design,
        selection: None,
        expected_topology_version: topology,
        symbol_resolver: None,
        sheet_catalog: None,
        sheet_id: None,
        project_default_drawing_sheet: None,
        project_title_block_field_values: None,
        project_owner_logo: None,
        scope: HardcopyScope::CurrentSheet,
    })
    .unwrap();
    assert_eq!(
        first.authority().content_digest(),
        second.authority().content_digest()
    );

    schematic.document_mut_for_test().wires[0].points[1].x += 1;
    let third = resolve_schematic_source(SchematicHardcopySource {
        parameter_labels: Default::default(),
        stimulus_marks: Default::default(),
        pages_before: 0,
        solved_values: Default::default(),
        identity: HardcopySourceIdentity {
            document_id: first.authority().document_id(),
            ..identity("schematic")
        },
        schematic: schematic.editor_ref().design,
        selection: None,
        expected_topology_version: topology,
        symbol_resolver: None,
        sheet_catalog: None,
        sheet_id: None,
        project_default_drawing_sheet: None,
        project_title_block_field_values: None,
        project_owner_logo: None,
        scope: HardcopyScope::CurrentSheet,
    })
    .unwrap();
    assert_ne!(
        first.authority().content_digest(),
        third.authority().content_digest()
    );
}

#[test]
fn source_sets_authenticate_definition_and_every_member_atomically() {
    let first =
        resolve_blank_schematic_sheet(identity("sheet-one"), HardcopyScope::CurrentSheet).unwrap();
    let second =
        resolve_blank_schematic_sheet(identity("sheet-two"), HardcopyScope::CurrentSheet).unwrap();
    let members = [&first, &second]
        .into_iter()
        .map(source_set_member_from_resolved)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let source_set = HardcopySourceSet::try_new(
        HardcopyDocumentId::new(),
        ObjectRevision::INITIAL,
        "Release set",
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::AllSheetsOrPanes,
        members,
    )
    .unwrap();
    source_set.validate().unwrap();

    let stale_second = resolve_blank_schematic_sheet(
        HardcopySourceIdentity {
            display_name: "Changed sheet".to_owned(),
            ..identity("sheet-two")
        },
        HardcopyScope::CurrentSheet,
    )
    .unwrap();
    let mut candidates = vec![first, stale_second].into_iter();
    let error = resolve_hardcopy_source_set_with(&source_set, |_| Ok(candidates.next().unwrap()))
        .unwrap_err();
    assert!(matches!(
        error,
        HardcopySourceError::StaleSourceSetMember { ref source_key }
            if source_key == "sheet-two"
    ));

    let mut tampered_wire = serde_json::to_value(&source_set).unwrap();
    tampered_wire["members"].as_array_mut().unwrap().reverse();
    let tampered: HardcopySourceSet = serde_json::from_value(tampered_wire).unwrap();
    assert!(matches!(
        tampered.validate(),
        Err(HardcopySourceError::SourceSetDigestMismatch { .. })
    ));
}

#[test]
fn schematic_selection_exports_only_selected_durable_objects() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().wires.push(Wire::segment(
        1,
        Point::new(0, 0),
        Point::new(10, 0),
    ));
    schematic.document_mut_for_test().wires.push(Wire::segment(
        2,
        Point::new(100, 0),
        Point::new(110, 0),
    ));
    let mut whole_wire = Selection::default();
    whole_wire.select_wire(2);
    let mut segment = Selection::default();
    segment.select_wire_segment(2, 0);
    let mut vertex = Selection::default();
    vertex.select_wire_vertex(2, 1);
    for selection in [whole_wire, segment, vertex] {
        schematic.session.editor.selection = selection;
        let resolved = resolve_schematic_source(SchematicHardcopySource {
            parameter_labels: Default::default(),
            stimulus_marks: Default::default(),
            pages_before: 0,
            solved_values: Default::default(),
            identity: identity("schematic"),
            schematic: schematic.editor_ref().design,
            selection: SchematicHardcopySelection::capture(
                &schematic.session.editor.selection,
                &HardcopyScope::Selection,
            ),
            expected_topology_version: schematic.topology_version(),
            symbol_resolver: None,
            sheet_catalog: None,
            sheet_id: None,
            project_default_drawing_sheet: None,
            project_title_block_field_values: None,
            project_owner_logo: None,
            scope: HardcopyScope::Selection,
        })
        .unwrap();
        let HardcopySemanticDocument::Schematic(scene) = resolved.semantic_document() else {
            panic!("expected schematic")
        };
        assert_eq!(
            scene.wires.iter().map(|wire| wire.id).collect::<Vec<_>>(),
            [2]
        );
    }
}

#[test]
fn selected_probe_is_rejected_explicitly_without_mutating_the_schematic() {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().probes.push(
        crate::state::SchematicProbe::new(
            91,
            Point::new(20, 30),
            "V(out)",
            Some("V(out)".to_owned()),
        )
        .unwrap(),
    );
    schematic.session.editor.selection.select_only_probe(91);
    let probes_before = schematic.document().probes.clone();
    let selection_before = schematic.session.editor.selection.clone();
    let topology_before = schematic.topology_version();
    let dirty_before = schematic.session.is_dirty;
    let undo_before = schematic.can_undo();

    let error = resolve_schematic_source(SchematicHardcopySource {
        parameter_labels: Default::default(),
        stimulus_marks: Default::default(),
        pages_before: 0,
        solved_values: Default::default(),
        identity: identity("schematic"),
        schematic: schematic.editor_ref().design,
        selection: SchematicHardcopySelection::capture(
            &schematic.session.editor.selection,
            &HardcopyScope::Selection,
        ),
        expected_topology_version: schematic.topology_version(),
        symbol_resolver: None,
        sheet_catalog: None,
        sheet_id: None,
        project_default_drawing_sheet: None,
        project_title_block_field_values: None,
        project_owner_logo: None,
        scope: HardcopyScope::Selection,
    })
    .unwrap_err();

    assert_eq!(error, HardcopySourceError::ProbeSelectionUnsupported);
    assert_eq!(
        error.to_string(),
        "probe markers are not publishable hardcopy objects; deselect every probe or publish the owning waveform instead"
    );
    assert_eq!(schematic.document().probes, probes_before);
    assert_eq!(schematic.session.editor.selection, selection_before);
    assert_eq!(schematic.topology_version(), topology_before);
    assert_eq!(schematic.session.is_dirty, dirty_before);
    assert_eq!(schematic.can_undo(), undo_before);
}

#[test]
fn symbol_scene_retains_negative_authored_coordinates_and_deterministic_extent() {
    let document = SymbolDocument {
        body: vec![SymbolShape::Polyline {
            points: vec![Point::new(-20, -10), Point::new(30, 10)],
            closed: false,
            style: Default::default(),
        }],
        ..SymbolDocument::default()
    };
    let resolved =
        resolve_symbol_document(identity("symbol"), document, HardcopyScope::ActiveDocument)
            .unwrap();
    assert!(resolved.bounds().minimum.x_um < 0);
    assert_eq!(
        resolved.content_extent().width().micrometres(),
        70 * SCHEMATIC_UNIT_UM as u64
    );
}

// The public pane adapter deliberately invokes the visualization domain's
// exact-scene resolver; it never accepts an unverified pane plus loose
// samples. This fixture therefore exercises document/revision/digest and
// immutable-dataset validation before physical mapping.

#[test]
fn linear_axes_are_captioned_on_both_dimensions_and_keep_offset_anchors() {
    let frame = PlotFrame {
        x_minimum: 1e9,
        x_maximum: 1e9 + 0.001,
        y_minimum: 0.0,
        y_maximum: 1.0,
        x_span: (1e9 + 0.001) - 1e9,
        y_span: 1.0,
        plot_width: PLOT_WIDTH_UM - 2 * PLOT_INSET_UM,
        plot_height: PLOT_HEIGHT_UM - 2 * PLOT_INSET_UM,
    };
    let (ticks, captions) = plot_axes(AxisScale::Linear, AxisScale::Linear, &frame).unwrap();
    let screen = crate::ui::plot::Axis::linear(frame.x_minimum, frame.x_maximum, "");
    let anchor = screen
        .offset_anchor()
        .expect("this span requires an offset anchor");
    assert!(
        captions
            .iter()
            .any(|caption| caption.text == format!("x: {anchor}"))
    );
    for kind in [SemanticAxisKind::Horizontal, SemanticAxisKind::Vertical] {
        let axis: Vec<_> = ticks.iter().filter(|tick| tick.axis == kind).collect();
        assert!(!axis.is_empty());
        assert!(axis.iter().all(|tick| tick.major && !tick.label.is_empty()));
        for tick in axis {
            match kind {
                SemanticAxisKind::Horizontal => assert_eq!(tick.start.x_um, tick.end.x_um),
                SemanticAxisKind::Vertical | SemanticAxisKind::Secondary => {
                    assert_eq!(tick.start.y_um, tick.end.y_um);
                }
            }
        }
    }
}
