use super::*;
use rspice_design::drc::DrcViolationType;
use rspice_design::schematic::{
    component::Component, component_type::ComponentType, document::SchematicDocument, wire::Wire,
};
use rspice_design_model::design_management::{SheetCatalog, SheetDefinition};

fn catalog_with_hidden_object(hidden_id: u64) -> SheetCatalog {
    let mut catalog = SheetCatalog::default();
    let mut sheets = Vec::new();
    for page in [1, 2] {
        let sheet = catalog
            .create_sheet(
                SheetDefinition {
                    name: format!("Sheet {page}"),
                },
                sheets.last().copied(),
            )
            .unwrap();
        sheets.push(sheet);
    }
    catalog
        .assign_objects(catalog.revision(), sheets[1], [hidden_id])
        .unwrap();
    catalog.set_active(sheets[0]).unwrap();
    catalog
}

#[test]
fn hidden_identity_anchor_is_suppressed_but_unowned_point_remains_visible() {
    let catalog = catalog_with_hidden_object(20);
    let mut document = SchematicDocument::default();
    document.components.push(Component::new(
        20,
        ComponentType::Resistor,
        Point::new(10, 10),
    ));
    document.components.push(Component::new(
        21,
        ComponentType::Resistor,
        Point::new(40, 40),
    ));
    document
        .wires
        .push(Wire::segment(20, Point::origin(), Point::new(20, 0)));

    let view = DesignView {
        document: &document,
        canvas_cache: None,
        sheet_catalog: Some(&catalog),
        parameter_labels: Default::default(),
    };
    let component = DrcViolation::new(
        1,
        DrcViolationType::UnconnectedPin,
        "hidden component",
        DrcLocation::Component {
            id: 20,
            name: "R1".to_owned(),
        },
    );
    let wire = DrcViolation::new(
        2,
        DrcViolationType::DanglingWire,
        "hidden wire",
        DrcLocation::Wire { id: 20 },
    );
    let point = DrcViolation::new(
        3,
        DrcViolationType::MissingGround,
        "unowned point",
        DrcLocation::Point { x: 4.0, y: 8.0 },
    );

    // A terminal is anchored at the pin rather than at the symbol origin, and
    // it is suppressed with the component that owns it.
    let hidden_terminal = DrcViolation::new(
        4,
        DrcViolationType::UnconnectedPin,
        "hidden terminal",
        DrcLocation::Terminal {
            component_id: 20,
            component_name: "R1".to_owned(),
            pin_name: "1".to_owned(),
            point: Point::new(10, 20),
        },
    );
    let visible_terminal = DrcViolation::new(
        5,
        DrcViolationType::UndrivenInput,
        "visible terminal",
        DrcLocation::Terminal {
            component_id: 21,
            component_name: "R2".to_owned(),
            pin_name: "1".to_owned(),
            point: Point::new(44, 48),
        },
    );
    let inside = DrcViolation::new(
        6,
        DrcViolationType::UnconnectedPin,
        "a finding in another cellview",
        DrcLocation::InsideInstance {
            path: rspice_vocabulary::hierarchy_path::InstancePath::parse("/X1").expect("path"),
            view: rspice_design_model::cell_view::CellViewRef::new("work", "amp", "schematic"),
            inner: Box::new(DrcLocation::Point { x: 4.0, y: 8.0 }),
        },
    );

    assert_eq!(anchor(&view, &component.location), None);
    assert_eq!(anchor(&view, &wire.location), None);
    assert_eq!(anchor(&view, &point.location), Some(Point::new(4, 8)));
    assert_eq!(anchor(&view, &hidden_terminal.location), None);
    assert_eq!(
        anchor(&view, &visible_terminal.location),
        Some(Point::new(44, 48))
    );
    assert_eq!(anchor(&view, &inside.location), None);
}

/// What follows a finding is told the sheet its object is drawn on, so it can
/// bring that sheet forward first; the canvas, which draws only the sheet in
/// view, is given no place for an object it does not draw.
#[test]
fn an_object_on_another_sheet_is_placed_on_its_own_sheet() {
    let catalog = catalog_with_hidden_object(20);
    let second = catalog
        .sheet_for_object(20)
        .expect("assigned to the second sheet");
    let mut document = SchematicDocument::default();
    for (id, at) in [(20, Point::new(10, 10)), (21, Point::new(40, 40))] {
        document
            .components
            .push(Component::new(id, ComponentType::Resistor, at));
    }
    let view = DesignView {
        document: &document,
        canvas_cache: None,
        sheet_catalog: Some(&catalog),
        parameter_labels: Default::default(),
    };
    let hidden = DrcLocation::Component {
        id: 20,
        name: "R1".to_owned(),
    };
    let unassigned = DrcLocation::Component {
        id: 21,
        name: "R2".to_owned(),
    };

    assert_eq!(
        placement(&view, &hidden),
        Some(Placement {
            point: Point::new(10, 10),
            sheet: Some(second),
        })
    );
    assert_eq!(anchor(&view, &hidden), None);
    assert_eq!(
        placement(&view, &unassigned),
        Some(Placement {
            point: Point::new(40, 40),
            sheet: None,
        }),
        "an object no sheet claims is drawn on the sheet in view"
    );
    assert_eq!(anchor(&view, &unassigned), Some(Point::new(40, 40)));
}

/// The checks read the projected document, which lays the second sheet a
/// stride along. A terminal found there is badged where the second sheet
/// draws it, not a million grid units off the canvas.
#[test]
fn a_terminal_on_a_later_sheet_is_anchored_where_that_sheet_draws_it() {
    let mut catalog = catalog_with_hidden_object(30);
    let second = catalog
        .sheet_for_object(30)
        .expect("assigned to the second sheet");
    catalog.set_active(second).unwrap();
    let mut document = SchematicDocument::default();
    document.components.push(Component::new(
        30,
        ComponentType::Resistor,
        Point::new(10, 10),
    ));
    let view = DesignView {
        document: &document,
        canvas_cache: None,
        sheet_catalog: Some(&catalog),
        parameter_labels: Default::default(),
    };

    let terminal = DrcLocation::Terminal {
        component_id: 30,
        component_name: "R1".to_owned(),
        pin_name: "1".to_owned(),
        point: Point::new(1_000_010, 20),
    };

    assert_eq!(anchor(&view, &terminal), Some(Point::new(10, 20)));
    // One drawing with no sheet catalog is its own projection.
    let unsheeted = DesignView {
        sheet_catalog: None,
        ..view
    };
    assert_eq!(
        live_terminal_point(unsheeted.sheet_catalog, 30, Point::new(10, 20)),
        Point::new(10, 20)
    );
}

/// A finding located at a bare point — the missing-ground anchor, a bus
/// diagnostic — has no object to ask for its sheet. The projection laid the
/// point on the second sheet, so it is badged where that sheet draws it, and
/// only while that sheet is in view.
#[test]
fn a_point_on_a_later_sheet_is_anchored_where_that_sheet_draws_it() {
    let mut catalog = catalog_with_hidden_object(30);
    let first = catalog
        .active_sheet_id()
        .expect("the first sheet is active");
    let second = catalog
        .sheet_for_object(30)
        .expect("assigned to the second sheet");
    let document = SchematicDocument::default();
    let point = DrcLocation::Point {
        x: 1_000_040.0,
        y: 60.0,
    };

    fn view<'a>(document: &'a SchematicDocument, catalog: &'a SheetCatalog) -> DesignView<'a> {
        DesignView {
            document,
            canvas_cache: None,
            sheet_catalog: Some(catalog),
            parameter_labels: Default::default(),
        }
    }

    catalog.set_active(second).unwrap();
    assert_eq!(
        anchor(&view(&document, &catalog), &point),
        Some(Point::new(40, 60))
    );

    catalog.set_active(first).unwrap();
    assert_eq!(anchor(&view(&document, &catalog), &point), None);
    assert_eq!(
        anchor(
            &view(&document, &catalog),
            &DrcLocation::Point { x: 40.0, y: 60.0 }
        ),
        Some(Point::new(40, 60))
    );
}

/// A label and a supply symbol of one name are two nets, and a finding about
/// the name is about the label, whichever was placed first.
#[test]
fn a_finding_about_a_label_is_not_placed_on_the_supply_of_its_name() {
    use rspice_design::schematic::net_label::{NetLabel, SupplyGlyph};

    let mut document = SchematicDocument::default();
    let label = Point::new(80, 0);
    document.net_labels = vec![
        NetLabel::supply(1, Point::origin(), "VDD", SupplyGlyph::Bar),
        NetLabel::new(2, label, "VDD"),
    ];
    let view = DesignView {
        document: &document,
        canvas_cache: None,
        sheet_catalog: None,
        parameter_labels: Default::default(),
    };
    let name = "VDD".to_owned();
    assert_eq!(anchor(&view, &DrcLocation::NetLabel { name }), Some(label));
}

/// Several findings at one place share one badge, coloured by the worst of
/// them whatever order the rules ran in, and the badge's card lists every one,
/// worst first; a finding elsewhere has its own badge.
#[test]
fn findings_at_one_place_share_a_badge_coloured_by_the_worst() {
    let finding = |id: usize, severity: DrcSeverity, x: f64| {
        let mut violation = DrcViolation::new(
            id,
            DrcViolationType::UnconnectedPin,
            format!("finding {id}"),
            DrcLocation::Point { x, y: 20.0 },
        );
        violation.severity = severity;
        violation
    };
    // The error is reported between two warnings, the last rule a warning.
    let violations = [
        finding(1, DrcSeverity::Warning, 40.0),
        finding(2, DrcSeverity::Error, 40.0),
        finding(3, DrcSeverity::Warning, 40.0),
        finding(4, DrcSeverity::Info, 80.0),
    ];
    let document = SchematicDocument::default();
    let view = DesignView {
        document: &document,
        canvas_cache: None,
        sheet_catalog: None,
        parameter_labels: Default::default(),
    };

    let groups = badge_groups(&view, &violations);

    assert_eq!(groups.len(), 2, "one badge per place");
    assert_eq!(groups[0].at, Point::new(40, 20));
    assert_eq!(groups[0].worst, DrcSeverity::Error);
    assert_eq!(
        groups[0]
            .findings
            .iter()
            .map(|place| violations[*place].message.as_str())
            .collect::<Vec<_>>(),
        ["finding 2", "finding 1", "finding 3"],
        "every finding there, worst first"
    );
    assert_eq!(groups[1].worst, DrcSeverity::Info);
}

/// The digest of one finding's site in `document`.
fn site_fingerprint(
    document: &SchematicDocument,
    sheets: Option<&SheetCatalog>,
    location: &DrcLocation,
) -> u64 {
    DrawnObjects::new(document, sheets).site_fingerprint(location)
}

/// A wire is found through every point it runs through, whichever way it
/// runs and however often it turns, once and in the drawing's order.
#[test]
fn what_meets_at_a_point_is_found_as_a_walk_of_the_drawing_finds_it() {
    let mut document = SchematicDocument::default();
    let runs: [&[(i32, i32)]; 5] = [
        &[(0, 0), (100, 0), (100, 100)],
        &[(100, -50), (100, 200)],
        &[(0, 0), (200, 200)],
        &[(40, 0), (140, 0), (140, 60), (40, 60), (40, 0)],
        &[(100, 0)],
    ];
    for (id, run) in (1..).zip(runs) {
        let run = run.iter().map(|(x, y)| Point::new(*x, *y)).collect();
        document.wires.push(Wire::new(id, run));
    }
    let drawn = DrawnObjects::new(&document, None);
    for x in -10..=21 {
        for y in -10..=21 {
            let point = Point::new(x * 10, y * 10);
            let through = drawn.wires_through(point);
            let through = through.iter().map(|wire| wire.id).collect::<Vec<_>>();
            let walk = document
                .wires
                .iter()
                .filter(|wire| wire.contains_point(point));
            let walk = walk.map(|wire| wire.id).collect::<Vec<_>>();
            assert_eq!(through, walk, "at {point:?}");
        }
    }
}

/// A finding's site digest moves when its part is edited or a wire meets
/// its pin, and holds through an edit anywhere else.
#[test]
fn a_findings_site_changes_only_when_its_objects_do() {
    let mut document = SchematicDocument::default();
    document.components.push(
        Component::new(7, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k"),
    );
    let pin = document.components[0].terminal_positions()[0].1;
    let floating = DrcLocation::Terminal {
        component_id: 7,
        component_name: "R1".to_owned(),
        pin_name: "1".to_owned(),
        point: pin,
    };
    let part = DrcLocation::Component {
        id: 7,
        name: "R1".to_owned(),
    };
    let sites = |document: &SchematicDocument| {
        (
            site_fingerprint(document, None, &floating),
            site_fingerprint(document, None, &part),
        )
    };
    let before = sites(&document);

    document.wires.push(Wire::new(
        9,
        vec![Point::new(500, 500), Point::new(600, 500)],
    ));
    assert_eq!(
        sites(&document),
        before,
        "an edit elsewhere touches neither"
    );

    document
        .wires
        .push(Wire::new(10, vec![pin, Point::new(pin.x, pin.y - 100)]));
    assert_ne!(sites(&document).0, before.0, "a wire now meets the pin");
    assert_eq!(sites(&document).1, before.1);

    document.components[0].value = "2k".to_owned();
    assert_ne!(sites(&document).1, before.1, "the part itself was edited");
}

/// The digest of a finding on `location`, before and after `edit`.
fn moves(
    document: &SchematicDocument,
    sheets: Option<&SheetCatalog>,
    location: &DrcLocation,
    edit: impl FnOnce(&mut SchematicDocument),
) -> bool {
    let before = site_fingerprint(document, sheets, location);
    let mut edited = document.clone();
    edit(&mut edited);
    site_fingerprint(&edited, sheets, location) != before
}

/// Whatever a part is set to counts as an edit of it, and where its name is
/// lettered does not.
#[test]
fn a_parts_settings_belong_to_its_findings_site() {
    let mut document = SchematicDocument::default();
    document.components.push(
        Component::new(7, ComponentType::Nmos, Point::new(0, 0)).with_name_value("M1", "nch"),
    );
    let part = DrcLocation::Component {
        id: 7,
        name: "M1".to_owned(),
    };
    let moved = |edit: fn(&mut Component)| {
        moves(&document, None, &part, |document| {
            edit(&mut document.components[0]);
        })
    };
    assert!(moved(|part| part.params = "w=2u l=1u".to_owned()));
    assert!(moved(|part| part.kind = ComponentType::Pmos));
    assert!(moved(|part| {
        part.library_cell = Some(
            rspice_design::schematic::component::LibraryCellInstance::new("work", "amp", "symbol"),
        );
    }));
    assert!(!moved(|part| {
        part.name_label_pos = part.value_label_pos.clone();
        part.value_pieces.clear();
    }));
}

/// A finding on a label is touched by every label of its name, on any
/// sheet, and by what meets it; one on a bus or a tap by the bus, its taps
/// and what the tap's end meets.
#[test]
fn labels_buses_and_taps_have_sites_of_their_own() {
    use rspice_design::schematic::bus::{Bus, BusTap, BusTapOrientation};
    use rspice_design::schematic::net_label::NetLabel;
    use rspice_design_model::bus::{BusDeclaration, BusSlice};
    let mut document = SchematicDocument::default();
    document
        .net_labels
        .push(NetLabel::new(1, Point::new(100, 100), "BIAS"));
    let bus = Bus::new(
        2,
        vec![Point::new(0, 0), Point::new(0, 100)],
        BusDeclaration::parse("D[7:0]").ok(),
    )
    .expect("a bus");
    let tap = BusTap::new(
        3,
        &bus,
        Point::new(0, 50),
        Point::new(20, 50),
        BusSlice::parse("D[3]").expect("one bit"),
        BusTapOrientation::Right,
    )
    .expect("a tap");
    document.buses.push(bus);
    document.bus_taps.push(tap);

    let label = DrcLocation::NetLabel {
        name: "BIAS".to_owned(),
    };
    let bus = DrcLocation::Bus { id: 2 };
    let tap = DrcLocation::BusTap { id: 3 };
    let partner = |document: &mut SchematicDocument| {
        let label = NetLabel::new(4, Point::new(600, 0), "bias");
        document.net_labels.push(label);
    };
    let wired = |document: &mut SchematicDocument| {
        let wire = Wire::new(5, vec![Point::new(20, 50), Point::new(100, 50)]);
        document.wires.push(wire);
    };
    let narrowed = |document: &mut SchematicDocument| {
        document.buses[0].declaration = BusDeclaration::parse("D[3:0]").ok();
    };
    let shifted = |document: &mut SchematicDocument| {
        document.net_labels[0].pos = Point::new(100, 120);
    };
    for (location, touched) in [
        (&label, [true, false, false, true]),
        (&bus, [false, false, true, false]),
        (&tap, [false, true, true, false]),
    ] {
        let found = [
            moves(&document, None, location, partner),
            moves(&document, None, location, wired),
            moves(&document, None, location, narrowed),
            moves(&document, None, location, shifted),
        ];
        assert_eq!(found, touched, "{location:?}");
    }
}

/// A check lays the sheets side by side. A pin it found on the second one
/// is looked up where that sheet draws it, among that sheet's own objects.
#[test]
fn a_finding_on_a_later_sheet_is_looked_up_where_it_is_drawn() {
    let mut document = SchematicDocument::default();
    document.components.push(
        Component::new(20, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k"),
    );
    let pin = document.components[0].terminal_positions()[0].1;
    let mut catalog = catalog_with_hidden_object(20);
    let (first, second) = (catalog.sheets()[0].id(), catalog.sheets()[1].id());
    catalog
        .assign_objects(catalog.revision(), second, [31])
        .unwrap();
    catalog
        .assign_objects(catalog.revision(), first, [32])
        .unwrap();
    let offset = rspice_design::schematic::owned::projected_sheet_offset(&catalog, 20);
    let projected = Point::new(pin.x + offset.x, pin.y + offset.y);
    assert_ne!(projected, pin);
    let floating = DrcLocation::Terminal {
        component_id: 20,
        component_name: "R1".to_owned(),
        pin_name: "1".to_owned(),
        point: projected,
    };
    let anchor = DrcLocation::Point {
        x: f64::from(projected.x),
        y: f64::from(projected.y),
    };
    let wire = |id: u64| {
        move |document: &mut SchematicDocument| {
            let points = vec![pin, Point::new(pin.x, pin.y - 100)];
            document.wires.push(Wire::new(id, points));
        }
    };
    for location in [&floating, &anchor] {
        assert!(moves(&document, Some(&catalog), location, wire(31)));
        assert!(
            !moves(&document, Some(&catalog), location, wire(32)),
            "a wire at the same place of the first sheet meets nothing there"
        );
    }
}
