//! A KiCad schematic imports with every pin where the scaled source puts
//! it, and joins exactly what KiCad joins.

use std::collections::{BTreeMap, HashMap};

use rspice_design_model::Point;

use crate::connectivity::{ExtractedConnectivity, extract};
use crate::foreign_schematic::{
    ForeignFlagKind, ForeignImport, ForeignLabelShape, ForeignLibrary, ForeignModelFile,
    ForeignSymbolSource, KicadDesign, import_foreign_schematic, parse_kicad_sch,
};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::schematic::component_type::ComponentType;
use crate::schematic::label_layout::TextEdge;
use crate::schematic::label_position::LabelPosition;
use crate::schematic::net_label::NetLabelSide;
use crate::schematic::rotation::Rotation;

/// KiCad schematics embed their symbols; nothing is looked up.
struct Embedded;

impl ForeignLibrary for Embedded {
    fn symbol(&self, _name: &str) -> Option<ForeignSymbolSource> {
        None
    }
    fn model_file(&self, _name: &str) -> Option<ForeignModelFile> {
        None
    }
    fn model_card(&self, _name: &str) -> Option<String> {
        None
    }
}

/// KiCad's resistor, a VCC and a ground power symbol.
pub(super) const LIBRARY: &str = r##"(lib_symbols
		(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
			(property "Value" "R" (at 0 0 90) (effects (font (size 1.27 1.27))))
			(symbol "R_0_1"
				(rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
				(pin passive line (at 0 -3.81 90) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))))
		(symbol "power:VCC" (power) (pin_names (offset 0) (hide yes))
			(property "Reference" "#PWR" (at 0 -3.81 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Value" "VCC" (at 0 3.81 0) (effects (font (size 1.27 1.27))))
			(symbol "VCC_0_1"
				(polyline (pts (xy -0.762 1.27) (xy 0 2.54) (xy 0.762 1.27)) (stroke (width 0) (type default)) (fill (type none)))
				(polyline (pts (xy 0 0) (xy 0 2.54)) (stroke (width 0) (type default)) (fill (type none))))
			(symbol "VCC_1_1"
				(pin power_in line (at 0 0 90) (length 0) (hide yes) (name "VCC" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))))
		(symbol "power:GND" (power) (pin_names (offset 0) (hide yes))
			(property "Reference" "#PWR" (at 0 -6.35 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Value" "GND" (at 0 -3.81 0) (effects (font (size 1.27 1.27))))
			(symbol "GND_0_1"
				(polyline (pts (xy 0 0) (xy 0 -1.27) (xy 1.27 -1.27) (xy 0 -2.54) (xy -1.27 -1.27) (xy 0 -1.27)) (stroke (width 0) (type default)) (fill (type none))))
			(symbol "GND_1_1"
				(pin power_in line (at 0 0 270) (length 0) (hide yes) (name "GND" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))))
	)"##;

/// A placed symbol of `lib_id` named `reference` at `x y angle`.
pub(super) fn placed(lib_id: &str, reference: &str, value: &str, at: &str) -> String {
    format!(
        r#"(symbol (lib_id "{lib_id}") (at {at}) (unit 1)
			(property "Reference" "{reference}" (at 0 0 0) (effects (font (size 1.27 1.27))))
			(property "Value" "{value}" (at 0 0 0) (effects (font (size 1.27 1.27)))))"#
    )
}

pub(super) fn schematic(items: &[String]) -> String {
    format!(
        "(kicad_sch (version 20250114) (generator \"eeschema\") (paper \"A4\")\n{LIBRARY}\n{}\n)",
        items.join("\n")
    )
}

pub(super) fn wire(from: (f64, f64), to: (f64, f64)) -> String {
    format!(
        "(wire (pts (xy {} {}) (xy {} {})))",
        from.0, from.1, to.0, to.1
    )
}

/// Where a KiCad point in millimetres lands on RSpice's sheet.
pub(super) fn sheet_point(x: f64, y: f64) -> Point {
    let scaled = |mm: f64| (mm * 10_000.0 / 2_540.0).round() as i32;
    Point::new(scaled(x), scaled(y))
}

pub(super) fn import(text: &str) -> ForeignImport {
    let drawing = parse_kicad_sch(text).expect("the schematic reads");
    import_foreign_schematic(&drawing, "imported", &Embedded)
}

/// The drawing's nets, with each part's pins where its cell puts them.
fn connectivity(imported: &ForeignImport) -> ExtractedConnectivity {
    let cells = imported
        .cells
        .iter()
        .map(|cell| (cell.cell.clone(), cell))
        .collect::<HashMap<_, _>>();
    extract(
        &imported.document,
        |binding| {
            cells.get(&binding.cell).map(|cell| {
                ResolvedCellSymbol::from_authored_document(cell.symbol.clone(), &cell.ports)
            })
        },
        |_| None,
    )
}

/// Each terminal's net and place, by part name and pin.
pub(super) fn terminals(imported: &ForeignImport) -> BTreeMap<(String, String), (String, Point)> {
    connectivity(imported)
        .terminals
        .iter()
        .filter_map(|terminal| {
            let component = imported
                .document
                .components
                .iter()
                .find(|component| component.id == terminal.component_id)?;
            Some((
                (component.name.clone(), terminal.pin.clone()),
                (terminal.net_name.clone(), terminal.point),
            ))
        })
        .collect()
}

/// A pin every unit of a part draws is one pin, at the unit whose copy is
/// connected; a second connected copy is named in the report.
#[test]
fn a_pin_every_unit_draws_is_joined_where_the_drawing_connects_it() {
    let font = "(effects (font (size 1.27 1.27)))";
    let pin = |x: f64, y: f64, angle: i32, number: u32| {
        format!(
            r#"(pin passive line (at {x} {y} {angle}) (length 2.54) (name "P{number}" {font}) (number "{number}" {font}))"#
        )
    };
    let library = format!(
        r#"(symbol "Buf:TWO" (symbol "TWO_0_1" {} {}) (symbol "TWO_1_1" {}) (symbol "TWO_2_1" {}))"#,
        pin(0.0, 5.08, 270, 8),
        pin(0.0, -5.08, 90, 4),
        pin(-7.62, 0.0, 0, 1),
        pin(-7.62, 0.0, 0, 2),
    );
    let unit = |at: &str, unit: u32| {
        placed("Buf:TWO", "U1", "TWO", at).replace("(unit 1)", &format!("(unit {unit})"))
    };
    let label = |name: &str, x: f64, y: f64| format!(r#"(label "{name}" (at {x} {y} 0) {font})"#);
    let drawing = schematic(&[
        unit("101.6 50.8 0", 1),
        unit("152.4 50.8 0", 2),
        label("one", 93.98, 50.8),
        label("two", 144.78, 50.8),
        label("supply", 152.4, 45.72),
        label("low", 101.6, 55.88),
        label("other", 152.4, 55.88),
    ])
    .replacen("(lib_symbols", &format!("(lib_symbols\n{library}"), 1);
    let imported = import(&drawing);
    let nets = terminals(&imported)
        .into_iter()
        .map(|((part, pin), (net, _))| format!("{part}.{pin} {net}"))
        .collect::<Vec<_>>();
    assert_eq!(
        nets,
        ["U1.P1 one", "U1.P2 two", "U1.P4 low", "U1.P8 supply"]
    );
    assert!(
        imported.notices.iter().any(|notice| notice.message
            == "U1: every unit draws pin 4, and more than one of them has a connection there. The import joins only that of the first."),
        "{:#?}",
        imported.notices
    );
    // KiCad draws both pins at both units: at the one that is not joined, the
    // lead, the name and the number are artwork.
    let symbol = &imported.cells[0].symbol;
    for lead in [
        [Point::new(0, -20), Point::new(0, -10)],
        [Point::new(200, 20), Point::new(200, 10)],
    ] {
        assert!(
            symbol.body.iter().any(|shape| matches!(
                shape,
                rspice_design_model::symbol_geometry::SymbolShape::Polyline { points, .. }
                    if *points == lead
            )),
            "{lead:?}: {:?}",
            symbol.body
        );
    }
    let texts = symbol_texts(symbol).into_iter().map(|(text, ..)| text);
    assert_eq!(
        texts.collect::<Vec<_>>(),
        ["1", "2", "4", "4", "8", "8", "P4", "P8", "{name}B"]
    );
    assert_eq!(
        imported.document.components[0].symbol_text("{name}B"),
        "U1B"
    );
}

/// A SPICE text goes to ngspice as it is typed, which reads `10MHz` as 10
/// milli and `10x` as ten, and ignores the 7 of `4k7`.
#[test]
fn a_spice_text_s_numbers_are_written_as_ngspice_reads_them() {
    let imported = import(&schematic(&[
        r#"(text ".param f=10MHz n=10x r=4k7\n.temp 10x" (at 20.32 20.32 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#
            .to_owned(),
    ]));
    let directives = imported
        .directives
        .iter()
        .map(|directive| directive.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(directives, [".param f=10M n=10 r=4k7\n.temp 10"]);
}

/// A divider: VCC, R1, a labelled middle, R2, ground.
fn divider() -> String {
    schematic(&[
        placed("Device:R", "R1", "10k", "101.6 50.8 0"),
        placed("Device:R", "R2", "4k7", "101.6 63.5 0"),
        placed("power:VCC", "#PWR01", "VCC", "101.6 46.99 0"),
        placed("power:GND", "#PWR02", "GND", "101.6 67.31 0"),
        wire((101.6, 54.61), (101.6, 59.69)),
        r#"(label "mid" (at 101.6 57.15 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#
            .to_owned(),
    ])
}

#[test]
fn a_divider_joins_what_kicad_joins_with_every_pin_on_its_scaled_point() {
    let imported = import(&divider());
    let terminals = terminals(&imported);
    let net = |part: &str, pin: &str| {
        terminals
            .get(&(part.to_owned(), pin.to_owned()))
            .unwrap_or_else(|| panic!("{part}.{pin} has no terminal: {terminals:?}"))
            .clone()
    };
    assert_eq!(
        net("R1", "+"),
        ("VCC".to_owned(), sheet_point(101.6, 46.99))
    );
    assert_eq!(
        net("R1", "-"),
        ("mid".to_owned(), sheet_point(101.6, 54.61))
    );
    assert_eq!(
        net("R2", "+"),
        ("mid".to_owned(), sheet_point(101.6, 59.69))
    );
    assert_eq!(net("R2", "-"), ("0".to_owned(), sheet_point(101.6, 67.31)));
    // A power symbol is its net's name, not a part.
    let parts = imported
        .document
        .components
        .iter()
        .filter(|component| !component.name.starts_with("GND"))
        .map(|component| component.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(parts, vec!["R1", "R2"]);
    // 100 mil is one RSpice step, so the pins' 50 mil offsets land on half
    // steps; the wire is cut where the label stands on it.
    let wires = imported
        .document
        .wires
        .iter()
        .map(|wire| wire.points.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        wires,
        vec![
            vec![sheet_point(101.6, 54.61), sheet_point(101.6, 57.15)],
            vec![sheet_point(101.6, 57.15), sheet_point(101.6, 59.69)],
        ]
    );
    assert_eq!(sheet_point(101.6, 54.61), Point::new(400, 215));
}

#[test]
fn every_turn_and_mirror_lands_the_pins_where_kicad_puts_them() {
    // KiCad turns counter-clockwise, then mirrors: about x top to bottom,
    // about y left to right. The resistor's pin 1 stands 3.81 mm above its
    // origin before it is turned.
    let cases = [
        ("0", (0.0, -3.81)),
        ("90", (-3.81, 0.0)),
        ("180", (0.0, 3.81)),
        ("270", (3.81, 0.0)),
        ("0) (mirror x", (0.0, 3.81)),
        ("90) (mirror x", (-3.81, 0.0)),
        ("90) (mirror y", (3.81, 0.0)),
        ("270) (mirror y", (-3.81, 0.0)),
    ];
    for (turn, (dx, dy)) in cases {
        let text = schematic(&[placed("Device:R", "R1", "1k", &format!("50.8 50.8 {turn}"))]);
        let imported = import(&text);
        let (_, at) = terminals(&imported)[&("R1".to_owned(), "+".to_owned())].clone();
        assert_eq!(at, sheet_point(50.8 + dx, 50.8 + dy), "turn {turn}");
    }
}

/// KiCad writes a slash in a name as `{slash}`, and older files hold the
/// slash itself: both are one net, named as KiCad shows it. A space, which
/// would end the name in a netlist, is the underscore KiCad writes there.
#[test]
fn a_name_reads_as_kicad_shows_it() {
    let label = |name: &str, at: &str| {
        format!(
            "(label \"{name}\" (at {at} 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"
        )
    };
    let imported = import(&schematic(&[
        placed("Device:R", "R1", "1{slash}2", "50.8 50.8 0"),
        placed("Device:R", "R2", "1k", "76.2 50.8 0"),
        label("VPP{slash}MCLR", "50.8 46.99"),
        label("VPP/MCLR", "76.2 46.99"),
        label("a{space}b", "50.8 54.61"),
        "(text \"a{slash}b ~{c}\" (at 100 100 0) (effects (font (size 1.27 1.27))))".to_owned(),
    ]));
    let terminals = terminals(&imported);
    let net = |part: &str, pin: &str| terminals[&(part.to_owned(), pin.to_owned())].0.clone();
    assert_eq!(net("R1", "+"), "VPP/MCLR");
    assert_eq!(net("R2", "+"), "VPP/MCLR");
    assert_eq!(net("R1", "-"), "a_b");
    assert_eq!(imported.document.components[0].value, "{1/2}");
    assert_eq!(imported.document.design_notes[0].text, "a/b ~{c}");
}

#[test]
fn a_kicad_text_starting_with_a_dot_is_a_directive_and_others_are_notes() {
    let text = schematic(&[
        r#"(text ".tran 1u 10m" (at 20.32 20.32 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#.to_owned(),
        r#"(text "a note" (at 20.32 30.48 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#.to_owned(),
        r#"(text ".param r=1" (exclude_from_sim yes) (at 20.32 40.64 0) (effects (font (size 1.27 1.27))))"#.to_owned(),
    ]);
    let imported = import(&text);
    let directives = imported
        .directives
        .iter()
        .map(|directive| directive.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(directives, vec![".tran 1u 10m"]);
    let notes = imported
        .document
        .design_notes
        .iter()
        .map(|note| note.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(notes, vec![".tran 1u 10m", "a note", ".param r=1"]);
}

#[test]
fn what_the_reader_passed_over_reaches_the_import_report() {
    let text = schematic(&[
        "(frobnicate)".to_owned(),
        r#"(netclass_flag "" (length 2.54) (shape round) (at 10 10 0) (effects (font (size 1.27 1.27))))"#.to_owned(),
    ]);
    let imported = import(&text);
    let notices = imported
        .notices
        .iter()
        .map(|notice| notice.message.as_str())
        .collect::<Vec<_>>();
    assert!(
        notices.iter().any(|notice| notice.contains("`frobnicate`")),
        "{notices:?}"
    );
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("net-class flag")),
        "{notices:?}"
    );
}

#[test]
fn reference_and_value_stand_where_kicad_letters_them() {
    let text = schematic(&[
        r#"(symbol (lib_id "Device:R") (at 50.8 50.8 90) (unit 1)
			(property "Reference" "R1" (at 50.8 46.99 90) (effects (font (size 1.27 1.27))))
			(property "Value" "1k" (at 50.8 54.61 90) (effects (font (size 1.27 1.27)) (justify left))))"#
            .to_owned(),
        wire((46.99, 50.8), (40.64, 50.8)),
    ]);
    let imported = import(&text);
    let part = &imported.document.components[0];
    // A field turned with its quarter-turned symbol reads level.
    let LabelPosition::Placed {
        offset,
        horizontal,
        upward,
        ..
    } = part.name_label_pos
    else {
        panic!(
            "the reference stands where KiCad put it: {:?}",
            part.name_label_pos
        );
    };
    assert_eq!(part.pos + offset, sheet_point(50.8, 46.99));
    assert_eq!(horizontal, TextEdge::Center);
    assert!(!upward);
    let LabelPosition::Placed {
        offset, horizontal, ..
    } = part.value_label_pos
    else {
        panic!(
            "the value stands where KiCad put it: {:?}",
            part.value_label_pos
        );
    };
    assert_eq!(part.pos + offset, sheet_point(50.8, 54.61));
    // Left-justified along a run that reads up the symbol, which the
    // quarter turn points left on the page: the text ends at its point.
    assert_eq!(horizontal, TextEdge::End);
}

#[test]
fn a_kicad_label_letters_its_name_over_the_wire_at_kicad_s_height() {
    use crate::schematic::net_label::{NetLabelDrawing, NetLabelSide};

    let text = schematic(&[
        wire((50.8, 50.8), (63.5, 50.8)),
        r#"(label "left" (at 50.8 50.8 180) (effects (font (size 1.27 1.27)) (justify right bottom)))"#
            .to_owned(),
        r#"(label "right" (at 63.5 50.8 0) (effects (font (size 2.54 2.54)) (justify left bottom)))"#
            .to_owned(),
    ]);
    let imported = import(&text);
    let label = |name: &str| {
        imported
            .document
            .net_labels
            .iter()
            .find(|label| label.name == name)
            .unwrap_or_else(|| panic!("no label {name}"))
    };
    assert_eq!(label("left").side, NetLabelSide::Left);
    assert_eq!(label("right").side, NetLabelSide::Right);
    // KiCad's 50 mil standard height is about half an LTspice flag's.
    assert_eq!(
        label("left").drawing,
        NetLabelDrawing::Lettered {
            size_percent: 48,
            over_wire: true
        }
    );
    assert_eq!(
        label("right").drawing,
        NetLabelDrawing::Lettered {
            size_percent: 96,
            over_wire: true
        }
    );
}

/// KiCad letters an active-low net with a bar, `~{RESET}`, which would end
/// the netlist line it stands on. The net takes a name a line can hold,
/// where a directive reads it too, beside one that already has that name,
/// and the report says so.
#[test]
fn a_kicad_net_name_a_netlist_cannot_hold_is_changed_and_reported() {
    let label = |name: &str, y: f64| {
        format!(
            r#"(label "{name}" (at 50.8 {y} 180) (effects (font (size 1.27 1.27)) (justify right bottom)))"#
        )
    };
    let imported = import(&schematic(&[
        wire((50.8, 50.8), (63.5, 50.8)),
        label("~{RESET}", 50.8),
        wire((50.8, 60.96), (63.5, 60.96)),
        label("V_{OUT}", 60.96),
        wire((50.8, 71.12), (63.5, 71.12)),
        label("VOUT", 71.12),
        r#"(text ".ic V(~{RESET})=1" (at 100 100 0) (effects (font (size 1.27 1.27))))"#.to_owned(),
    ]));
    let mut names = (imported.document.net_labels.iter())
        .map(|label| label.name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["RESET_N", "VOUT", "VOUT_2"]);
    assert!(
        (imported.directives.iter()).any(|directive| directive.text == ".ic V(RESET_N)=1"),
        "{:?}",
        imported.directives
    );
    let said = (imported.notices.iter())
        .map(|notice| notice.message.as_str())
        .find(|message| message.contains("renamed"));
    assert_eq!(
        said,
        Some(
            "A netlist cannot hold every character of these net names, so the nets were \
             renamed: V_{OUT} is VOUT_2, ~{RESET} is RESET_N."
        )
    );
}

/// A global label is drawn inside KiCad's outline, running from its point
/// the way its turn says, with an input's arrow at the point and an
/// output's at the far end, and its name inside; it joins its name as a
/// rail does.
#[test]
fn a_kicad_global_label_draws_kicad_s_outline_round_its_name() {
    use crate::schematic::label_layout::{net_label_flag, net_label_layout, net_label_name_corner};
    use crate::schematic::net_label::{LabelOutline, NetLabelDrawing, NetLabelKind, NetLabelSide};

    let text = schematic(&[
        wire((50.8, 50.8), (63.5, 50.8)),
        r#"(global_label "IN" (shape input) (at 50.8 50.8 180) (effects (font (size 1.27 1.27)) (justify right)))"#
            .to_owned(),
        r#"(global_label "OUT" (shape output) (at 63.5 50.8 0) (effects (font (size 1.27 1.27)) (justify left)))"#
            .to_owned(),
    ]);
    let imported = import(&text);
    let label = |name: &str| {
        imported
            .document
            .net_labels
            .iter()
            .find(|label| label.name == name)
            .unwrap_or_else(|| panic!("no label {name}"))
    };
    let (input, output) = (label("IN"), label("OUT"));
    assert!(matches!(input.kind, NetLabelKind::Supply { .. }));
    assert_eq!(
        (input.side, input.drawing.clone()),
        (
            NetLabelSide::Left,
            NetLabelDrawing::Outlined {
                size_percent: 48,
                outline: LabelOutline::Input
            }
        )
    );
    assert_eq!(output.side, NetLabelSide::Right);
    for (label, tip_at_point) in [(input, true), (output, false)] {
        let corners = net_label_flag(label)
            .unwrap_or_else(|| panic!("{}: a flag", label.name))
            .corners;
        let (x, y) = (label.pos.x as f32, label.pos.y as f32);
        let reach = corners
            .iter()
            .map(|point| (point.x - x).abs())
            .fold(0.0, f32::max);
        // The input's arrow tip is the point, the box set back from it; the
        // output's box starts square at the point and its tip is the far end.
        let set_back = corners[1].x - x;
        assert_eq!(set_back.abs() > 0.0, tip_at_point, "{}", label.name);
        let [far_corner, far_middle] = [corners[2], corners[3]];
        assert_eq!(
            far_middle.x != far_corner.x,
            !tip_at_point,
            "{}",
            label.name
        );
        // The name stands inside the outline, its capitals on the point's
        // line.
        let layout = net_label_layout(label);
        let corner = net_label_name_corner(label);
        assert!((corner.x - x).abs() < reach, "{}", label.name);
        assert!(
            corner.y > y && corner.y - layout.font_size < y,
            "{}",
            label.name
        );
    }
    // Both names reach every sheet and cell, as a rail's does.
    assert!(output.kind.supply_glyph().is_some());
}

/// A bus is drawn as an RSpice bus, declared by the vector label on it; its
/// entries stay wires, and the member labels on them join what KiCad joins.
/// A no-connect marks the pin it stands on as meant to stay open.
#[test]
fn a_bus_its_entries_and_a_no_connect_come_across_as_kicad_draws_them() {
    let text = schematic(&[
        placed("Device:R", "R1", "1k", "101.6 50.8 0"),
        placed("Device:R", "R2", "1k", "127 50.8 0"),
        r#"(bus (pts (xy 88.9 38.1) (xy 139.7 38.1)))"#.to_owned(),
        r#"(label "D[0..7]" (at 91.44 38.1 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#
            .to_owned(),
        r#"(bus_entry (at 99.06 38.1) (size 2.54 2.54))"#.to_owned(),
        r#"(bus_entry (at 124.46 38.1) (size 2.54 2.54))"#.to_owned(),
        wire((101.6, 40.64), (101.6, 46.99)),
        wire((127.0, 40.64), (127.0, 46.99)),
        r#"(label "D0" (at 101.6 43.18 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#
            .to_owned(),
        r#"(label "D0" (at 127 43.18 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#
            .to_owned(),
        r#"(no_connect (at 101.6 54.61))"#.to_owned(),
    ]);
    let imported = import(&text);
    let [bus] = imported.document.buses.as_slice() else {
        panic!("one bus, not {:?}", imported.document.buses);
    };
    assert_eq!(
        bus.declaration.as_ref().map(ToString::to_string).as_deref(),
        Some("D[0:7]")
    );
    assert_eq!(
        bus.points,
        vec![sheet_point(88.9, 38.1), sheet_point(139.7, 38.1)]
    );
    assert!(
        imported
            .document
            .net_labels
            .iter()
            .all(|label| label.name != "D[0..7]"),
        "the bus letters its declaration in place of the label"
    );
    let nets = terminals(&imported);
    let net = |part: &str, pin: &str| nets[&(part.to_owned(), pin.to_owned())].0.clone();
    assert_eq!(net("R1", "+"), "D0");
    assert_eq!(net("R2", "+"), "D0");
    let marked = |name: &str| {
        let part = imported
            .document
            .components
            .iter()
            .find(|part| part.name == name)
            .expect("the part");
        part.no_connect_pins()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(marked("R1"), ["-"]);
    assert!(marked("R2").is_empty());
}

/// A part KiCad keeps out of the simulation is drawn and kept out of it,
/// whether KiCad says so as `exclude_from_sim` or as KiCad 7's `Sim.Enable`.
#[test]
fn a_part_kicad_excludes_from_simulation_is_drawn_and_not_run() {
    let excluded = placed("Device:R", "R1", "1k", "101.6 50.8 0").replacen(
        "(unit 1)",
        "(unit 1) (exclude_from_sim yes)",
        1,
    );
    let disabled = placed("Device:R", "R2", "1k", "127 50.8 0").replacen(
        "(unit 1)",
        r#"(unit 1) (property "Sim.Enable" "0" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"#,
        1,
    );
    let text = schematic(&[
        excluded,
        disabled,
        placed("Device:R", "R3", "1k", "152.4 50.8 0"),
    ]);
    let imported = import(&text);
    let excluded = imported
        .document
        .components
        .iter()
        .map(|part| (part.name.as_str(), part.is_excluded_from_simulation()))
        .collect::<Vec<_>>();
    assert_eq!(excluded, [("R1", true), ("R2", true), ("R3", false)]);
}

/// Each sheet file names a schematic beside the drawing.
struct Blocks;

impl ForeignLibrary for Blocks {
    fn symbol(&self, _name: &str) -> Option<ForeignSymbolSource> {
        None
    }
    fn model_file(&self, _name: &str) -> Option<ForeignModelFile> {
        None
    }
    fn model_card(&self, _name: &str) -> Option<String> {
        None
    }
    fn block_schematic(&self, file: &str) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(file))
    }
}

/// A sheet symbol of `file` named `name`, its box `size` from `at`, with an
/// input pin `in` halfway down its left edge and an output pin `out`
/// halfway down its right one.
fn sheet(name: &str, file: &str, at: (f64, f64), size: (f64, f64)) -> String {
    let pin_y = at.1 + size.1 / 2.0;
    format!(
        r#"(sheet (at {x} {y}) (size {w} {h}) (stroke (width 0.1524) (type solid)) (fill (color 0 0 0 0))
		(uuid "{name}")
		(property "Sheetname" "{name}" (at {x} {top} 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
		(property "Sheetfile" "{file}" (at {x} {bottom} 0) (effects (font (size 1.27 1.27)) (justify left top)))
		(pin "in" input (at {x} {pin_y} 180) (effects (font (size 1.27 1.27)) (justify left)))
		(pin "out" output (at {right} {pin_y} 0) (effects (font (size 1.27 1.27)) (justify right))))"#,
        x = at.0,
        y = at.1,
        w = size.0,
        h = size.1,
        top = at.1 - 0.7,
        bottom = at.1 + size.1 + 0.6,
        right = at.0 + size.0,
    )
}

/// A sheet pin draws KiCad's hierarchical-label outline at the box's edge:
/// an input's arrow points into the sheet, an output's out of it.
#[test]
fn a_sheet_pin_draws_kicad_s_outline_at_the_box_edge() {
    use rspice_design_model::symbol_geometry::SymbolShape;

    let text = schematic(&[sheet("amp", "amp.kicad_sch", (101.6, 50.8), (15.24, 10.16))]);
    let drawing = parse_kicad_sch(&text).expect("the schematic reads");
    let imported = import_foreign_schematic(&drawing, "imported", &Blocks);
    let [cell] = imported.cells.as_slice() else {
        panic!("one cell: {:?}", imported.cells);
    };
    let outlines = cell
        .symbol
        .body
        .iter()
        .filter_map(|shape| match shape {
            SymbolShape::Polyline {
                points,
                closed: true,
                ..
            } if points.len() == 5 => Some(points.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let points = |corners: &[(i32, i32)]| {
        corners
            .iter()
            .map(|&(x, y)| Point::new(x, y))
            .collect::<Vec<_>>()
    };
    // The box's left edge is x 0 and its right x 60; both pins are at y 20.
    // The outline is a 1.27 mm text high, to the nearest 0.25 mm step.
    assert_eq!(
        outlines,
        [
            points(&[(6, 20), (3, 17), (0, 17), (0, 23), (3, 23)]),
            points(&[(60, 20), (57, 17), (54, 17), (54, 23), (57, 23)]),
        ]
    );
}

/// Two sheet symbols of one sheet file are one cell even when their boxes
/// differ: each draws its own box, name and pins, and its terminals stand
/// on its own pins.
#[test]
fn sheet_symbols_of_one_file_are_one_cell_whatever_their_boxes() {
    use rspice_design_model::symbol_geometry::SymbolShape;

    let text = schematic(&[
        sheet("amp1", "amp.kicad_sch", (101.6, 50.8), (15.24, 10.16)),
        sheet("amp2", "amp.kicad_sch", (101.6, 76.2), (25.4, 15.24)),
    ]);
    let drawing = parse_kicad_sch(&text).expect("the schematic reads");
    let imported = import_foreign_schematic(&drawing, "imported", &Blocks);
    let [cell] = imported.cells.as_slice() else {
        panic!("one cell: {:?}", imported.cells);
    };
    assert_eq!(cell.cell, "amp");
    let part = |name: &str| {
        imported
            .document
            .components
            .iter()
            .find(|part| part.name == name)
            .unwrap_or_else(|| panic!("no part {name}"))
    };
    for name in ["amp1", "amp2"] {
        let binding = part(name).library_cell.as_ref().expect("a cell instance");
        assert_eq!(binding.cell, "amp", "{name}");
    }
    // The first draws the cell's own box; the second draws its own, with
    // its own name in it.
    assert!(part("amp1").source_symbol().is_none());
    let own = part("amp2")
        .source_symbol()
        .expect("the larger box draws itself")
        .document();
    let corners = own.body.iter().find_map(|shape| match shape {
        SymbolShape::Polyline {
            points,
            closed: true,
            ..
        } if points.len() == 4 => Some(points.clone()),
        _ => None,
    });
    assert_eq!(
        corners,
        Some(vec![
            Point::new(0, 0),
            Point::new(100, 0),
            Point::new(100, 60),
            Point::new(0, 60)
        ])
    );
    assert!(
        own.body
            .iter()
            .any(|shape| matches!(shape, SymbolShape::Text { text, .. } if text == "amp2"))
    );
    let terminals = terminals(&imported);
    let at = |name: &str, pin: &str| terminals[&(name.to_owned(), pin.to_owned())].1;
    assert_eq!(at("amp1", "in"), sheet_point(101.6, 55.88));
    assert_eq!(at("amp1", "out"), sheet_point(116.84, 55.88));
    assert_eq!(at("amp2", "in"), sheet_point(101.6, 83.82));
    assert_eq!(at("amp2", "out"), sheet_point(127.0, 83.82));
}

/// A field KiCad shows beyond the reference and value is lettered as KiCad
/// shows it, where and as it stands there; a hidden one RSpice keeps
/// nowhere is left out and counted, unless it is empty or an added field
/// nobody named or filled in.
#[test]
fn a_shown_extra_field_is_lettered_where_kicad_shows_it_and_hidden_ones_are_counted() {
    use crate::schematic::value_label::value_pieces;

    let text = schematic(&[r#"(symbol (lib_id "Device:R") (at 101.6 50.8 0) (unit 1)
			(property "Reference" "R1" (at 104.14 49.53 0) (effects (font (size 1.27 1.27)) (justify left)))
			(property "Value" "1k" (at 104.14 52.07 0) (effects (font (size 1.27 1.27)) (justify left)))
			(property "Tolerance" "5%" (at 104.14 54.61 0) (effects (font (size 1.27 1.27)) (justify left)))
			(property "Rating" "0.25W" (at 99.06 54.61 0) (show_name yes) (effects (font (size 1.016 1.016)) (justify right)))
			(property "Footprint" "R_0805" (at 101.6 50.8 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Datasheet" "" (at 101.6 50.8 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Fieldname" "Value" (at 101.6 50.8 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Sim.Device" "R" (at 101.6 50.8 0) (effects (font (size 1.27 1.27)) (hide yes))))"#
        .to_owned()]);
    let imported = import(&text);
    let part = &imported.document.components[0];
    let pieces = value_pieces(part).expect("the texts stand while the part is as it came");
    let lettered = pieces
        .iter()
        .map(|piece| {
            let LabelPosition::Placed {
                offset, horizontal, ..
            } = piece.position
            else {
                panic!("{} stands where KiCad put it", piece.text);
            };
            (piece.text.as_str(), part.pos + offset, horizontal)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        lettered,
        [
            ("1k", sheet_point(104.14, 52.07), TextEdge::Start),
            ("5%", sheet_point(104.14, 54.61), TextEdge::Start),
            ("Rating: 0.25W", sheet_point(99.06, 54.61), TextEdge::End),
        ]
    );
    assert!(pieces[2].size_percent < pieces[1].size_percent);
    let notices = imported
        .notices
        .iter()
        .map(|notice| notice.message.as_str())
        .collect::<Vec<_>>();
    assert!(
        notices.contains(
            &"1 hidden part field(s) were left out (Footprint); RSpice keeps a part's name, value and simulation fields."
        ),
        "{notices:?}"
    );
}

/// KiCad takes a text into its netlist when any line of it is a card, or
/// couples inductors of the drawing. A line that only begins as one does,
/// and a coupling of parts the drawing does not have, leave it a note.
#[test]
fn a_kicad_text_is_spice_when_one_of_its_lines_is() {
    let words = [
        r"* start-up run\n.tran 1u 10m",
        "K1 L1 L2 0.99",
        "K L1 and L2 share a core",
        "K2 L1 L9 0.5",
        ".5 V of headroom",
        ".transient response",
    ];
    let mut items = vec![
        placed("Device:R", "L1", "1m", "101.6 50.8 0"),
        placed("Device:R", "L2", "1m", "111.76 50.8 0"),
    ];
    items.extend(words.iter().enumerate().map(|(row, words)| {
        format!(
            r#"(text "{words}" (at 20.32 {} 0) (effects (font (size 1.27 1.27))))"#,
            20 + 10 * row
        )
    }));
    items.push(
        r#"(text_box "the core\nK3 l1 l2 0.5" (at 101.6 76.2 0) (size 20.32 10.16) (margins 1 1 1 1)
			(stroke (width 0) (type default)) (fill (type none))
			(effects (font (size 1.27 1.27))))"#
            .to_owned(),
    );
    let drawing = schematic(&items)
        .replace("Device:R", "Device:L")
        .replace("\"R_", "\"L_");
    let imported = import(&drawing);
    let directives = imported
        .directives
        .iter()
        .map(|directive| directive.text.as_str())
        .collect::<Vec<_>>();
    assert!(
        directives.contains(&"* start-up run\n.tran 1u 10m"),
        "{directives:?}"
    );
    let couplings = imported
        .document
        .components
        .iter()
        .filter(|part| part.kind == ComponentType::CoupledInductor)
        .map(|part| {
            (
                part.name.as_str(),
                part.value.as_str(),
                part.params.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        couplings,
        [
            ("K1", "0.99", "inductors=\"L1 L2\""),
            ("K3", "0.5", "inductors=\"L1 L2\"")
        ]
    );
    let notes = imported
        .document
        .design_notes
        .iter()
        .map(|note| note.text.as_str())
        .collect::<Vec<_>>();
    for words in &words[2..] {
        assert!(notes.contains(words), "{notes:?}");
        assert!(!directives.contains(words), "{directives:?}");
    }
}

/// A KiCad text box comes across as a note in its box, its text in from
/// the box's edges by KiCad's margins; a box of SPICE directives is a
/// directive, and a box KiCad draws no outline for draws none.
#[test]
fn a_kicad_text_box_is_a_note_in_its_box() {
    use crate::schematic::documentation_shape::DocumentationShapeGeometry;

    let text = schematic(&[
        r#"(text_box "boxed note" (at 101.6 50.8 0) (size 20.32 10.16) (margins 1.27 1.27 1.27 1.27)
			(stroke (width 0) (type default)) (fill (type none))
			(effects (font (size 1.27 1.27)) (justify left top)))"#
            .to_owned(),
        r#"(text_box ".param r=1k" (at 101.6 76.2 0) (size 20.32 10.16) (margins 1.27 1.27 1.27 1.27)
			(stroke (width -0.0001) (type default)) (fill (type none))
			(effects (font (size 1.27 1.27)) (justify left top)))"#
            .to_owned(),
    ]);
    let imported = import(&text);
    let notes = imported
        .document
        .design_notes
        .iter()
        .map(|note| (note.text.as_str(), note.pos))
        .collect::<Vec<_>>();
    // In by the box's margins, then raised so the first line's baseline
    // falls where KiCad draws it.
    assert_eq!(
        notes,
        [
            ("boxed note", sheet_point(102.87, 51.56)),
            (".param r=1k", sheet_point(102.87, 76.96))
        ]
    );
    let lettering = imported.document.design_notes[0]
        .lettering
        .expect("lettered as KiCad letters it");
    assert_eq!(
        (lettering.along, lettering.across),
        (TextEdge::Start, TextEdge::Start)
    );
    let directives = imported
        .directives
        .iter()
        .map(|directive| directive.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(directives, [".param r=1k"]);
    let boxes = imported
        .document
        .documentation_shapes
        .iter()
        .map(|shape| shape.geometry.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        boxes,
        [DocumentationShapeGeometry::Rectangle {
            first: sheet_point(101.6, 50.8),
            opposite: sheet_point(121.92, 60.96),
        }]
    );
}

/// KiCad's images and tables have no place on an RSpice sheet: each kind
/// is left out and the import report says how many.
#[test]
fn images_and_tables_are_left_out_and_counted() {
    let text = schematic(&[
        r#"(image (at 150 150) (scale 0.5) (uuid "r") (data "iVBORw0KGgo=" "AAAA"))"#.to_owned(),
        r#"(table (column_count 1) (column_widths 10) (row_heights 5)
			(cells (table_cell "a" (at 160 160 0) (size 10 5) (span 1 1) (fill (type none)) (effects (font (size 1.27 1.27)) (justify left top)) (uuid "s")))
			(uuid "u"))"#
            .to_owned(),
    ]);
    let imported = import(&text);
    let notices = imported
        .notices
        .iter()
        .map(|notice| notice.message.as_str())
        .collect::<Vec<_>>();
    for said in [
        "1 image(s) were left out; RSpice draws no images on a sheet.",
        "1 table(s) were left out; RSpice draws no tables on a sheet.",
    ] {
        assert!(notices.contains(&said), "{notices:?}");
    }
    assert!(imported.document.design_notes.is_empty());
}

/// A pin name KiCad letters inside the body reads up a lead that runs up
/// and down, from the body's side of the lead's inner end: down into the
/// body from a pin at the top, up into it from one at the bottom. A name on
/// a lead that runs across reads across, as before.
#[test]
fn an_inside_pin_name_on_an_upright_lead_reads_up_it_as_kicad_letters_it() {
    let text = format!(
        "(kicad_sch (version 20250114) (generator \"eeschema\") (paper \"A4\")\n{}\n{}\n)",
        r##"(lib_symbols
		(symbol "Test:AMP" (pin_names (offset 1.016))
			(property "Reference" "U" (at 0 0 0) (effects (font (size 1.27 1.27))))
			(symbol "AMP_0_1" (rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "AMP_1_1"
				(pin power_in line (at 0 8.89 270) (length 3.81) (name "V+" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
				(pin power_in line (at 0 -8.89 90) (length 3.81) (name "V-" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
				(pin input line (at -7.62 0 0) (length 2.54) (name "IN" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27))))))))"##,
        placed("Test:AMP", "U1", "AMP", "101.6 101.6 0"),
    );
    let imported = import(&text);
    let [cell] = imported.cells.as_slice() else {
        panic!("one cell, not {:?}", imported.cells);
    };
    let mut names = cell
        .symbol
        .pins
        .iter()
        .map(|pin| {
            (
                pin.name.clone(),
                pin.name_at
                    .as_ref()
                    .map(|at| (at.offset, at.reach, at.upward)),
            )
        })
        .collect::<Vec<_>>();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    // 3.81 mm of lead and 1.016 mm of offset are 19 world units.
    assert_eq!(
        names,
        [
            ("IN".to_owned(), None),
            (
                "V+".to_owned(),
                Some((Point::new(0, 19), Point::new(0, 1), true))
            ),
            (
                "V-".to_owned(),
                Some((Point::new(0, -19), Point::new(0, -1), true))
            ),
        ]
    );
}

/// A text a KiCad symbol letters (a pin number here) keeps the size KiCad
/// states for it, as a part's fields and its pin names do, rather than the
/// nearest of RSpice's three symbol text sizes, which drew KiCad's standard
/// 1.27 mm lettering at two thirds of its height.
#[test]
fn a_kicad_symbol_s_text_keeps_the_size_kicad_states() {
    use crate::symbol::SymbolShape;
    use rspice_design_model::symbol_geometry::SymbolTextSize;

    let text = format!(
        "(kicad_sch (version 20250114) (generator \"eeschema\") (paper \"A4\")\n{}\n{}\n)",
        r##"(lib_symbols
		(symbol "Test:PAIR" (pin_names (offset 1.016))
			(property "Reference" "U" (at 0 0 0) (effects (font (size 1.27 1.27))))
			(symbol "PAIR_0_1" (rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "PAIR_1_1"
				(pin input line (at -7.62 0 0) (length 2.54) (name "A" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
				(pin input line (at 7.62 0 180) (length 2.54) (name "B" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 2.54 2.54))))))))"##,
        placed("Test:PAIR", "U1", "PAIR", "101.6 101.6 0"),
    );
    let imported = import(&text);
    let [cell] = imported.cells.as_slice() else {
        panic!("one cell, not {:?}", imported.cells);
    };
    let mut sizes = cell
        .symbol
        .body
        .iter()
        .filter_map(|shape| match shape {
            SymbolShape::Text { text, size, .. } => Some((text.clone(), *size)),
            _ => None,
        })
        .collect::<Vec<_>>();
    sizes.sort_by(|a, b| a.0.cmp(&b.0));
    // A KiCad size is the letters' cap height: 1.27 mm is 5 world units of
    // cap, a 7-unit type size.
    assert_eq!(
        sizes,
        [
            ("1".to_owned(), SymbolTextSize::AsDrawn(7)),
            ("2".to_owned(), SymbolTextSize::AsDrawn(14)),
        ]
    );
}

/// KiCad's VDD and VSS: an open arrow on a stem, and a stem ending in a
/// solid arrowhead.
const RAILS: &str = r##"(lib_symbols
		(symbol "power:VDD" (power) (pin_names (offset 0) (hide yes))
			(property "Reference" "#PWR" (at 0 -3.81 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Value" "VDD" (at 0 3.556 0) (effects (font (size 1.27 1.27))))
			(symbol "VDD_0_1"
				(polyline (pts (xy -0.762 1.27) (xy 0 2.54)) (stroke (width 0) (type default)) (fill (type none)))
				(polyline (pts (xy 0 2.54) (xy 0.762 1.27)) (stroke (width 0) (type default)) (fill (type none)))
				(polyline (pts (xy 0 0) (xy 0 2.54)) (stroke (width 0) (type default)) (fill (type none))))
			(symbol "VDD_1_1"
				(pin power_in line (at 0 0 90) (length 0) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))))
		(symbol "power:VSS" (power) (pin_names (offset 0) (hide yes))
			(property "Reference" "#PWR" (at 0 -3.81 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Value" "VSS" (at 0 3.556 0) (effects (font (size 1.27 1.27))))
			(symbol "VSS_0_1"
				(polyline (pts (xy 0 0) (xy 0 2.54)) (stroke (width 0) (type default)) (fill (type none)))
				(polyline (pts (xy 0.762 1.27) (xy -0.762 1.27) (xy 0 2.54) (xy 0.762 1.27)) (stroke (width 0) (type default)) (fill (type outline))))
			(symbol "VSS_1_1"
				(pin power_in line (at 0 0 90) (length 0) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))))
	)"##;

/// A power symbol placed at `at` with its value lettered at `value`.
fn rail(lib_id: &str, reference: &str, name: &str, at: &str, value: &str) -> String {
    format!(
        r#"(symbol (lib_id "{lib_id}") (at {at}) (unit 1)
			(property "Reference" "{reference}" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
			(property "Value" "{name}" (at {value} 0) (effects (font (size 1.27 1.27)))))"#
    )
}

#[test]
fn a_power_symbol_draws_kicad_s_artwork_and_letters_its_name_where_kicad_does() {
    use crate::schematic::label_layout::{
        IMPORTED_TEXT_WORLD, LINE_BOX_EM, LayoutPoint, NET_LABEL_FONT_WORLD,
        NET_LABEL_GLYPH_WIDTH_WORLD, TEXT_ASCENT_EM, net_label_fills, net_label_layout,
        supply_glyph_marks,
    };
    use crate::schematic::net_label::NetLabelKind;

    let text = format!(
        "(kicad_sch (version 20250114) (generator \"eeschema\") (paper \"A4\")\n{RAILS}\n{}\n{}\n)",
        rail("power:VDD", "#PWR01", "VDD", "101.6 50.8 0", "101.6 47.244"),
        // Turned half round, the arrowhead points down; the value stays
        // upright under it.
        rail(
            "power:VSS",
            "#PWR02",
            "VSS",
            "101.6 63.5 180",
            "101.6 67.056"
        ),
    );
    let imported = import(&text);
    let label = |name: &str| {
        imported
            .document
            .net_labels
            .iter()
            .find(|label| label.name == name)
            .unwrap_or_else(|| panic!("no label {name}: {:?}", imported.document.net_labels))
    };
    let (vdd, vss) = (label("VDD"), label("VSS"));
    // Still a rail: its name joins every sheet, as KiCad's power symbol does.
    assert!(matches!(vdd.kind, NetLabelKind::Supply { .. }));
    assert!(matches!(vss.kind, NetLabelKind::Supply { .. }));
    assert_eq!(vdd.pos, sheet_point(101.6, 50.8));
    // KiCad's strokes, from the pin, in world units: 2.54 mm is 10.
    let strokes = |label: &crate::schematic::net_label::NetLabel| {
        let mut strokes = supply_glyph_marks(label)
            .into_iter()
            .map(|pair| {
                pair.map(|point| {
                    (
                        (point.x - label.pos.x as f32).round() as i32,
                        (point.y - label.pos.y as f32).round() as i32,
                    )
                })
            })
            .collect::<Vec<_>>();
        strokes.sort_unstable();
        strokes
    };
    assert_eq!(
        strokes(vdd),
        [
            [(-3, -5), (0, -10)],
            [(0, -10), (3, -5)],
            [(0, 0), (0, -10)],
        ]
    );
    assert_eq!(
        strokes(vss),
        [
            [(-3, 5), (3, 5)],
            [(0, 0), (0, 10)],
            [(0, 10), (-3, 5)],
            [(3, 5), (0, 10)],
        ]
    );
    // VSS's arrowhead is solid; VDD fills nothing.
    assert!(net_label_fills(vdd).is_empty());
    let fills = net_label_fills(vss);
    let [triangle] = fills.as_slice() else {
        panic!("one filled triangle, not {fills:?}");
    };
    let mut corners = triangle
        .map(|point| {
            (
                (point.x - vss.pos.x as f32).round() as i32,
                (point.y - vss.pos.y as f32).round() as i32,
            )
        })
        .to_vec();
    corners.sort_unstable();
    assert_eq!(corners, [(-3, 5), (0, 10), (3, 5)]);
    // The name stands centred across the value's point at KiCad's value
    // size, as a KiCad label of that size is lettered, with no attachment
    // mark, its baseline where KiCad draws it: 0.58 mm below the point of a
    // centred 1.27 mm value.
    for (label, value) in [(vdd, (101.6, 47.244)), (vss, (101.6, 67.056))] {
        let layout = net_label_layout(label);
        assert_eq!(layout.font_size, f32::from(IMPORTED_TEXT_WORLD) * 0.48);
        assert!(layout.font_size < NET_LABEL_FONT_WORLD);
        assert_eq!(layout.diamond_half, 0.0);
        assert!(!layout.upward);
        let width = 3.0 * NET_LABEL_GLYPH_WIDTH_WORLD / NET_LABEL_FONT_WORLD * layout.font_size;
        let baseline = LayoutPoint::new(
            layout.corner.x + width * 0.5,
            layout.corner.y - layout.font_size * (LINE_BOX_EM - TEXT_ASCENT_EM),
        );
        let expected = (value.0 / 0.254, (value.1 + 0.58) / 0.254);
        assert!(
            (f64::from(baseline.x) - expected.0).abs() < 0.01
                && (f64::from(baseline.y) - expected.1).abs() < 0.2,
            "{} stands at {baseline:?}, not {expected:?}",
            label.name
        );
    }
}

/// Where KiCad 10 draws the first baseline of a 1.524 mm text, as its own
/// SVG export measures it: a free text hung from, centred on or standing on
/// its point, and a text box's text hung from its top margin.
#[test]
fn a_kicad_text_s_lines_stand_where_kicad_draws_them() {
    use crate::schematic::label_layout::{LINE_BOX_EM, TEXT_ASCENT_EM};

    let free = |text: &str, x: f64, justify: &str| {
        format!(
            r#"(text "{text}" (exclude_from_sim yes) (at {x} 50 0) (effects (font (size 1.524 1.524)) (justify {justify})))"#
        )
    };
    let text = schematic(&[
        free("hung", 50.0, "left top"),
        free("centred", 80.0, "left"),
        free("standing", 110.0, "left bottom"),
        r#"(text_box "boxed\nsecond" (exclude_from_sim yes) (at 50 110 0) (size 15 9) (margins 1.143 1.143 1.143 1.143)
			(stroke (width 0) (type default)) (fill (type none))
			(effects (font (size 1.524 1.524)) (justify left top)))"#
            .to_owned(),
    ]);
    let imported = import(&text);
    for (text, kicad) in [
        ("hung", 51.339),
        ("centred", 50.447),
        ("standing", 49.556),
        ("boxed\nsecond", 112.731),
    ] {
        let note = imported
            .document
            .design_notes
            .iter()
            .find(|note| note.text == text)
            .unwrap_or_else(|| panic!("no note {text:?}"));
        let lettering = note.lettering.expect("lettered as KiCad letters it");
        let size = note.lettered_size_world();
        let (first, _) = note.lettered_lines(lettering, &note.text)[0];
        let baseline = first.anchor.y - size * LINE_BOX_EM * 0.5 + size * TEXT_ASCENT_EM;
        // Within half a world unit, the step a note's point is placed on.
        assert!(
            (f64::from(baseline) * 0.254 - kicad).abs() < 0.14,
            "{text:?}: first baseline at {:.3} mm, KiCad's at {kicad} mm",
            f64::from(baseline) * 0.254
        );
    }
}

/// A drawing of `items` over the library symbol `symbol` and [`LIBRARY`]'s.
fn schematic_with(symbol: &str, items: &[String]) -> String {
    schematic(items).replacen("(lib_symbols", &format!("(lib_symbols\n{symbol}"), 1)
}

/// A library pin with its tip at `at`, an x, a y and the angle its lead runs
/// in at.
fn library_pin(at: &str, name: &str, number: &str) -> String {
    format!(
        r#"(pin passive line (at {at}) (length 2.54) (name "{name}" (effects (font (size 1.27 1.27)))) (number "{number}" (effects (font (size 1.27 1.27)))))"#
    )
}

/// The same for a pin of KiCad's type `kind` that it hides.
fn hidden_pin(kind: &str, at: &str, name: &str, number: &str) -> String {
    library_pin(at, name, number)
        .replacen("(pin passive", &format!("(pin {kind}"), 1)
        .replacen("(length 2.54)", "(length 0) (hide yes)", 1)
}

/// The two pins of a connector fit their wires whichever side of them its
/// body stands on: it stands on the side KiCad draws it.
#[test]
fn a_mirrored_connector_stands_on_the_side_kicad_draws_it() {
    let library = format!(
        r#"(symbol "Test:CONN" (symbol "CONN_0_1" (rectangle (start -1.27 1.27) (end 1.27 -3.81) (stroke (width 0.254) (type default)) (fill (type none)))) (symbol "CONN_1_1" {} {}))"#,
        library_pin("-3.81 0 0", "Pin_1", "1"),
        library_pin("-3.81 -2.54 0", "Pin_2", "2"),
    );
    for (turn, mirrored) in [("0", false), ("0) (mirror y", true)] {
        let at = format!("101.6 101.6 {turn}");
        let imported = import(&schematic_with(
            &library,
            &[placed("Test:CONN", "J1", "CONN", &at)],
        ));
        let part = &imported.document.components[0];
        assert_eq!(
            (part.pos, part.mirror_h, part.rotation),
            (sheet_point(101.6, 101.6), mirrored, Rotation::R0)
        );
        let tip = if mirrored { 105.41 } else { 97.79 };
        let pin = |pin: &str| terminals(&imported)[&("J1".to_owned(), pin.to_owned())].1;
        assert_eq!(pin("Pin_1"), sheet_point(tip, 101.6));
        assert_eq!(pin("Pin_2"), sheet_point(tip, 104.14));
    }
}

/// A child sheet that nothing is wired to has no pins to stand by: each
/// stands where KiCad draws it.
#[test]
fn child_sheets_without_pins_stand_where_kicad_draws_them() {
    let bare = |name: &str, at: (f64, f64)| {
        let sheet = sheet(name, &format!("{name}.kicad_sch"), at, (25.4, 15.24));
        let (box_and_name, _) = sheet.split_once("(pin").expect("a sheet has pins");
        format!("{box_and_name})")
    };
    let text = schematic(&[bare("one", (50.8, 50.8)), bare("two", (101.6, 76.2))]);
    let drawing = parse_kicad_sch(&text).expect("the schematic reads");
    let imported = import_foreign_schematic(&drawing, "imported", &Blocks);
    let parts = imported.document.components.iter();
    assert_eq!(
        parts
            .map(|part| (part.name.as_str(), part.pos))
            .collect::<Vec<_>>(),
        [
            ("one", sheet_point(50.8, 50.8)),
            ("two", sheet_point(101.6, 76.2))
        ]
    );
}

/// KiCad turns a symbol's pin names and texts with the part, and letters
/// them level or upward: a level name of a part turned a quarter reads up its
/// lead, and an upward one reads level.
#[test]
fn the_lettering_of_a_turned_kicad_part_turns_with_it() {
    use rspice_design_model::symbol_geometry::SymbolTextRotation;

    let library = format!(
        r#"(symbol "Test:AMP" (pin_names (offset 1.016)) (symbol "AMP_0_1" (rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type none)))) (symbol "AMP_1_1" {} {}))"#,
        library_pin("0 7.62 270", "V+", "1"),
        library_pin("-7.62 0 0", "IN", "2"),
    );
    let imported = import(&schematic_with(
        &library,
        &[placed("Test:AMP", "U1", "AMP", "101.6 101.6 90")],
    ));
    let part = &imported.document.components[0];
    assert_eq!(part.rotation, Rotation::R270);
    let cell = &imported.cells[0];
    let hangs = |turns: bool| {
        let mut document = cell.symbol.clone();
        document.texts_turn &= turns;
        let symbol = ResolvedCellSymbol::from_authored_document(document, &cell.ports);
        ["IN", "V+"].map(|name| {
            let pin = symbol.connectable_pins().find(|pin| pin.name == name);
            let hang = part.pin_name_hang(symbol.document(), pin.expect("the pin"));
            (hang.horizontal, hang.vertical, hang.upward)
        })
    };
    // Turned counter-clockwise, the left pin stands at the bottom and the top
    // one at the left: each name starts at its lead and reads along it, also in
    // a symbol whose other texts stay level.
    for texts_turn in [true, false] {
        assert_eq!(
            hangs(texts_turn),
            [
                (TextEdge::Start, TextEdge::Center, true),
                (TextEdge::Start, TextEdge::Center, false),
            ],
            "texts turn: {texts_turn}"
        );
    }
    let reading = |rotation| part.symbol_text_reading(&cell.symbol, rotation);
    assert_eq!(reading(SymbolTextRotation::R0), SymbolTextRotation::R90);
    assert_eq!(reading(SymbolTextRotation::R90), SymbolTextRotation::R0);
}

/// The texts of `symbol`, each with its anchor, its size and whether it reads
/// upward, in the order of their letters.
fn symbol_texts(symbol: &crate::symbol::SymbolDocument) -> Vec<(&str, Point, f64, bool)> {
    use rspice_design_model::symbol_geometry::{SymbolShape, SymbolTextRotation};

    let mut texts = symbol
        .body
        .iter()
        .filter_map(|shape| match shape {
            SymbolShape::Text {
                anchor,
                text,
                size,
                rotation,
                ..
            } => Some((
                text.as_str(),
                *anchor,
                f64::from(size.height()),
                *rotation == SymbolTextRotation::R90,
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    texts.sort_by(|a, b| a.0.cmp(b.0).then(a.1.x.cmp(&b.1.x)));
    texts
}

/// Names outside the body stand over a level lead and beside an upright one,
/// each at its own size and as KiCad writes it, though two pins have it. A
/// number stands across its lead from the name, and over it where there is
/// none.
#[test]
fn pin_names_outside_the_body_and_numbers_stand_where_kicad_letters_them() {
    let library = format!(
        r#"(symbol "Test:TUBE" (pin_names (offset 0)) (symbol "TUBE_0_1" (rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type none)))) (symbol "TUBE_1_1" {} {} {} {}))"#,
        library_pin("0 7.62 270", "A", "1"),
        library_pin("-7.62 0 0", "A", "2"),
        library_pin("7.62 0 180", "~", "3"),
        library_pin("0 -7.62 90", "K", "4").replacen("1.27 1.27", "0.762 0.762", 1),
    );
    let imported = import(&schematic_with(
        &library,
        &[placed("Test:TUBE", "V1", "TUBE", "101.6 101.6 0")],
    ));
    let symbol = &imported.cells[0].symbol;
    let shown = symbol.pins.iter().filter(|pin| !pin.name_hidden);
    let shown = shown.map(|pin| {
        let at = pin.name_at.expect("the drawing places the name");
        (pin.name.as_str(), at.offset, at.reach, at.upward)
    });
    // The upper lead is ten units long: the name stands beside its middle.
    assert_eq!(
        shown.collect::<Vec<_>>(),
        [("A", Point::new(-1, 5), Point::new(-1, 0), true)]
    );
    assert_eq!(symbol.pin_name_size, Some(7));
    assert_eq!(
        symbol_texts(symbol),
        [
            ("1", Point::new(4, -25), 7.0, true),
            ("2", Point::new(-25, 4), 7.0, false),
            ("3", Point::new(25, -5), 7.0, false),
            ("4", Point::new(4, 25), 7.0, true),
            ("A", Point::new(-25, -5), 7.0, false),
            ("K", Point::new(-3, 25), 4.0, true),
        ]
    );
}

/// A part RSpice has a component of its own for keeps that component's
/// terminals, and letters the pin names KiCad shows.
#[test]
fn a_native_part_letters_the_pin_names_kicad_shows() {
    let shown = schematic(&[placed("Device:R", "R1", "1k", "50.8 50.8 0")])
        .replacen(
            "(pin_names (offset 0) (hide yes))",
            "(pin_names (offset 0))",
            1,
        )
        .replacen("(name \"~\"", "(name \"A\"", 1);
    let imported = import(&shown);
    let part = &imported.document.components[0];
    assert_eq!(part.kind, ComponentType::Resistor);
    let symbol = part.source_symbol().expect("KiCad's own symbol").document();
    let texts = symbol_texts(symbol).into_iter().map(|(text, ..)| text);
    assert_eq!(texts.collect::<Vec<_>>(), ["A"]);
}

/// A hierarchical label is a port that stands off its point the way KiCad
/// runs the label, not over what the label is wired to.
#[test]
fn a_hierarchical_label_is_a_port_on_the_side_kicad_draws_it() {
    let sides = [
        ("0", Point::new(10, 0)),
        ("90", Point::new(0, -10)),
        ("180", Point::new(-10, 0)),
        ("270", Point::new(0, 10)),
    ];
    for (turn, side) in sides {
        let imported = import(&schematic(&[format!(
            r#"(hierarchical_label "in" (shape input) (at 50.8 50.8 {turn}) (effects (font (size 1.27 1.27))))"#
        )]));
        let port = &imported.document.components[0];
        assert_eq!(port.kind, ComponentType::Port);
        let at = sheet_point(50.8, 50.8);
        assert_eq!(port.terminal_positions()[0].1, at, "turn {turn}");
        assert_eq!(port.pos - at, side, "turn {turn}");
    }
}

/// A unit's name reads as its own symbol letters it, level here, though the
/// unit stands turned beside the one that carries the part.
#[test]
fn the_name_of_a_turned_unit_reads_as_kicad_letters_it() {
    let library = format!(
        r#"(symbol "Buf:TWO" (symbol "TWO_1_1" {}) (symbol "TWO_2_1" {}))"#,
        library_pin("-7.62 0 0", "A", "1"),
        library_pin("-7.62 0 0", "B", "2"),
    );
    let turned = placed("Buf:TWO", "U1", "TWO", "152.4 50.8 90")
        .replace("(unit 1)", "(unit 2)")
        .replacen("\"U1\" (at 0 0 0)", "\"U1\" (at 152.4 45.72 90)", 1);
    let carrier = placed("Buf:TWO", "U1", "TWO", "101.6 50.8 0");
    let imported = import(&schematic_with(&library, &[carrier, turned]));
    let texts = symbol_texts(&imported.cells[0].symbol);
    let name = texts
        .iter()
        .find(|(text, ..)| text.ends_with('B') && *text != "B");
    let (_, at, _, upward) = name.expect("the unit is named");
    assert_eq!((*at, *upward), (Point::new(200, -20), false));
}

/// A label that the import makes global for a part on another sheet gets an
/// outline, which stands off the wire: beyond its end, or over its middle.
#[test]
fn a_local_label_made_global_stands_clear_of_its_wire() {
    let named = |name: &str, x: f64, y: f64| {
        format!(
            r#"(label "{name}" (at {x} {y} 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"#
        )
    };
    let text = schematic(&[
        wire((50.8, 50.8), (76.2, 50.8)),
        named("left", 50.8, 50.8),
        named("over", 63.5, 50.8),
        named("right", 76.2, 50.8),
        wire((101.6, 50.8), (101.6, 76.2)),
        named("beside", 101.6, 63.5),
    ]);
    let mut drawing = parse_kicad_sch(&text).expect("the schematic reads");
    for flag in &mut drawing.flags {
        flag.kind = ForeignFlagKind::Global {
            shape: ForeignLabelShape::Passive,
        };
    }
    let imported = import_foreign_schematic(&drawing, "imported", &Embedded);
    let labels = imported.document.net_labels.iter();
    assert_eq!(
        labels
            .map(|label| (label.name.as_str(), label.side))
            .collect::<Vec<_>>(),
        [
            ("left", NetLabelSide::Left),
            ("over", NetLabelSide::RisingAbove),
            ("right", NetLabelSide::Right),
            ("beside", NetLabelSide::Right),
        ]
    );
}

/// KiCad letters a number over a lead that lies level on the sheet and to the
/// left of an upright one, however the part is turned and mirrored.
#[test]
fn the_pin_numbers_of_a_turned_part_stand_over_or_left_of_its_leads() {
    for turn in ["0", "90", "180", "270", "0) (mirror y", "90) (mirror x"] {
        let part = placed("Device:R", "R1", "1k", &format!("50.8 50.8 {turn}"));
        let drawing = schematic(&[part]).replace("(pin_numbers (hide yes))", "");
        let imported = import(&drawing);
        let part = &imported.document.components[0];
        let symbol = part.source_symbol().expect("KiCad's own symbol");
        let ends = part.terminal_positions();
        let upright = ends[0].1.x == ends[1].1.x;
        let numbers = symbol_texts(symbol.document());
        assert_eq!(numbers.len(), 2, "turn {turn}");
        for (_, at, ..) in numbers {
            let at = part.transform_point(at);
            let off = if upright { at.x } else { at.y };
            assert!((-6..=-4).contains(&off), "turn {turn}: {at:?}");
        }
    }
}

/// KiCad joins a hidden power input to the net of its name, wired or not, and
/// no other hidden pin. The part holds the net, and the sheet draws nothing.
#[test]
fn a_hidden_power_pin_joins_the_net_of_its_name() {
    let library = format!(
        r#"(symbol "Test:IC" (symbol "IC_1_1" {} {} {} {} {} {}))"#,
        library_pin("-7.62 0 0", "IN", "1"),
        hidden_pin("power_in", "0 5.08 270", "VCC", "2"),
        hidden_pin("power_in", "0 -5.08 90", "GND", "3"),
        // A second ground at the place of the first.
        hidden_pin("power_in", "0 -5.08 90", "GND", "4"),
        hidden_pin("passive", "2.54 5.08 270", "VCC", "5"),
        hidden_pin("power_in", "5.08 0 180", "VPP", "6"),
    );
    let imported = import(&schematic_with(
        &library,
        &[
            placed("Test:IC", "U1", "IC", "101.6 101.6 0"),
            placed("Test:IC", "U2", "IC", "152.4 101.6 0"),
            placed("Device:R", "R1", "1k", "50.8 101.6 0"),
            placed("power:VCC", "#PWR01", "VCC", "50.8 97.79 0"),
            placed("power:GND", "#PWR02", "GND", "50.8 105.41 0"),
            wire((157.48, 101.6), (165.1, 101.6)),
            r#"(label "programming" (at 165.1 101.6 0) (effects (font (size 1.27 1.27))))"#
                .to_owned(),
        ],
    ));
    let terminals = terminals(&imported);
    let net = |part: &str, pin: &str| {
        let (_, (net, _)) = terminals
            .iter()
            .find(|((name, terminal), _)| name == part && terminal == pin)
            .unwrap_or_else(|| panic!("{part}.{pin} in {terminals:#?}"));
        net.as_str()
    };
    let (supply, ground) = (net("R1", "+"), net("R1", "-"));
    assert_ne!(supply, ground);
    let pins = |part: &str| {
        let names = imported.cells[0].symbol.pins.iter().map(|pin| &pin.name);
        names
            .map(|name| net(part, name).to_owned())
            .collect::<Vec<_>>()
    };
    for part in ["U1", "U2"] {
        let nets = pins(part);
        assert_eq!(nets[1..4], [supply, ground, ground], "{part}: {nets:?}");
        assert_ne!(nets[4], supply, "a passive pin joins nothing by its name");
        assert_eq!(nets[5], pins("U1")[5], "one VPP");
    }
    let labels = imported.document.net_labels.iter();
    let drawn = labels.map(|label| label.name.as_str()).collect::<Vec<_>>();
    assert_eq!(drawn, ["programming", "VCC"]);
    let grounds = imported.document.components.iter();
    let grounds = grounds.filter(|part| part.kind == ComponentType::Ground);
    assert_eq!(grounds.count(), 1);
    // Nothing on the sheet shows VPP, so the check says which pin brings it.
    let found = connectivity(&imported).diagnostics;
    let said = found.iter().map(|found| found.message.as_str());
    let said = said.collect::<Vec<_>>();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("Pin 'VPP' of U1 joins 'VPP' by itself. "),
        "{said:?}"
    );
}

/// Renaming a supply takes the pins that join it by themselves along.
#[test]
fn a_renamed_supply_keeps_the_pins_that_join_it_by_themselves() {
    use crate::schematic::component::Component;

    let mut part = Component::new(1, ComponentType::Resistor, Point::new(0, 0));
    part.set_pin_net("+", "VCC!");
    part.set_pin_net("-", "GND");
    part.rename_pin_net("vcc!", "VDD");
    assert_eq!(
        part.pin_nets().collect::<Vec<_>>(),
        [("+", "VDD"), ("-", "GND")]
    );
    assert_eq!(part.pin_net_declarations().collect::<Vec<_>>(), ["VDD!"]);
}

/// The hidden power pins of a unit on another sheet join the nets of their
/// names at the part, which another sheet carries.
#[test]
fn a_hidden_power_pin_of_a_unit_on_another_sheet_joins_its_net() {
    let library = format!(
        r#"(symbol "Test:TWO" (symbol "TWO_1_1" {}) (symbol "TWO_2_1" {} {}))"#,
        library_pin("-7.62 0 0", "IN", "1"),
        hidden_pin("power_in", "0 5.08 270", "VCC", "2"),
        hidden_pin("power_in", "0 -5.08 90", "GND", "3"),
    );
    let unit = |unit: u32| {
        placed("Test:TWO", "U1", "TWO", "101.6 101.6 0")
            .replace("(unit 1)", &format!("(unit {unit})"))
    };
    let top = schematic_with(
        &library,
        &[
            unit(1),
            placed("power:VCC", "#PWR01", "VCC", "50.8 97.79 0"),
            placed("Device:R", "R1", "1k", "50.8 101.6 0"),
            placed("power:GND", "#PWR02", "GND", "50.8 105.41 0"),
            sheet("rest", "rest.kicad_sch", (152.4, 45.72), (15.24, 10.16)),
        ],
    );
    let rest = schematic_with(&library, &[unit(2)]);
    let file = std::path::Path::new("top.kicad_sch");
    let design = KicadDesign::read(
        file,
        |_, name| Some(name.into()),
        |path| Some(if path == file { &top } else { &rest }.clone()),
    );
    let drawing = design.drawing(file, None).expect("the root sheet");
    let imported = import_foreign_schematic(&drawing, "imported", &Embedded);
    let terminals = terminals(&imported);
    let net = |part: &str, pin: &str| &terminals[&(part.to_owned(), pin.to_owned())].0;
    assert_eq!(net("U1", "VCC"), net("R1", "+"));
    assert_eq!(net("U1", "GND"), net("R1", "-"));
}

/// KiCad draws nothing at a hidden pin; the import keeps its terminal.
#[test]
fn a_hidden_pin_keeps_its_terminal_and_draws_no_lead() {
    let library = format!(
        r#"(symbol "Test:IC" (symbol "IC_0_1" (rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type none)))) (symbol "IC_1_1" {} {}))"#,
        library_pin("-7.62 0 0", "IN", "1"),
        library_pin("-2.54 -2.54 0", "NC", "2").replacen(
            "(length 2.54)",
            "(length 2.54) (hide yes)",
            1
        ),
    );
    let imported = import(&schematic_with(
        &library,
        &[placed("Test:IC", "U1", "IC", "101.6 101.6 0")],
    ));
    let pins = imported.cells[0].symbol.pins.iter();
    assert_eq!(
        pins.map(|pin| (pin.name.as_str(), pin.length))
            .collect::<Vec<_>>(),
        [("IN", 10), ("NC", 0)]
    );
}
