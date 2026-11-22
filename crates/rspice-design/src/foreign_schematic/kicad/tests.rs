use super::*;

/// Every item kind a `.kicad_sch` holds, in one small schematic.
const EVERY_ITEM: &str = r#"(kicad_sch
	(version 20250114)
	(generator "eeschema")
	(generator_version "9.0")
	(uuid "11111111-0000-0000-0000-000000000000")
	(paper "A4")
	(title_block
		(title "Divider")
		(date "2026-11-22")
		(rev "B")
		(company "Acme")
		(comment 1 "first")
		(comment 4 "fourth")
	)
	(lib_symbols
		(symbol "Device:R"
			(pin_numbers (hide yes))
			(pin_names (offset 0) (hide yes))
			(exclude_from_sim no)
			(property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
			(symbol "R_0_1"
				(rectangle (start -1.016 -2.54) (end 1.016 2.54)
					(stroke (width 0.254) (type default)) (fill (type none)))
			)
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27)
					(name "~" (effects (font (size 1.27 1.27))))
					(number "1" (effects (font (size 1.27 1.27)))))
				(pin passive inverted (at 0 -3.81 90) (length 1.27) hide
					(name "B" (effects (font (size 1.016 1.016))))
					(number "2" (effects (font (size 1.27 1.27)))))
			)
		)
		(symbol "power:GND"
			(power)
			(property "Value" "GND" (at 0 -3.81 0) (effects (font (size 1.27 1.27))))
			(symbol "GND_0_1"
				(polyline (pts (xy 0 0) (xy 0 -1.27) (xy 1.27 -1.27) (xy 0 -2.54) (xy -1.27 -1.27) (xy 0 -1.27))
					(stroke (width 0) (type default)) (fill (type outline)))
				(circle (center 0 1) (radius 0.5) (stroke (width 0.1524) (type dash)) (fill (type background)))
				(arc (start 1 0) (mid 0 1) (end -1 0) (stroke (width 0) (type default)) (fill (type none)))
				(bezier (pts (xy 0 0) (xy 1 1) (xy 2 1) (xy 3 0)) (stroke (width 0) (type dot)) (fill (type none)))
				(text "G" (at 0 2 0) (effects (font (size 1 1)) (justify left bottom)))
			)
			(symbol "GND_1_1"
				(pin power_in line (at 0 0 270) (length 0) (hide yes)
					(name "GND" (effects (font (size 1.27 1.27))))
					(number "1" (effects (font (size 1.27 1.27)))))
			)
		)
	)
	(junction (at 50.8 30.48) (diameter 0) (color 0 0 0 0) (uuid "a"))
	(no_connect (at 60.96 30.48) (uuid "b"))
	(bus_entry (at 76.2 40.64) (size 2.54 2.54) (stroke (width 0) (type default)) (uuid "c"))
	(wire (pts (xy 50.8 25.4) (xy 50.8 30.48)) (stroke (width 0) (type default)) (uuid "d"))
	(bus (pts (xy 78.74 43.18) (xy 101.6 43.18)) (stroke (width 0) (type default)) (uuid "e"))
	(polyline (pts (xy 10 10) (xy 20 10) (xy 20 20)) (stroke (width 0.5) (type dash_dot)) (uuid "f"))
	(rectangle (start 10 30) (end 20 40) (stroke (width 0) (type default)) (fill (type color) (color 255 0 0 1)) (uuid "g"))
	(circle (center 30 30) (radius 5) (stroke (width 0) (type default)) (fill (type none)) (uuid "h"))
	(arc (start 40 30) (mid 45 25) (end 50 30) (stroke (width 0) (type default)) (fill (type none)) (uuid "i"))
	(bezier (pts (xy 0 0) (xy 1 2) (xy 3 2) (xy 4 0)) (stroke (width 0) (type default)) (fill (type none)) (uuid "j"))
	(text ".tran 1u 10m\n.param r=1k"
		(exclude_from_sim no)
		(at 129.54 127 0)
		(effects (font (size 1.524 1.524)) (justify left bottom))
		(uuid "k")
	)
	(text_box "boxed note"
		(exclude_from_sim no)
		(at 100 100 0)
		(size 20 10)
		(margins 0.9525 0.9525 0.9525 0.9525)
		(stroke (width 0) (type default))
		(fill (type none))
		(effects (font (size 1.27 1.27)) (justify left top))
		(uuid "l")
	)
	(label "out" (at 50.8 25.4 90) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid "m"))
	(global_label "VIN" (shape input) (at 25.4 30.48 180) (fields_autoplaced yes)
		(effects (font (size 1.27 1.27)) (justify right))
		(uuid "n")
		(property "Intersheetrefs" "${INTERSHEET_REFS}" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
	)
	(hierarchical_label "io" (shape bidirectional) (at 101.6 43.18 0) (effects (font (size 1.27 1.27)) (justify left)) (uuid "o"))
	(netclass_flag "" (length 2.54) (shape round) (at 90 30 0) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid "p")
		(property "Netclass" "fast" (at 90 28 0) (effects (font (size 1.27 1.27) italic) (justify left))))
	(rule_area (polyline (pts (xy 0 0) (xy 10 0) (xy 10 10)) (stroke (width 0) (type dash)) (fill (type none)) (uuid "q")))
	(image (at 150 150) (scale 0.5) (uuid "r") (data "iVBORw0KGgo=" "AAAA"))
	(table (column_count 2)
		(border (external yes) (header yes) (stroke (width 0.1524) (type solid)))
		(separators (rows yes) (cols yes) (stroke (width 0.1524) (type solid)))
		(column_widths 10 15)
		(row_heights 5)
		(cells
			(table_cell "a" (exclude_from_sim no) (at 160 160 0) (size 10 5) (margins 1 1 1 1) (span 1 1) (fill (type none)) (effects (font (size 1.27 1.27)) (justify left top)) (uuid "s"))
			(table_cell "b" (exclude_from_sim no) (at 170 160 0) (size 15 5) (margins 1 1 1 1) (span 1 1) (fill (type none)) (effects (font (size 1.27 1.27)) (justify left top)) (uuid "t"))
		)
		(uuid "u")
	)
	(symbol
		(lib_id "Device:R")
		(at 50.8 35.56 90)
		(mirror x)
		(unit 1)
		(exclude_from_sim no)
		(in_bom yes)
		(on_board yes)
		(dnp yes)
		(uuid "v")
		(property "Reference" "R1" (at 53.34 34.29 0) (effects (font (size 1.27 1.27)) (justify left)))
		(property "Value" "10k" (at 53.34 36.83 0) (effects (font (size 1.27 1.27)) (justify left)))
		(property "Sim.Device" "R" (at 50.8 35.56 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(pin "1" (uuid "w"))
		(pin "2" (uuid "x"))
		(instances (project "divider" (path "/11111111-0000-0000-0000-000000000000" (reference "R1") (unit 1))))
	)
	(sheet (at 120 60) (size 15 10)
		(exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no) (fields_autoplaced yes)
		(stroke (width 0.1524) (type solid))
		(fill (color 0 0 0 0.0000))
		(uuid "y")
		(property "Sheetname" "amp" (at 120 59.3 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
		(property "Sheetfile" "amp.kicad_sch" (at 120 70.6 0) (effects (font (size 1.27 1.27)) (justify left top)))
		(pin "in" input (at 120 65 180) (uuid "z") (effects (font (size 1.27 1.27)) (justify left)))
		(instances (project "divider" (path "/11111111-0000-0000-0000-000000000000" (page "2"))))
	)
	(sheet_instances (path "/" (page "1")))
	(embedded_fonts no)
)"#;

fn point(x: f64, y: f64) -> ForeignPoint {
    ForeignPoint::new(units(x).unwrap(), units(y).unwrap())
}

#[test]
fn a_kicad_schematic_keeps_every_item_it_holds() {
    let schematic = read_kicad_schematic(EVERY_ITEM).expect("the schematic reads");
    assert_eq!(schematic.version, 20_250_114);
    assert_eq!(schematic.generator, "eeschema");
    assert_eq!(
        schematic.paper,
        Some(Paper {
            name: "A4".to_owned(),
            size: None,
            portrait: false
        })
    );
    let title = schematic.title_block.as_ref().expect("a title block");
    assert_eq!(
        (title.title.as_str(), title.date.as_str()),
        ("Divider", "2026-11-22")
    );
    assert_eq!(
        (title.revision.as_str(), title.company.as_str()),
        ("B", "Acme")
    );
    assert_eq!(
        title.comments,
        vec![(1, "first".to_owned()), (4, "fourth".to_owned())]
    );

    assert_eq!(schematic.junctions, vec![(point(50.8, 30.48), 0)]);
    assert_eq!(schematic.no_connects, vec![point(60.96, 30.48)]);
    assert_eq!(
        schematic.bus_entries,
        vec![BusEntry {
            at: point(76.2, 40.64),
            size: point(2.54, 2.54)
        }]
    );
    assert_eq!(
        schematic.wires,
        vec![(point(50.8, 25.4), point(50.8, 30.48))]
    );
    assert_eq!(
        schematic.buses,
        vec![(point(78.74, 43.18), point(101.6, 43.18))]
    );

    let kinds = schematic
        .labels
        .iter()
        .map(|label| (label.kind, label.text.as_str(), label.angle))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            (LabelKind::Local, "out", 90),
            (LabelKind::Global(LabelShape::Input), "VIN", 180),
            (LabelKind::Hierarchical(LabelShape::Bidirectional), "io", 0),
            (LabelKind::Directive, "", 0),
        ]
    );
    assert_eq!(schematic.labels[1].effects.across, Across::Right);
    assert_eq!(schematic.rule_areas, 1);

    let text = &schematic.texts[0];
    assert_eq!(text.text, ".tran 1u 10m\n.param r=1k");
    assert_eq!(text.at, point(129.54, 127.0));
    assert_eq!(text.effects.size, (15_240, 15_240));
    assert_eq!(
        (text.effects.across, text.effects.down),
        (Across::Left, Down::Bottom)
    );
    let boxed = &schematic.text_boxes[0];
    assert_eq!(
        (boxed.text.as_str(), boxed.at, boxed.size),
        ("boxed note", point(100.0, 100.0), point(20.0, 10.0))
    );

    let graphics = &schematic.graphics;
    assert_eq!(graphics.len(), 5);
    assert!(matches!(
        &graphics[0],
        Graphic::Polyline { points, stroke, fill: Fill::None }
            if points.len() == 3 && stroke.width == 5_000 && stroke.dash == Dash::DashDot
    ));
    assert!(matches!(
        &graphics[1],
        Graphic::Rectangle { start, end, fill: Fill::Color, .. }
            if *start == point(10.0, 30.0) && *end == point(20.0, 40.0)
    ));
    assert!(matches!(
        &graphics[2],
        Graphic::Circle { center, radius: 50_000, .. } if *center == point(30.0, 30.0)
    ));
    assert!(matches!(
        &graphics[3],
        Graphic::Arc { mid, .. } if *mid == point(45.0, 25.0)
    ));
    assert!(matches!(&graphics[4], Graphic::Bezier { points, .. } if points[3] == point(4.0, 0.0)));

    let image = &schematic.images[0];
    assert_eq!(
        (image.at, image.scale, image.data.as_str()),
        (point(150.0, 150.0), 0.5, "iVBORw0KGgo=AAAA")
    );
    let table = &schematic.tables[0];
    assert_eq!(table.column_count, 2);
    assert_eq!(table.column_widths, vec![100_000, 150_000]);
    assert_eq!(table.row_heights, vec![50_000]);
    assert_eq!(
        table
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );

    let sheet = &schematic.sheets[0];
    assert_eq!(
        (sheet.name.as_str(), sheet.file.as_str()),
        ("amp", "amp.kicad_sch")
    );
    assert_eq!(
        (sheet.at, sheet.size),
        (point(120.0, 60.0), point(15.0, 10.0))
    );
    assert_eq!(sheet.pins.len(), 1);
    assert_eq!(
        (
            sheet.pins[0].name.as_str(),
            sheet.pins[0].shape,
            sheet.pins[0].at,
            sheet.pins[0].angle
        ),
        ("in", LabelShape::Input, point(120.0, 65.0), 180)
    );

    // Nothing the schematic holds was passed over.
    assert!(
        schematic.notices.is_empty(),
        "unexpected notices: {:?}",
        schematic.notices
    );
}

#[test]
fn a_placed_symbol_keeps_its_place_turn_fields_and_designators() {
    let schematic = read_kicad_schematic(EVERY_ITEM).expect("the schematic reads");
    let symbol = &schematic.symbols[0];
    assert_eq!(symbol.lib_id, "Device:R");
    assert_eq!(symbol.library_symbol(), "Device:R");
    assert_eq!(symbol.at, point(50.8, 35.56));
    assert_eq!((symbol.angle, symbol.mirror), (90, Some(Mirror::X)));
    assert!(symbol.dnp);
    assert!(!symbol.exclude_from_sim);
    let reference = symbol.property("Reference").expect("a reference");
    assert_eq!(
        (reference.value.as_str(), reference.at),
        ("R1", point(53.34, 34.29))
    );
    assert_eq!(reference.effects.across, Across::Left);
    let device = symbol.property("Sim.Device").expect("a device field");
    assert!(device.effects.hidden);
    assert_eq!(
        symbol.instances,
        vec![Instance {
            path: "/11111111-0000-0000-0000-000000000000".to_owned(),
            reference: "R1".to_owned(),
            unit: 1
        }]
    );
}

#[test]
fn a_library_symbol_reads_its_artwork_upright_and_its_pins_with_their_marks() {
    let schematic = read_kicad_schematic(EVERY_ITEM).expect("the schematic reads");
    let resistor = schematic.lib_symbol("Device:R").expect("the resistor");
    assert!(resistor.pin_numbers_hidden && resistor.pin_names_hidden);
    assert_eq!(resistor.pin_name_offset, Some(0));
    assert_eq!(resistor.power, None);
    // KiCad's symbol frame runs y up; the records run it down, as the
    // sheet does.
    let reference = resistor.property("Reference").expect("a reference");
    assert_eq!((reference.at, reference.angle), (point(2.032, 0.0), 90));
    let [common, unit] = resistor.units.as_slice() else {
        panic!("two units: {:?}", resistor.units);
    };
    assert_eq!((common.unit, common.body_style), (0, 1));
    assert!(matches!(
        &common.graphics[0],
        Graphic::Rectangle { start, end, stroke, .. }
            if *start == point(-1.016, 2.54) && *end == point(1.016, -2.54) && stroke.width == 2_540
    ));
    assert_eq!((unit.unit, unit.body_style), (1, 1));
    let [top, bottom] = unit.pins.as_slice() else {
        panic!("two pins: {:?}", unit.pins);
    };
    // The top pin's tip stands above the body: y up 3.81 is y down -3.81.
    assert_eq!(
        (top.at, top.angle, top.length),
        (point(0.0, -3.81), 270, 12_700)
    );
    assert_eq!((top.name.as_str(), top.number.as_str()), ("", "1"));
    assert_eq!(
        (top.electrical, top.shape, top.hidden),
        (PinType::Passive, PinShape::Line, false)
    );
    assert_eq!(
        (bottom.shape, bottom.hidden, bottom.name.as_str()),
        (PinShape::Inverted, true, "B")
    );
    assert_eq!(bottom.name_size, Some(10_160));

    let ground = schematic.lib_symbol("power:GND").expect("the ground");
    assert_eq!(ground.power, Some(PowerScope::Global));
    let shapes = &ground.units[0].graphics;
    assert!(
        matches!(&shapes[0], Graphic::Polyline { fill: Fill::Outline, points, .. } if points[1] == point(0.0, 1.27))
    );
    assert!(matches!(
        &shapes[1],
        Graphic::Circle { fill: Fill::Background, stroke, .. } if stroke.dash == Dash::Dash
    ));
    assert!(matches!(&shapes[2], Graphic::Arc { mid, .. } if *mid == point(0.0, -1.0)));
    assert!(matches!(&shapes[3], Graphic::Bezier { stroke, .. } if stroke.dash == Dash::Dot));
    assert!(
        matches!(&shapes[4], Graphic::Text(text) if text.text == "G" && text.at == point(0.0, -2.0))
    );
    assert!(ground.units[1].pins[0].hidden);
}

#[test]
fn kicad_7_to_10_version_headers_read_without_a_notice() {
    for version in [20_230_121, 20_231_120, 20_250_114, 20_251_028, 20_261_106] {
        let text = format!("(kicad_sch (version {version}) (generator \"eeschema\"))");
        let schematic = read_kicad_schematic(&text).expect("the header reads");
        assert_eq!(schematic.version, version);
        assert!(
            schematic.notices.is_empty(),
            "{version}: {:?}",
            schematic.notices
        );
    }
    let older = read_kicad_schematic("(kicad_sch (version 20211123) (generator eeschema))")
        .expect("a KiCad 6 header still reads");
    assert!(
        older.notices[0].contains("older than 7"),
        "{:?}",
        older.notices
    );
}

#[test]
fn unknown_items_are_skipped_and_named_once() {
    let text = r#"(kicad_sch (version 20250114)
		(frobnicate (at 1 2))
		(frobnicate (at 3 4))
		(symbol (lib_id "x:y") (at 0 0 0) (sparkle yes))
		(wire (pts (xy 0 0) (xy 2.54 0)))
	)"#;
    let schematic = read_kicad_schematic(text).expect("the schematic reads");
    assert_eq!(schematic.wires.len(), 1);
    assert_eq!(schematic.symbols.len(), 1);
    assert_eq!(
        schematic.notices,
        vec![
            "KiCad items RSpice does not read were skipped: `frobnicate`, `sparkle` in a symbol."
                .to_owned()
        ]
    );
}

#[test]
fn malformed_text_is_refused_with_its_line_never_a_panic() {
    let cases = [
        ("", 1, "holds no schematic"),
        ("(kicad_sch (version 20250114)", 1, "never closed"),
        ("(kicad_sch\n (version 20250114)))", 2, "closes nothing"),
        (
            "(kicad_sch (version 20250114) (title \"open\n))",
            1,
            "never closed",
        ),
        ("word (kicad_sch)", 1, "outside"),
        ("(kicad_sch (version 1)) (again)", 1, "follows the end"),
        ("(kicad_pcb (version 20250114))", 1, "not a KiCad schematic"),
        ("(kicad_sch (generator eeschema))", 1, "no file version"),
        ("EESchema Schematic File Version 4", 1, "KiCad 5"),
    ];
    for (text, line, words) in cases {
        let error = read_kicad_schematic(text).expect_err(text);
        assert_eq!(error.line, line, "{text}: {error}");
        assert!(error.message.contains(words), "{text}: {error}");
    }
    let deep = format!(
        "{}{}",
        "(a ".repeat(DEEPEST_NESTING + 1),
        ")".repeat(DEEPEST_NESTING + 1)
    );
    assert!(read_kicad_schematic(&deep).is_err());
    // Items missing what they need are left out, not refused.
    let sparse = r#"(kicad_sch (version 20250114)
		(symbol (lib_id "x:y")) (wire (pts (xy 1))) (junction) (label "a")
		(sheet) (text) (arc (start 0 0) (end 1 1)) (polyline (pts (xy 0 nan) (xy 1 1)))
		(lib_symbols (symbol "a" (symbol "a_1_1" (pin passive line (at 0 0 0)))))
	)"#;
    let schematic = read_kicad_schematic(sparse).expect("the schematic reads");
    assert!(schematic.symbols.is_empty() && schematic.labels.is_empty());
    assert!(schematic.wires.is_empty() && schematic.graphics.is_empty());
    assert!(schematic.lib_symbols[0].units[0].pins.is_empty());
}

#[test]
fn quoted_strings_resolve_their_escapes() {
    let tree = parse_tree(r#"(a "x\"y\\z\nw" plain)"#).expect("the tree reads");
    assert_eq!(tree.arg(0), Some("x\"y\\z\nw"));
    assert_eq!(tree.arg(1), Some("plain"));
}

#[test]
fn kicad_6_designators_at_the_files_end_reach_their_symbols() {
    let text = r#"(kicad_sch (version 20211123)
		(symbol (lib_id "Device:R") (at 0 0 0) (uuid 0b8f-11))
		(symbol_instances (path "/0b8f-11" (reference "R7") (unit 1)))
	)"#;
    let schematic = read_kicad_schematic(text).expect("the schematic reads");
    assert_eq!(schematic.symbols[0].instances[0].reference, "R7");
}
