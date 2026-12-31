//! A printed schematic letters every name and value where the canvas does,
//! clear of the part's body for every turn and mirror, and draws the buses,
//! taps, net-label marks, connector flags and port arrows that say which nets
//! are joined (U-4).

use super::*;
use crate::sources::{SemanticComponent, SemanticSymbolSource, schematic_bounds};
use rspice_design::schematic::{
    bus::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation},
    bus_route,
    component_type::ComponentType,
    label_layout::TextEdge,
    label_position::LabelPosition,
    net_label::{Junction, NetLabel},
    port_overlay,
    rotation::Rotation,
    wire::{Wire, WireBridge},
};
use rspice_design::symbol::{PinNamePlacement, SymbolCurve, SymbolPin};
use rspice_design_model::{
    design_management::CrossSheetPortDirection,
    port::PortDirection,
    symbol_pin::{SymbolPinSide, SymbolPinStyle},
};
use std::collections::BTreeSet;

const UM: i64 = SCHEMATIC_UNIT_UM;

fn part(id: u64, kind: ComponentType, at: (i32, i32), name: &str, value: &str) -> Component {
    Component::new(id, kind, SchematicPoint::new(at.0, at.1)).with_name_value(name, value)
}

/// An authored cell symbol: a 60 x 40 box, its name two grid steps above
/// its top-left corner and its value two below its bottom-left one, where a
/// generated symbol puts them.
fn cell_symbol() -> SymbolDocument {
    SymbolDocument {
        pins: Vec::new(),
        body: vec![SymbolShape::Polyline {
            points: vec![
                SchematicPoint::new(-30, -20),
                SchematicPoint::new(30, -20),
                SchematicPoint::new(30, 20),
                SchematicPoint::new(-30, 20),
            ],
            closed: true,
            style: Default::default(),
        }],
        origin: SchematicPoint::origin(),
        name_anchor: SchematicPoint::new(-30, -40),
        value_anchor: SchematicPoint::new(-30, 40),
        ..SymbolDocument::default()
    }
}

/// A placed part letters the model it is bound to where its symbol shows
/// its model, as the canvas does, and none where the symbol hides it.
#[test]
fn a_placed_part_prints_its_model_where_its_symbol_shows_it() {
    use rspice_design::schematic::component::LibraryCellInstance;

    let printed = |model_anchor| {
        let mut symbol = cell_symbol();
        symbol.model_anchor = model_anchor;
        let mut binding = LibraryCellInstance::new("work", "amp", "symbol");
        binding.model_card = Some("nch_lvt".to_owned());
        let component =
            part(1, ComponentType::CellInstance, (0, 0), "X1", "amp").with_library_cell(binding);
        let mut printed = sheet(Vec::new());
        printed.components.push(SemanticComponent {
            symbol_source: Some(SemanticSymbolSource::Authored),
            stimulus: None,
            component,
            resolved_symbol: Some(symbol),
        });
        compile(&printed)
            .texts()
            .into_iter()
            .map(|(text, ..)| text.to_owned())
            .collect::<Vec<_>>()
    };
    let shown = printed(Some(SchematicPoint::new(40, 0)));
    assert!(shown.iter().any(|text| text == "nch_lvt"), "{shown:?}");
    let hidden = printed(None);
    assert!(!hidden.iter().any(|text| text == "nch_lvt"), "{hidden:?}");
}

/// A label on a placed part prints its parameter with the part's own value,
/// or the default where the part sets none; a hidden one prints nothing.
#[test]
fn a_placed_parts_labels_print_its_own_values() {
    use rspice_design::symbol::{SymbolTextAlign, SymbolTextRotation, SymbolTextSize};

    let label = |parameter: &str, default: &str, shown, y| SymbolShape::Label {
        anchor: SchematicPoint::new(-30, y),
        parameter: parameter.to_owned(),
        default: default.to_owned(),
        size: SymbolTextSize::Normal,
        align: SymbolTextAlign::Left,
        rotation: SymbolTextRotation::R0,
        shown,
    };
    let mut symbol = cell_symbol();
    symbol.body.extend([
        label("W", "1u", true, 50),
        label("L", "180n", true, 60),
        label("M", "1", false, 70),
    ]);
    let mut component = part(1, ComponentType::CellInstance, (0, 0), "X1", "amp");
    component.params = "w=2u".to_owned();
    let mut printed = sheet(Vec::new());
    printed.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component,
        resolved_symbol: Some(symbol),
    });

    let compiled = compile(&printed);
    let texts = compiled
        .texts()
        .into_iter()
        .map(|(text, ..)| text)
        .collect::<Vec<_>>();
    assert!(texts.contains(&"W=2u"), "{texts:?}");
    assert!(texts.contains(&"L=180n"), "{texts:?}");
    assert!(
        !texts.iter().any(|text| text.starts_with("M=")),
        "{texts:?}"
    );
}

/// A name and value moved off their automatic places print where they were
/// left, at the anchor the canvas letters them at, however the part is
/// turned. The page and the SVG export publish this one scene.
#[test]
fn a_moved_name_and_value_print_where_they_were_left() {
    use rspice_design::schematic::label_layout::{
        INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, instance_text_placement, text_baselines,
    };
    use rspice_design::schematic::label_position::InstanceText;

    let mut resistor =
        part(1, ComponentType::Resistor, (40, 40), "R1", "1k").with_rotation(Rotation::R90);
    resistor.name_label_pos = LabelPosition::Placed {
        offset: SchematicPoint::new(-50, 30),
        horizontal: TextEdge::End,
        vertical: TextEdge::Center,
        upward: false,
        size_percent: 100,
    };
    resistor.value_label_pos = LabelPosition::Placed {
        offset: SchematicPoint::new(60, -40),
        horizontal: TextEdge::Center,
        vertical: TextEdge::End,
        upward: false,
        size_percent: 100,
    };
    for (text, world) in [
        (InstanceText::Name, (-10.0, 70.0)),
        (InstanceText::Value, (100.0, 0.0)),
    ] {
        let anchor = instance_text_placement(&resistor, None, text).anchor;
        assert_eq!(
            (anchor.x, anchor.y),
            world,
            "the canvas letters {text:?} there"
        );
    }
    let printed = compile(&sheet(vec![resistor]));
    let baseline = |y: f32, edge, size| text_baselines(y, edge, size, 1).next().unwrap();

    let (x, y) = printed.at(
        -10.0,
        f64::from(baseline(70.0, TextEdge::Center, INSTANCE_NAME_WORLD)),
    );
    let (name_x, name_y, name_anchor, _) = printed.text("R1");
    assert_eq!((name_x, name_y, name_anchor), (x, y, TextAnchor::End));
    let (x, y) = printed.at(
        100.0,
        f64::from(baseline(0.0, TextEdge::End, INSTANCE_VALUE_WORLD)),
    );
    let (value_x, value_y, value_anchor, _) = printed.text("1k");
    assert_eq!((value_x, value_y, value_anchor), (x, y, TextAnchor::Middle));
}

/// A print letters what the canvas's label setting shows on every part
/// that inherits it: names and values, values alone, or nothing at all, on
/// a catalog part and an authored cell alike.
#[test]
fn a_print_letters_the_labels_the_canvas_shows() {
    use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
    use rspice_design::symbol::{SymbolTextAlign, SymbolTextRotation, SymbolTextSize};

    let mut symbol = cell_symbol();
    symbol.body.push(SymbolShape::Label {
        anchor: SchematicPoint::new(-30, 50),
        parameter: "W".to_owned(),
        default: "1u".to_owned(),
        size: SymbolTextSize::Normal,
        align: SymbolTextAlign::Left,
        rotation: SymbolTextRotation::R0,
        shown: true,
    });
    let printed = |labels| {
        let mut printed = sheet(Vec::new());
        printed.parameter_labels = labels;
        printed.components.push(SemanticComponent {
            symbol_source: Some(SemanticSymbolSource::Authored),
            stimulus: None,
            component: part(1, ComponentType::CellInstance, (0, 0), "X1", "amp"),
            resolved_symbol: Some(symbol.clone()),
        });
        printed.components.push(SemanticComponent {
            symbol_source: None,
            stimulus: None,
            component: part(2, ComponentType::Resistor, (200, 0), "R1", "1k"),
            resolved_symbol: None,
        });
        compile(&printed)
            .texts()
            .into_iter()
            .map(|(text, ..)| text.to_owned())
            .collect::<Vec<_>>()
    };
    let has = |texts: &[String], text: &str| texts.iter().any(|printed| printed == text);
    let all = printed(SchematicParameterLabelVisibility::NamesAndValues);
    for text in ["X1", "amp", "W=1u", "R1", "1k"] {
        assert!(has(&all, text), "{text} missing from {all:?}");
    }
    let values = printed(SchematicParameterLabelVisibility::ValuesOnly);
    for text in ["amp", "W=1u", "1k"] {
        assert!(has(&values, text), "{text} missing from {values:?}");
    }
    for text in ["X1", "R1"] {
        assert!(!has(&values, text), "{text} printed in {values:?}");
    }
    let none = printed(SchematicParameterLabelVisibility::Hidden);
    for text in ["X1", "amp", "W=1u", "R1", "1k"] {
        assert!(!has(&none, text), "{text} printed in {none:?}");
    }
}

/// The symbol's own lettering hangs off its anchor as the canvas hangs it:
/// centred across its reading, and hung below its anchor once a quarter turn
/// carries a run that read across to read down.
#[test]
fn a_placed_symbols_lettering_hangs_off_its_anchor_as_the_canvas_hangs_it() {
    use rspice_design::schematic::label_layout::text_baselines;
    use rspice_design::symbol::{SymbolTextAlign, SymbolTextRotation, SymbolTextSize};

    let mut symbol = cell_symbol();
    symbol.body.extend([
        SymbolShape::Text {
            anchor: SchematicPoint::new(10, 0),
            text: "AMP".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation: SymbolTextRotation::R0,
        },
        SymbolShape::Label {
            anchor: SchematicPoint::new(-30, 50),
            parameter: "W".to_owned(),
            default: "1u".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation: SymbolTextRotation::R0,
            shown: true,
        },
    ]);
    let printed = |component: Component| {
        let mut printed = sheet(Vec::new());
        printed.components.push(SemanticComponent {
            symbol_source: Some(SemanticSymbolSource::Authored),
            stimulus: None,
            component,
            resolved_symbol: Some(symbol.clone()),
        });
        compile(&printed)
    };
    let baseline = |y: f32, edge| text_baselines(y, edge, 9.0, 1).next().unwrap();
    let size = 9 * UM as u64;

    let upright = printed(part(1, ComponentType::CellInstance, (0, 0), "X1", "amp"));
    let (x, y) = upright.at(10.0, f64::from(baseline(0.0, TextEdge::Center)));
    assert_eq!(upright.text("AMP"), (x, y, TextAnchor::Start, size));
    let (x, y) = upright.at(-30.0, f64::from(baseline(50.0, TextEdge::Center)));
    assert_eq!(upright.text("W=1u"), (x, y, TextAnchor::Start, size));

    // A quarter turn carries the run to read down from (0, 10): the canvas
    // hangs it below its anchor, centred on it.
    let turned = printed(
        part(2, ComponentType::CellInstance, (200, 0), "X2", "amp").with_rotation(Rotation::R90),
    );
    let (x, y) = turned.at(200.0, f64::from(baseline(10.0, TextEdge::Start)));
    assert_eq!(turned.text("AMP"), (x, y, TextAnchor::Middle, size));
}

/// A placed symbol's label is lettered in the ink of the part's value, as
/// the canvas letters it: it letters the part's value of a parameter.
#[test]
fn a_placed_symbols_label_prints_in_its_values_ink() {
    use rspice_design::symbol::{SymbolTextAlign, SymbolTextRotation, SymbolTextSize};

    let mut symbol = cell_symbol();
    symbol.body.push(SymbolShape::Label {
        anchor: SchematicPoint::new(-30, 50),
        parameter: "W".to_owned(),
        default: "1u".to_owned(),
        size: SymbolTextSize::Normal,
        align: SymbolTextAlign::Left,
        rotation: SymbolTextRotation::R0,
        shown: true,
    });
    let mut printed = sheet(Vec::new());
    printed.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(1, ComponentType::CellInstance, (0, 0), "X1", "amp"),
        resolved_symbol: Some(symbol),
    });
    let compiled = compile(&printed);
    let ink = |wanted: &str| {
        compiled
            .primitives
            .iter()
            .find_map(|primitive| match primitive {
                ScenePrimitive::Text { text, color, .. } if text == wanted => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{wanted} prints"))
    };
    assert_eq!(
        ink("W=1u"),
        ink("amp"),
        "a label is lettered as the value is"
    );
}

/// A part that hides its value hides its labels too, on paper as on the
/// canvas: they letter its values.
#[test]
fn a_part_that_hides_its_value_prints_no_labels() {
    use rspice_design::schematic::component_display::ComponentDisplayMode;
    use rspice_design::symbol::{SymbolTextAlign, SymbolTextRotation, SymbolTextSize};

    let mut symbol = cell_symbol();
    symbol.body.push(SymbolShape::Label {
        anchor: SchematicPoint::new(-30, 50),
        parameter: "W".to_owned(),
        default: "1u".to_owned(),
        size: SymbolTextSize::Normal,
        align: SymbolTextAlign::Left,
        rotation: SymbolTextRotation::R0,
        shown: true,
    });
    for (mode, lettered) in [
        (ComponentDisplayMode::Inherit, true),
        (ComponentDisplayMode::ValueOnly, true),
        (ComponentDisplayMode::NameOnly, false),
        (ComponentDisplayMode::Hidden, false),
    ] {
        let mut component = part(1, ComponentType::CellInstance, (0, 0), "X1", "amp");
        component.display_mode = mode;
        let mut printed = sheet(Vec::new());
        printed.components.push(SemanticComponent {
            symbol_source: Some(SemanticSymbolSource::Authored),
            stimulus: None,
            component,
            resolved_symbol: Some(symbol.clone()),
        });
        let compiled = compile(&printed);
        let texts = compiled
            .texts()
            .into_iter()
            .map(|(text, ..)| text)
            .collect::<Vec<_>>();
        assert_eq!(texts.contains(&"W=1u"), lettered, "{mode:?}: {texts:?}");
    }
}

fn semantic(component: Component) -> SemanticComponent {
    let resolved_symbol = (component.kind == ComponentType::CellInstance).then(cell_symbol);
    SemanticComponent {
        symbol_source: resolved_symbol
            .as_ref()
            .map(|_| SemanticSymbolSource::Authored),
        component,
        resolved_symbol,
        stimulus: None,
    }
}

pub(super) fn sheet(components: Vec<Component>) -> SemanticSchematic {
    SemanticSchematic {
        view_path: "test-schematic".to_owned(),
        drawing_sheet: None,
        drawing_sheet_title_values: BTreeMap::new(),
        drawing_sheet_owner_logo: None,
        off_sheet_references: Default::default(),
        grid_pitch_units: 10,
        components: components.into_iter().map(semantic).collect(),
        wires: Vec::new(),
        buses: Vec::new(),
        bus_taps: Vec::new(),
        junctions: Vec::new(),
        net_labels: Vec::new(),
        design_notes: Vec::new(),
        documentation_shapes: Vec::new(),
        open_terminals: Vec::new(),
        no_connect_terminals: Vec::new(),
        solved_values: None,
        parameter_labels: Default::default(),
    }
}

/// The review sheet: turned and mirrored parts, a bus with two taps, a net
/// label, two off-sheet connectors and two ports.
pub(super) fn review_sheet() -> SemanticSchematic {
    let mut components = vec![
        part(1, ComponentType::Resistor, (0, 0), "R1", "10k"),
        part(2, ComponentType::Resistor, (80, 0), "R2", "4.7k")
            .with_rotation(Rotation::R90)
            .with_mirror_h(true),
        part(3, ComponentType::Nmos, (160, 0), "M1", "nch"),
        part(4, ComponentType::Pmos, (260, 0), "M2", "pch")
            .with_rotation(Rotation::R90)
            .with_mirror_v(true),
        part(5, ComponentType::NpnBjt, (360, 0), "Q1", "bc547")
            .with_rotation(Rotation::R270)
            .with_mirror_h(true),
        part(6, ComponentType::CellInstance, (480, 0), "X1", "amp").with_rotation(Rotation::R180),
        part(7, ComponentType::Port, (0, 120), "P1", "IN"),
        part(8, ComponentType::Port, (480, 120), "P2", "OUT").with_rotation(Rotation::R180),
        part(9, ComponentType::VoltageSource, (40, 200), "V1", "5"),
    ];
    components[6].params = "dir=in".to_owned();
    components[7].params = "dir=out".to_owned();
    let mut sheet = sheet(components);
    let bus = Bus::segment(
        20,
        SchematicPoint::new(120, 160),
        SchematicPoint::new(400, 160),
        Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
    )
    .unwrap();
    let tap = |id, x, bit: &str| {
        BusTap::new(
            id,
            &bus,
            SchematicPoint::new(x, 160),
            SchematicPoint::new(x + 20, 200),
            BusSlice::parse(bit).unwrap(),
            BusTapOrientation::Automatic,
        )
        .unwrap()
    };
    sheet.bus_taps = vec![tap(21, 180, "DATA[3]"), tap(22, 280, "DATA[4]")];
    sheet.buses = vec![bus];
    sheet.wires = vec![
        Wire::segment(30, SchematicPoint::new(20, 0), SchematicPoint::new(60, 0)),
        Wire::segment(31, SchematicPoint::new(40, 0), SchematicPoint::new(40, 60)),
    ];
    sheet.junctions = vec![Junction::new(32, SchematicPoint::new(40, 0))];
    sheet.net_labels = vec![
        NetLabel::new(40, SchematicPoint::new(40, 60), "VOUT"),
        NetLabel::off_sheet(
            41,
            SchematicPoint::new(200, 240),
            "CLK",
            CrossSheetPortDirection::Output,
        ),
        NetLabel::off_sheet(
            42,
            SchematicPoint::new(320, 240),
            "RST",
            CrossSheetPortDirection::Input,
        ),
    ];
    sheet
}

pub(super) struct Compiled {
    pub(super) primitives: Vec<ScenePrimitive>,
    minimum: SemanticPoint,
}

impl Compiled {
    /// A world point in this scene's micrometres.
    pub(super) fn at(&self, x_wu: f64, y_wu: f64) -> (i64, i64) {
        (
            (x_wu * UM as f64).round() as i64 - self.minimum.x_um,
            (y_wu * UM as f64).round() as i64 - self.minimum.y_um,
        )
    }

    pub(super) fn texts(&self) -> Vec<(&str, i64, i64, TextAnchor, u64)> {
        self.primitives
            .iter()
            .filter_map(|primitive| match primitive {
                ScenePrimitive::Text {
                    origin,
                    text,
                    anchor,
                    size,
                    ..
                } => Some((
                    text.as_str(),
                    origin.x.micrometres() as i64,
                    origin.y.micrometres() as i64,
                    *anchor,
                    size.micrometres(),
                )),
                _ => None,
            })
            .collect()
    }

    fn text(&self, wanted: &str) -> (i64, i64, TextAnchor, u64) {
        let found = self
            .texts()
            .into_iter()
            .filter(|(text, ..)| *text == wanted)
            .map(|(_, x, y, anchor, size)| (x, y, anchor, size))
            .collect::<Vec<_>>();
        assert_eq!(
            found.len(),
            1,
            "one run reads {wanted:?}: {:?}",
            self.texts()
        );
        found[0]
    }
}

pub(super) fn compile(semantic: &SemanticSchematic) -> Compiled {
    let bounds = schematic_bounds(semantic).unwrap();
    let mapping = PrintMappingTable::try_new(Vec::new()).unwrap();
    let mut compiler = SemanticSceneCompiler::new(
        bounds,
        bounds.content_extent().unwrap(),
        &mapping,
        SchematicHardcopySetup::default(),
    );
    compiler.schematic(semantic).unwrap();
    Compiled {
        primitives: compiler.primitives,
        minimum: bounds.minimum,
    }
}

/// A box as `(left, top, right, bottom)`, in scene micrometres.
type Box2 = (i64, i64, i64, i64);

fn union(boxes: impl IntoIterator<Item = Box2>) -> Option<Box2> {
    boxes
        .into_iter()
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

fn point_box(point: ScenePoint, reach: i64) -> Box2 {
    let (x, y) = (point.x.micrometres() as i64, point.y.micrometres() as i64);
    (x - reach, y - reach, x + reach, y + reach)
}

/// What the page draws of a part: every stroke and dot, not its text.
fn drawn_box(primitives: &[ScenePrimitive]) -> Box2 {
    union(primitives.iter().flat_map(|primitive| match primitive {
        ScenePrimitive::Polyline { points, .. } => {
            points.iter().map(|point| point_box(*point, 0)).collect()
        }
        ScenePrimitive::Line { from, to, .. } => vec![point_box(*from, 0), point_box(*to, 0)],
        ScenePrimitive::Circle { center, radius, .. } => {
            vec![point_box(*center, radius.micrometres() as i64)]
        }
        _ => Vec::new(),
    }))
    .expect("the part draws something")
}

/// The box a printed run takes: Plex's ascent above its baseline and its
/// descent below, and the shared layout's estimated advance across.
fn text_box(x: i64, baseline: i64, anchor: TextAnchor, size: u64, text: &str) -> Box2 {
    let size = size as f64;
    let width = (text.chars().count() as f64 * size * 0.62).round() as i64;
    let left = match anchor {
        TextAnchor::Start => x,
        TextAnchor::Middle => x - width / 2,
        TextAnchor::End => x - width,
    };
    (
        left,
        baseline - (size * 1.025).round() as i64,
        left + width,
        baseline + (size * 0.275).round() as i64,
    )
}

fn overlap(a: Box2, b: Box2) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

#[test]
fn a_printed_name_and_value_stand_clear_of_the_body_for_every_turn_and_mirror() {
    for kind in [
        ComponentType::Resistor,
        ComponentType::Nmos,
        ComponentType::CellInstance,
    ] {
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            for (mirror_h, mirror_v) in [(false, false), (true, false), (false, true)] {
                let component = part(1, kind, (0, 0), "N1", "V1")
                    .with_rotation(rotation)
                    .with_mirror_h(mirror_h)
                    .with_mirror_v(mirror_v);
                let compiled = compile(&sheet(vec![component]));
                let body = drawn_box(&compiled.primitives);
                let texts = compiled.texts();
                let context = format!("{kind:?} {rotation:?} mirror ({mirror_h}, {mirror_v})");
                assert_eq!(
                    texts.iter().map(|text| text.0).collect::<Vec<_>>(),
                    ["N1", "V1"],
                    "{context}: the name and the value, once each"
                );
                for (text, x, y, anchor, size) in texts {
                    let label = text_box(x, y, anchor, size, text);
                    assert!(
                        !overlap(label, body),
                        "{context}: {text:?} at {label:?} overlaps the body at {body:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_printed_label_hangs_off_the_canvas_anchor_in_the_canvas_type() {
    let compiled = compile(&review_sheet());

    // Upright resistor: name centred 4 wu above the body, value 4 wu below.
    // A 10-wu name's baseline is 13 wu (one line box) up from its bottom
    // edge plus 10.25 (Plex's ascent) down; a 9-wu value's is 9.225 below
    // its top edge.
    let (x, y) = compiled.at(0.0, -14.0 - 13.0 + 10.25);
    assert_eq!(compiled.text("R1"), (x, y, TextAnchor::Middle, 2_500));
    let (x, y) = compiled.at(0.0, 14.0 + 9.225);
    assert_eq!(compiled.text("10k"), (x, y, TextAnchor::Middle, 2_250));

    // Turned a quarter: the name ends 4 wu left of the body, the value starts
    // 4 wu right of it, both centred on the part.
    let (x, y) = compiled.at(80.0 - 14.0, -6.5 + 10.25);
    assert_eq!(compiled.text("R2"), (x, y, TextAnchor::End, 2_500));
    let (x, y) = compiled.at(80.0 + 14.0, -5.85 + 9.225);
    assert_eq!(compiled.text("4.7k"), (x, y, TextAnchor::Start, 2_250));

    // A MOSFET: name and value to the right, past the 40 x 80 body, the
    // value standing 4 wu above the middle, on the drain's side, so the bulk
    // lead and the tie it turns toward the source run clear of it. Its
    // baseline is one 9-wu line box (11.7 wu) up from its bottom edge plus
    // 9.225; the name's line box (13 wu) stands on the value's.
    let (x, y) = compiled.at(160.0 + 24.0, -4.0 - 11.7 - 13.0 + 10.25);
    assert_eq!(compiled.text("M1"), (x, y, TextAnchor::Start, 2_500));
    let (x, y) = compiled.at(160.0 + 24.0, -4.0 - 11.7 + 9.225);
    assert_eq!(compiled.text("nch"), (x, y, TextAnchor::Start, 2_250));

    // The cell turned a half: its symbol's name anchor (-30, -40) lands at
    // (30, 40) and the run, which grew rightward, now ends there.
    let (x, y) = compiled.at(480.0 + 30.0, 40.0 - 6.5 + 10.25);
    assert_eq!(compiled.text("X1"), (x, y, TextAnchor::End, 2_500));
}

/// Every polyline drawn at `width`, as world-unit points relative to the
/// scene.
/// A placed part's pins print their names where the canvas letters them: one
/// its drawing lettered on its side turned, about its own anchor.
#[test]
fn a_placed_symbol_prints_its_pin_names_as_the_canvas_letters_them() {
    let mut symbol = cell_symbol();
    let mut on_its_side =
        SymbolPin::new("REF", PortDirection::In, Some(SchematicPoint::new(0, -20)));
    on_its_side.name_at = Some(PinNamePlacement {
        offset: SchematicPoint::new(0, 5),
        reach: SchematicPoint::new(0, 1),
        upward: true,
    });
    symbol.pin_name_size = Some(15);
    symbol.pins = vec![
        on_its_side,
        SymbolPin::new(
            "HIDDEN",
            PortDirection::In,
            Some(SchematicPoint::new(30, 0)),
        )
        .with_name_hidden(true),
    ];
    let mut carried = sheet(Vec::new());
    carried.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(2, ComponentType::CellInstance, (40, 40), "", ""),
        resolved_symbol: Some(symbol),
    });
    let compiled = compile(&carried);
    let names = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Text {
                origin,
                text,
                anchor,
                rotation,
                ..
            } if text == "REF" || text == "HIDDEN" => Some((
                text.as_str(),
                origin.y.micrometres() as i64,
                *anchor,
                *rotation,
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [(
            "REF",
            compiled.at(40.0, 25.0).1,
            TextAnchor::End,
            SceneTextRotation::CounterClockwise90,
        )]
    );
}

/// A placed part's pins print their leads and the marks their styles put
/// where each lead meets the body; a bare connection point prints neither.
#[test]
fn a_placed_symbol_prints_each_pins_lead_and_the_mark_of_its_style() {
    let mut symbol = cell_symbol();
    let pin = |name: &str, y: i32, style| {
        SymbolPin::new(
            name,
            PortDirection::InOut,
            Some(SchematicPoint::new(-50, y)),
        )
        .with_side(SymbolPinSide::Left)
        .with_style(style)
        .with_length(20)
    };
    symbol.pins = vec![
        pin("A", -10, SymbolPinStyle::Plain),
        pin("B", 0, SymbolPinStyle::Inverted),
        pin("C", 10, SymbolPinStyle::Clock),
        SymbolPin::new("D", PortDirection::InOut, Some(SchematicPoint::new(30, 0)))
            .with_side(SymbolPinSide::Right)
            .with_length(0),
    ];
    let mut carried = sheet(Vec::new());
    carried.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(2, ComponentType::CellInstance, (40, 40), "", ""),
        resolved_symbol: Some(symbol),
    });
    let compiled = compile(&carried);
    let um = |point: &ScenePoint| (point.x.micrometres() as i64, point.y.micrometres() as i64);
    let lines = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Line { from, to, .. } => Some((um(from), um(to))),
            _ => None,
        })
        .collect::<Vec<_>>();
    for lead in [
        (compiled.at(-10.0, 30.0), compiled.at(10.0, 30.0)),
        (compiled.at(-10.0, 40.0), compiled.at(4.0, 40.0)),
        (compiled.at(-10.0, 50.0), compiled.at(10.0, 50.0)),
    ] {
        assert!(lines.contains(&lead), "{lead:?} is not among {lines:?}");
    }
    let bare = compiled.at(70.0, 40.0);
    assert!(
        !lines.iter().any(|(from, to)| *from == bare || *to == bare),
        "a bare connection point prints no lead"
    );
    let bubbles = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Circle { center, radius, .. }
                if radius.micrometres() == 3 * UM as u64 =>
            {
                Some(um(center))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(bubbles, [compiled.at(7.0, 40.0)]);
    let wedges = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Polyline {
                points,
                closed: false,
                ..
            } => Some(points.iter().map(um).collect::<Vec<_>>()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        wedges,
        [vec![
            compiled.at(10.0, 53.0),
            compiled.at(14.0, 50.0),
            compiled.at(10.0, 47.0),
        ]]
    );
}

/// A placed part's pins print the marks the canvas draws on them: the hollow
/// square on a pin nothing meets and on no other, no signal-flow arrow on
/// any lead whatever its direction, and no ring on every terminal.
#[test]
fn a_placed_part_prints_the_pin_marks_the_canvas_draws() {
    let mut symbol = cell_symbol();
    symbol.pins = vec![
        SymbolPin::new("IN", PortDirection::In, Some(SchematicPoint::new(-50, 0)))
            .with_side(SymbolPinSide::Left),
        SymbolPin::new("OUT", PortDirection::Out, Some(SchematicPoint::new(50, 0)))
            .with_side(SymbolPinSide::Right),
        SymbolPin::new(
            "BIAS",
            PortDirection::InOut,
            Some(SchematicPoint::new(0, 40)),
        )
        .with_side(SymbolPinSide::Bottom),
    ];
    let mut printed = sheet(Vec::new());
    printed.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(2, ComponentType::CellInstance, (40, 40), "", ""),
        resolved_symbol: Some(symbol),
    });
    printed.open_terminals = vec![SchematicPoint::new(90, 40)];
    let compiled = compile(&printed);
    let um = |point: &ScenePoint| (point.x.micrometres() as i64, point.y.micrometres() as i64);
    let closed = |filled: bool| {
        compiled
            .primitives
            .iter()
            .filter_map(|primitive| match primitive {
                ScenePrimitive::Polyline {
                    points,
                    closed: true,
                    fill,
                    ..
                } if fill.is_some() == filled => Some(points.iter().map(um).collect::<Vec<_>>()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        closed(true),
        Vec::<Vec<(i64, i64)>>::new(),
        "no lead carries an arrow"
    );
    let squares = closed(false)
        .into_iter()
        .filter(|points| points.len() == 4 && points[0].1 == points[1].1)
        .filter(|points| points[1].0 - points[0].0 == 3 * UM)
        .collect::<Vec<_>>();
    assert_eq!(
        squares,
        [vec![
            compiled.at(88.5, 38.5),
            compiled.at(91.5, 38.5),
            compiled.at(91.5, 41.5),
            compiled.at(88.5, 41.5),
        ]],
        "only the pin nothing meets is marked"
    );
    assert!(
        !compiled.primitives.iter().any(|primitive| matches!(
            primitive,
            ScenePrimitive::Circle {
                stroke: Some(stroke),
                ..
            } if stroke.color == SemanticColor::Accent
        )),
        "no ring stands on every terminal"
    );
}

/// A pin marked no-connect prints the canvas's cross at its end: two
/// strokes at a wire's weight in the wire's ink, crossing on the pin.
#[test]
fn a_no_connect_pin_prints_a_cross_at_its_end() {
    let mut printed = sheet(vec![part(1, ComponentType::Resistor, (40, 40), "R1", "1k")]);
    printed.no_connect_terminals = vec![SchematicPoint::new(60, 40)];
    let compiled = compile(&printed);
    let um = |point: &ScenePoint| (point.x.micrometres() as i64, point.y.micrometres() as i64);
    let half = f64::from(rspice_design::schematic::drawing_metrics::NO_CONNECT_HALF_WORLD);
    // A wire's 1.1 wu is 275 um; the resistor's own strokes are a symbol's.
    let crossing = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Line { from, to, stroke } if stroke.width.micrometres() == 275 => {
                Some((um(from), um(to)))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        crossing,
        [
            (
                compiled.at(60.0 - half, 40.0 - half),
                compiled.at(60.0 + half, 40.0 + half)
            ),
            (
                compiled.at(60.0 - half, 40.0 + half),
                compiled.at(60.0 + half, 40.0 - half)
            ),
        ],
        "two wire-weight strokes cross on the pin's end"
    );
}

/// A symbol that keeps its name or its value off its instances prints a
/// placed part without it, as the canvas draws the part.
#[test]
fn a_symbol_that_keeps_its_name_or_value_off_its_parts_prints_without_them() {
    for (name_hidden, value_hidden) in [(false, false), (true, false), (false, true)] {
        let mut symbol = cell_symbol();
        symbol.name_hidden = name_hidden;
        symbol.value_hidden = value_hidden;
        let mut printed = sheet(Vec::new());
        printed.components.push(SemanticComponent {
            symbol_source: Some(SemanticSymbolSource::Authored),
            stimulus: None,
            component: part(1, ComponentType::CellInstance, (0, 0), "X1", "amp"),
            resolved_symbol: Some(symbol),
        });
        let compiled = compile(&printed);
        let texts = compiled
            .texts()
            .into_iter()
            .map(|(text, ..)| text)
            .collect::<Vec<_>>();
        assert_eq!(texts.contains(&"X1"), !name_hidden, "{texts:?}");
        assert_eq!(texts.contains(&"amp"), !value_hidden, "{texts:?}");
    }
}

/// A layer the print mapping leaves out keeps its dots and fills in its own
/// ink, as it keeps its lines: a dot is all fill, and would not print at all.
#[test]
fn a_layer_the_print_mapping_leaves_out_keeps_its_dots_and_fills() {
    use rspice_design::symbol::{SymbolFill, SymbolStyle};

    let mut symbol = cell_symbol();
    if let SymbolShape::Polyline { style, .. } = &mut symbol.body[0] {
        *style = SymbolStyle {
            fill: SymbolFill::Solid,
            ..SymbolStyle::default()
        };
    }
    symbol.body.push(SymbolShape::Dot {
        center: SchematicPoint::new(0, 0),
        radius: 2,
    });
    let mut printed = sheet(Vec::new());
    printed.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(1, ComponentType::CellInstance, (0, 0), "X1", "amp"),
        resolved_symbol: Some(symbol),
    });
    // The page's mapping is empty.
    let compiled = compile(&printed);
    let body_fill = compiled
        .primitives
        .iter()
        .find_map(|primitive| match primitive {
            ScenePrimitive::Polyline {
                closed: true, fill, ..
            } => Some(*fill),
            _ => None,
        });
    assert!(
        matches!(body_fill, Some(Some(SceneFill::Solid { .. }))),
        "the filled body prints filled: {body_fill:?}"
    );
    let dot_fill = compiled
        .primitives
        .iter()
        .find_map(|primitive| match primitive {
            ScenePrimitive::Circle {
                stroke: None, fill, ..
            } => Some(*fill),
            _ => None,
        });
    assert!(
        matches!(dot_fill, Some(Some(SceneFill::Solid { .. }))),
        "the dot prints: {dot_fill:?}"
    );
}

/// A symbol's arrowhead prints the size and the way the canvas draws it,
/// turned with its part, and the page makes room for the whole of it.
#[test]
fn a_placed_symbols_arrow_prints_as_the_canvas_draws_it() {
    let mut symbol = cell_symbol();
    // Its back corners stand clear of everything else the part draws.
    symbol.body.push(SymbolShape::Arrow {
        tip: SchematicPoint::new(-60, 0),
        rotation_quarters: 0,
    });
    let printed = |component: Component| {
        let mut printed = sheet(Vec::new());
        printed.components.push(SemanticComponent {
            symbol_source: Some(SemanticSymbolSource::Authored),
            stimulus: None,
            component,
            resolved_symbol: Some(symbol.clone()),
        });
        compile(&printed)
    };
    let arrow = |compiled: &Compiled| {
        let um = |point: &ScenePoint| (point.x.micrometres() as i64, point.y.micrometres() as i64);
        compiled
            .primitives
            .iter()
            .find_map(|primitive| match primitive {
                ScenePrimitive::Polyline {
                    points,
                    closed: true,
                    fill: Some(_),
                    ..
                } if points.len() == 3 => Some(points.iter().map(um).collect::<Vec<_>>()),
                _ => None,
            })
            .expect("the arrow prints")
    };

    let upright = printed(part(1, ComponentType::CellInstance, (0, 0), "X1", "amp"));
    assert_eq!(
        arrow(&upright),
        [
            upright.at(-60.0, 0.0),
            upright.at(-72.0, 6.0),
            upright.at(-72.0, -6.0)
        ]
    );
    // A quarter turn points it up the sheet from (0, -60).
    let turned = printed(
        part(2, ComponentType::CellInstance, (200, 0), "X2", "amp").with_rotation(Rotation::R90),
    );
    assert_eq!(
        arrow(&turned),
        [
            turned.at(200.0, -60.0),
            turned.at(194.0, -72.0),
            turned.at(206.0, -72.0)
        ]
    );
}

/// A placed part prints held by its symbol's origin, as the canvas draws it
/// and as its wires reach it: a symbol whose origin was moved prints its
/// body, its curves and its pins where the canvas does.
#[test]
fn a_placed_part_prints_held_by_its_symbols_origin() {
    let mut symbol = cell_symbol();
    symbol.origin = SchematicPoint::new(10, -20);
    symbol.pins = vec![
        SymbolPin::new("A", PortDirection::InOut, Some(SchematicPoint::new(-50, 0)))
            .with_side(SymbolPinSide::Left)
            .with_length(20),
    ];
    symbol.body.push(SymbolShape::Arc {
        center: SchematicPoint::new(0, 0),
        radius: 10,
        start_degrees: 0,
        sweep_degrees: 180,
        style: Default::default(),
    });
    let mut carried = sheet(Vec::new());
    carried.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(2, ComponentType::CellInstance, (40, 40), "", ""),
        resolved_symbol: Some(symbol),
    });
    // The wire ends on the terminal the canvas and the netlist put the pin
    // at: the part's position, plus the pin, less the origin.
    carried.wires = vec![Wire::segment(
        9,
        SchematicPoint::new(-60, 60),
        SchematicPoint::new(-20, 60),
    )];
    let compiled = compile(&carried);
    let um = |point: &ScenePoint| (point.x.micrometres() as i64, point.y.micrometres() as i64);

    let body = compiled
        .primitives
        .iter()
        .find_map(|primitive| match primitive {
            ScenePrimitive::Polyline {
                points,
                closed: true,
                ..
            } => Some(points.iter().map(um).collect::<Vec<_>>()),
            _ => None,
        })
        .expect("the body prints");
    assert_eq!(
        body[0],
        compiled.at(0.0, 40.0),
        "the body's top-left corner"
    );
    let arc = compiled
        .primitives
        .iter()
        .find_map(|primitive| match primitive {
            ScenePrimitive::Ellipse { center, .. } => Some(um(center)),
            _ => None,
        })
        .expect("the arc prints");
    assert_eq!(arc, compiled.at(30.0, 60.0), "the arc's centre");
    let lead = compiled
        .primitives
        .iter()
        .find_map(|primitive| match primitive {
            ScenePrimitive::Line { from, to, .. } => Some((um(from), um(to))),
            _ => None,
        })
        .expect("the pin's lead prints");
    assert_eq!(
        lead,
        (compiled.at(-20.0, 60.0), compiled.at(0.0, 60.0)),
        "the lead's tip stands where the wire ends"
    );
}

fn line_widths(compiled: &Compiled) -> BTreeSet<u64> {
    compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Line { stroke, .. }
            | ScenePrimitive::Polyline { stroke, .. }
            | ScenePrimitive::Ellipse { stroke, .. } => Some(stroke.width.micrometres()),
            _ => None,
        })
        .collect()
}

/// A part that carries its source's symbol prints with the pen a native part
/// does, and its curve prints as a curve, unrounded.
#[test]
fn a_printed_source_symbol_keeps_the_native_pen_and_prints_true_curves() {
    let native = compile(&sheet(vec![part(
        1,
        ComponentType::Resistor,
        (40, 40),
        "R1",
        "1k",
    )]));
    let mut symbol = cell_symbol();
    symbol.body.push(SymbolShape::curve(SymbolCurve {
        center: [2.5, -7.5],
        radii: [10.0, 6.25],
        start_degrees: 30.0,
        sweep_degrees: 200.0,
    }));
    let mut carried = sheet(Vec::new());
    carried.components.push(SemanticComponent {
        symbol_source: Some(SemanticSymbolSource::Authored),
        stimulus: None,
        component: part(2, ComponentType::Resistor, (40, 40), "R1", "1k"),
        resolved_symbol: Some(symbol),
    });
    let carried = compile(&carried);
    assert_eq!(line_widths(&carried), line_widths(&native));
    let ellipses = carried
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Ellipse {
                center,
                radius_x,
                radius_y,
                start_millidegrees,
                sweep_millidegrees,
                ..
            } => Some((
                (center.x.micrometres() as i64, center.y.micrometres() as i64),
                radius_x.micrometres(),
                radius_y.micrometres(),
                *start_millidegrees,
                *sweep_millidegrees,
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ellipses,
        [(carried.at(42.5, 32.5), 2_500, 1_563, 30_000, 200_000)]
    );
}

#[test]
fn a_printed_bridged_wire_draws_its_bridge_and_name_and_no_line() {
    let mut printed = sheet(Vec::new());
    let mut wire = Wire::segment(1, SchematicPoint::new(40, 60), SchematicPoint::new(100, 60));
    wire.bridge = Some(Box::new(WireBridge {
        run: SchematicPoint::new(60, 0),
        lines: vec![[SchematicPoint::new(0, 0), SchematicPoint::new(10, 0)]],
        curves: vec![SymbolCurve {
            center: [30.0, 0.0],
            radii: [20.0, 20.0],
            start_degrees: 180.0,
            sweep_degrees: 180.0,
        }],
        name: "J9".to_owned(),
        name_position: LabelPosition::Placed {
            offset: SchematicPoint::new(30, -30),
            horizontal: TextEdge::Center,
            vertical: TextEdge::End,
            upward: false,
            size_percent: 100,
        },
    }));
    printed.wires.push(wire);
    let compiled = compile(&printed);
    let (x, _) = compiled.at(70.0, 30.0);
    assert_eq!(compiled.text("J9").0, x);
    let ellipses = compiled
        .primitives
        .iter()
        .filter(|primitive| matches!(primitive, ScenePrimitive::Ellipse { .. }))
        .count();
    assert_eq!(ellipses, 1);
    let native = compile(&sheet(vec![part(
        2,
        ComponentType::Resistor,
        (40, 40),
        "R1",
        "1k",
    )]));
    assert_eq!(line_widths(&compiled), line_widths(&native));
    let symbol = *line_widths(&compiled).iter().next().expect("a pen");
    assert_eq!(
        polylines_at(&compiled, symbol),
        [vec![compiled.at(40.0, 60.0), compiled.at(50.0, 60.0)]],
        "only the drawn strokes, in the symbol's pen, and no line along the run"
    );
}

fn polylines_at(compiled: &Compiled, width: u64) -> Vec<Vec<(i64, i64)>> {
    compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Polyline { points, stroke, .. }
                if stroke.width.micrometres() == width =>
            {
                Some(
                    points
                        .iter()
                        .map(|point| (point.x.micrometres() as i64, point.y.micrometres() as i64))
                        .collect(),
                )
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_printed_bus_reads_as_the_canvas_draws_it() {
    let sheet = review_sheet();
    let compiled = compile(&sheet);

    // Neither end touches a pin. The entire route is one 2.2-wu stroke.
    assert_eq!(
        polylines_at(&compiled, 550),
        [vec![compiled.at(120.0, 160.0), compiled.at(400.0, 160.0)]]
    );

    // Centred 8 wu above the bus, clear of the terminals at either end.
    let (x, y) = compiled.at(260.0, 152.0 - 11.7 + 9.225);
    assert_eq!(
        compiled.text("DATA[7:0]"),
        (x, y, TextAnchor::Middle, 2_250)
    );

    // Each tap takes the canvas's route at 2 wu, breakout and all, and
    // letters its bit 5 wu right of and 7 wu above its connection point.
    let taps = polylines_at(&compiled, 500);
    assert_eq!(taps.len(), 2);
    for (tap, bit) in sheet.bus_taps.iter().zip(["DATA[3]", "DATA[4]"]) {
        let route = bus_route::bus_tap_route_points(tap)
            .into_iter()
            .map(|point| compiled.at(f64::from(point.x), f64::from(point.y)))
            .collect::<Vec<_>>();
        assert!(route.len() >= 3, "{bit}: the route breaks out of the bus");
        assert!(taps.contains(&route), "{bit}: {route:?} in {taps:?}");
        let corner = tap.connection_point;
        let (x, y) = compiled.at(
            f64::from(corner.x) + 5.0,
            f64::from(corner.y) - 7.0 - 11.7 + 9.225,
        );
        assert_eq!(compiled.text(bit), (x, y, TextAnchor::Start, 2_250));
    }
}

#[test]
fn a_printed_bus_keeps_its_weight_through_the_bend_and_pin_lead() {
    let mut page = sheet(vec![part(
        1,
        ComponentType::CellInstance,
        (0, 0),
        "X1",
        "logic",
    )]);
    let tip = SchematicPoint::new(-40, 0);
    page.components[0]
        .resolved_symbol
        .as_mut()
        .unwrap()
        .pins
        .push(
            SymbolPin::new("data[0:7]", PortDirection::In, Some(tip))
                .with_side(SymbolPinSide::Left)
                .with_length(10),
        );
    page.buses.push(
        Bus::new(
            2,
            vec![
                tip,
                SchematicPoint::new(-120, 0),
                SchematicPoint::new(-120, 80),
            ],
            Some(BusDeclaration::parse("RX[7:0]").unwrap()),
        )
        .unwrap(),
    );
    let printed = compile(&page);
    assert_eq!(
        polylines_at(&printed, 550),
        [vec![
            printed.at(-40.0, 0.0),
            printed.at(-120.0, 0.0),
            printed.at(-120.0, 80.0)
        ]]
    );
    assert!(lines_at(&printed, 550).contains(&[printed.at(-40.0, 0.0), printed.at(-30.0, 0.0)]));
}

/// Every straight line drawn at `width`, as scene-micrometre endpoints.
fn lines_at(compiled: &Compiled, width: u64) -> Vec<[(i64, i64); 2]> {
    let at = |point: &ScenePoint| (point.x.micrometres() as i64, point.y.micrometres() as i64);
    compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Line { from, to, stroke } if stroke.width.micrometres() == width => {
                Some([at(from), at(to)])
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_printed_net_label_carries_its_mark_and_a_connector_its_flag() {
    let compiled = compile(&review_sheet());

    // VOUT's attachment diamond, 2.25 wu to each point, filled, on (40, 60).
    let diamond = vec![
        compiled.at(40.0, 57.75),
        compiled.at(42.25, 60.0),
        compiled.at(40.0, 62.25),
        compiled.at(37.75, 60.0),
    ];
    let filled = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Polyline {
                points,
                closed: true,
                fill: Some(_),
                ..
            } => Some(
                points
                    .iter()
                    .map(|point| (point.x.micrometres() as i64, point.y.micrometres() as i64))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(filled.contains(&diamond), "{diamond:?} in {filled:?}");

    // Its name stands on the corner 7 wu right of and 5 wu above the mark,
    // in Plex Mono Medium 11 wu: one line box up, Plex's ascent down.
    let (x, y) = compiled.at(47.0, 55.0 - 14.3 + 11.275);
    assert_eq!(compiled.text("VOUT"), (x, y, TextAnchor::Start, 2_750));

    // CLK leaves the sheet from (200, 240): a flag with a flat edge there
    // and its point at the far end, its name inside, stroked as a symbol is.
    // Three glyphs of 6.7 wu at 11, lettered at 8, with 2 wu round them,
    // 10.4 wu high.
    let flag = |x: f64, y: f64, near: f64, far: f64| {
        let end = near + 3.0 * 6.7 * 8.0 / 11.0 + 2.0 * 2.0;
        [
            (0.0, 0.0),
            (near, -5.2),
            (end, -5.2),
            (end + far, 0.0),
            (end, 5.2),
            (near, 5.2),
        ]
        .map(|(along, across)| compiled.at(x + along, y + across))
        .to_vec()
    };
    let outlines = polylines_at(&compiled, 250);
    for expected in [flag(200.0, 240.0, 0.0, 5.2), flag(320.0, 240.0, 5.2, 0.0)] {
        assert!(outlines.contains(&expected), "{expected:?} in {outlines:?}");
    }
    // What lies under a flag does not run through its name, which is drawn
    // on the flag.
    let place = |wanted: &dyn Fn(&ScenePrimitive) -> bool| -> Vec<usize> {
        (compiled.primitives.iter().enumerate())
            .filter_map(|(place, primitive)| wanted(primitive).then_some(place))
            .collect()
    };
    let flags = place(&|primitive| {
        matches!(
            primitive,
            ScenePrimitive::Polyline {
                fill: Some(SceneFill::Paper),
                ..
            }
        )
    });
    let named = |name: &str| {
        place(&|primitive| matches!(primitive, ScenePrimitive::Text { text, .. } if text == name))
    };
    assert_eq!(flags.len(), 2);
    assert!(named("CLK").iter().all(|name| flags[0] < *name));
    let (x, y, anchor, size) = compiled.text("CLK");
    assert_eq!((anchor, size), (TextAnchor::Start, 2_000));
    // Its capitals are centred on the wire's line.
    assert_eq!((x, y), compiled.at(202.0, 240.0 + 8.0 * 0.698 / 2.0));
}

#[test]
fn a_printed_port_shows_which_way_its_signal_goes() {
    let sheet = review_sheet();
    let compiled = compile(&sheet);
    let marks = lines_at(&compiled, 250);

    // P1, an input, upright at (0, 120): the arrow points at the wire.
    let p1 = [
        [compiled.at(5.0, 120.0), compiled.at(-1.5, 120.0)],
        [compiled.at(-1.5, 120.0), compiled.at(1.5, 117.5)],
        [compiled.at(-1.5, 120.0), compiled.at(1.5, 122.5)],
    ];
    for mark in &p1 {
        assert!(marks.contains(mark), "{mark:?} in {marks:?}");
    }

    // P2, an output turned a half, through the turn its body was drawn at.
    let library = SymbolLibrary::load_embedded().unwrap();
    let port = &sheet.components[7].component;
    let (_, rotation) = library
        .get_with_rotation_variant(port.kind, port.rotation.degrees(), None)
        .unwrap();
    let place = |point| {
        let point = port_overlay::transform_point(point, rotation, false, false);
        compiled.at(480.0 + f64::from(point.x), 120.0 + f64::from(point.y))
    };
    for segment in port_overlay::direction_segments(PortDirection::Out) {
        let mark = [place(segment.start), place(segment.end)];
        assert!(marks.contains(&mark), "{mark:?} in {marks:?}");
    }
    // The two width slashes on DATA use the same 250 µm pen as the arrows.
    for x in [140.0, 380.0] {
        let slash = [compiled.at(x - 3.0, 165.0), compiled.at(x + 3.0, 155.0)];
        assert!(marks.contains(&slash), "{slash:?} in {marks:?}");
    }
    assert_eq!(
        marks.len(),
        8,
        "two three-stroke arrows and both bus width marks"
    );
}

/// A ground imported from another tool prints that tool's triangle, where and
/// as the canvas draws it: LTspice's open triangle, its top edge on the
/// terminal, 45 wide and 22.5 deep, each corner exactly where the glyph puts
/// it rather than on the nearest whole unit.
#[test]
fn a_printed_imported_ground_is_its_tools_triangle() {
    use rspice_design::schematic::ground_glyph::GroundGlyph;

    let mut ground = part(1, ComponentType::Ground, (40, 30), "GND1", "");
    ground.ground_glyph = GroundGlyph::Ltspice;
    let compiled = compile(&sheet(vec![ground]));
    let outlines = compiled
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Polyline {
                points,
                closed: true,
                fill: None,
                ..
            } => Some(
                points
                    .iter()
                    .map(|point| (point.x.micrometres() as i64, point.y.micrometres() as i64))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [left, right, apex]: [(f32, f32); 3] = GroundGlyph::Ltspice
        .outline()
        .expect("an imported glyph")
        .try_into()
        .expect("a triangle");
    let triangle = [left, right, apex]
        .map(|(x, y)| compiled.at(40.0 + f64::from(x), 30.0 + f64::from(y)))
        .to_vec();
    assert_eq!(outlines, [triangle]);
}

/// A port uses the full net name size. A connector uses the same face and
/// ink at the smaller size that fits its flag.
#[test]
fn a_printed_port_name_is_set_as_a_net_name() {
    let compiled = compile(&review_sheet());
    let set_in = |wanted: &str| {
        compiled
            .primitives
            .iter()
            .find_map(|primitive| match primitive {
                ScenePrimitive::Text {
                    text,
                    font,
                    size,
                    color,
                    ..
                } if text == wanted => Some((*font, size.micrometres(), *color)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{wanted:?} is printed"))
    };
    let net_name = |size| {
        (
            SceneFont::MonospaceMedium,
            size,
            SemanticColor::Exact(Rgb8::new(0x7D, 0x52, 0x00)),
        )
    };
    assert_eq!(set_in("CLK"), net_name(2_000));
    for port in ["IN", "OUT"] {
        assert_eq!(set_in(port), net_name(2_750), "{port} is set as a net name");
    }
}

fn resolved_review_sheet() -> ResolvedHardcopyDocument {
    let semantic = review_sheet();
    let identity = HardcopySourceIdentity::try_new(
        "test-schematic",
        HardcopyDocumentId::try_from_uuid(Uuid::from_u128(0x5343_4845)).unwrap(),
        ObjectRevision::INITIAL,
        "Label review",
    )
    .unwrap();
    let digest =
        rspice_hardcopy_contract::sources::canonical_digest(b"label-review", &semantic).unwrap();
    let bounds = schematic_bounds(&semantic).unwrap();
    resolve_semantic_source(
        identity,
        digest,
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::ActiveDocument,
        HardcopySemanticDocument::Schematic(Box::new(semantic)),
        bounds,
    )
    .unwrap()
}

#[test]
fn a_printed_sheet_draws_in_the_export_inks_and_weights() {
    let source = resolved_review_sheet();
    let scene = scene_from_resolved(
        &source,
        source.default_print_mapping(),
        SchematicHardcopySetup::default(),
        resolved_metadata(),
    )
    .unwrap();
    let wire = SemanticColor::Exact(Rgb8::new(0x4E, 0x34, 0x00));
    let symbol = SemanticColor::Exact(Rgb8::new(0x2C, 0x31, 0x35));
    let strokes = scene
        .primitives()
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Polyline { stroke, .. } | ScenePrimitive::Line { stroke, .. } => {
                Some((stroke.width.micrometres(), stroke.color))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    // D1: wires 1.1 wu, buses 2.2, taps 2.0, all in the wire ink;
    // symbols 1.0 wu in the symbol ink.
    for (width, ink, count) in [(275, wire, 2), (550, wire, 1), (500, wire, 2)] {
        let drawn = strokes
            .iter()
            .filter(|stroke| stroke.0 == width)
            .collect::<Vec<_>>();
        assert_eq!(drawn.len(), count, "{width} um strokes: {strokes:?}");
        assert!(drawn.iter().all(|stroke| stroke.1 == ink), "{drawn:?}");
    }
    let symbols = strokes
        .iter()
        .filter(|stroke| stroke.0 == 250)
        .collect::<Vec<_>>();
    // The two connector flags use the same pen width in the net ink.
    let net = SemanticColor::Exact(Rgb8::new(0x7D, 0x52, 0x00));
    assert_eq!(symbols.iter().filter(|stroke| stroke.1 == net).count(), 2);
    assert!(symbols.len() > 2);
    assert!(
        symbols
            .iter()
            .all(|stroke| stroke.1 == symbol || stroke.1 == net),
        "{symbols:?}"
    );
    // A junction is a 1.5-wu dot in the wire ink.
    let dots = scene
        .primitives()
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::Circle {
                radius,
                fill: Some(fill),
                ..
            } => Some((radius.micrometres(), *fill)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(dots, [(375, SceneFill::solid(wire))]);
}

#[test]
fn each_printed_page_letters_where_its_connectors_partners_stand() {
    use crate::sources::{SchematicHardcopySource, resolve_schematic_source};
    use rspice_design::schematic::label_layout;
    use rspice_design::schematic::{document::SchematicDocument, owned::Schematic};
    use rspice_design_model::design_management::{
        DrawingSheetInheritance, DrawingSheetProjectSettings, SheetCatalog, SheetDefinition,
    };

    // CLK leaves the first sheet and arrives twice on the second, once with
    // a wire drawn behind its flag; DATA has no partner anywhere.
    let connector = |id, (x, y), name: &str, direction| {
        NetLabel::off_sheet(id, SchematicPoint::new(x, y), name, direction)
    };
    let schematic = Schematic::from_document(SchematicDocument {
        net_labels: vec![
            connector(1, (100, 120), "CLK", CrossSheetPortDirection::Output),
            connector(2, (100, 400), "DATA", CrossSheetPortDirection::Output),
            connector(3, (60, 80), "clk", CrossSheetPortDirection::Input),
            connector(4, (900, 600), "CLK", CrossSheetPortDirection::Input),
        ],
        wires: vec![Wire::segment(
            5,
            SchematicPoint::new(950, 500),
            SchematicPoint::new(950, 700),
        )],
        ..SchematicDocument::default()
    });
    let definition = |name: &str| SheetDefinition {
        name: name.to_owned(),
    };
    let mut catalog = SheetCatalog::default();
    let first = catalog.create_sheet(definition("Input"), None).unwrap();
    let second = catalog
        .create_sheet(definition("Output"), Some(first))
        .unwrap();
    catalog
        .assign_objects(catalog.revision(), first, [1, 2])
        .unwrap();
    catalog
        .assign_objects(catalog.revision(), second, [3, 4, 5])
        .unwrap();
    let project_default = SchematicSheetFormat::from_standard(
        DrawingSheetStandard::IsoA4,
        SchematicPageOrientation::Landscape,
    )
    .try_update(|draft| draft.inheritance = DrawingSheetInheritance::ProjectDefault)
    .unwrap();
    let values = DrawingSheetProjectSettings::default().title_block_field_values;

    let printed = |sheet_id| {
        let source = resolve_schematic_source(SchematicHardcopySource {
            identity: HardcopySourceIdentity::try_new(
                "linked-connectors",
                HardcopyDocumentId::try_from_uuid(Uuid::from_u128(0xc1c)).unwrap(),
                ObjectRevision::INITIAL,
                "Linked connectors",
            )
            .unwrap(),
            schematic: &schematic,
            selection: None,
            expected_topology_version: schematic.topology_version(),
            symbol_resolver: None,
            sheet_catalog: Some(&catalog),
            sheet_id: Some(sheet_id),
            project_default_drawing_sheet: Some(&project_default),
            project_title_block_field_values: Some(&values),
            project_owner_logo: None,
            scope: HardcopyScope::CurrentSheet,
            parameter_labels: Default::default(),
            stimulus_marks: Default::default(),
            pages_before: 0,
            solved_values: Default::default(),
        })
        .unwrap();
        super::title_lettering::title_block_scene(&source)
    };
    // Each reference stands past the far end of its connector's flag, on its
    // line, or over the flag's middle, in the dimmer value ink.
    let lettered = |scene: &HardcopyScene, id: u64, over: bool| {
        let label = schematic
            .document()
            .net_labels
            .iter()
            .find(|label| label.id == id)
            .unwrap();
        let flag = label_layout::net_label_flag(label).unwrap().bounds();
        let scene_x = |x: f32| {
            ((f64::from(x) - SCHEMATIC_SHEET_ORIGIN_X_UNITS as f64) * UM as f64).round() as i64
        };
        let scene_y = |y: f32| {
            ((f64::from(y) - SCHEMATIC_SHEET_ORIGIN_Y_UNITS as f64) * UM as f64).round() as i64
        };
        let (left, right, top, bottom) = (
            scene_x(flag.min.x),
            scene_x(flag.max.x),
            scene_y(flag.min.y),
            scene_y(flag.max.y),
        );
        let stands = |x: i64, y: i64, anchor: TextAnchor| {
            if over {
                anchor == TextAnchor::Middle && (left..right).contains(&x) && y < top
            } else {
                anchor == TextAnchor::Start
                    && x > right
                    && x < right + 8 * UM
                    && (top..=bottom).contains(&y)
            }
        };
        let found = scene
            .primitives()
            .iter()
            .filter_map(|primitive| match primitive {
                ScenePrimitive::Text {
                    origin,
                    text,
                    font,
                    color,
                    anchor,
                    ..
                } if text.starts_with('p')
                    && *font == SceneFont::Monospace
                    // The value ink, which the canvas's dimmer derived text prints in.
                    && *color == SemanticColor::Exact(Rgb8::new(0x53, 0x59, 0x5D))
                    && stands(
                        origin.x.micrometres() as i64,
                        origin.y.micrometres() as i64,
                        *anchor,
                    ) =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(found.len() <= 1, "{found:?}");
        found.into_iter().next()
    };
    let first_page = printed(first);
    let second_page = printed(second);
    assert_eq!(
        lettered(&first_page, 1, false).as_deref(),
        Some("p2 A2, p2 D6"),
        "the first page's CLK names both of its partners on page 2"
    );
    assert_eq!(lettered(&first_page, 2, false), None, "DATA has no partner");
    // ISO 5457's A4 fields are 50 mm, centred on the sheet's middle: both
    // partners stand 50 to 60 mm in from the left and 30 to 40 mm down.
    assert_eq!(lettered(&second_page, 3, false).as_deref(), Some("p1 A2"));
    assert_eq!(lettered(&second_page, 4, true).as_deref(), Some("p1 A2"));
}

/// A page letters the values a run solved only when asked, over the rest of
/// the drawing and each on the paper's own colour, and those the design has
/// moved on from faded.
#[test]
fn a_printed_sheet_letters_its_solved_values_when_asked() {
    use rspice_design::schematic::label_layout::LayoutPoint;
    use rspice_design::schematic::sheet_values::{SheetValue, SheetValues};
    let mut page = sheet(vec![part(1, ComponentType::Resistor, (0, 0), "R1", "10k")]);
    page.solved_values = Some(SheetValues {
        values: vec![SheetValue {
            text: "1.25 V\n2 mA".to_owned(),
            at: LayoutPoint::new(120.0, -60.0),
            leader: Some([LayoutPoint::new(60.0, 0.0), LayoutPoint::new(118.0, -50.0)]),
            heavy: false,
            of: Vec::new(),
        }],
        ..Default::default()
    });
    let bounds = crate::sources::drawn_bounds(&page).unwrap();
    let drawn = |page: &SemanticSchematic, letters: bool| {
        let mapping = PrintMappingTable::try_new(Vec::new()).unwrap();
        let mut compiler = SemanticSceneCompiler::new(
            bounds,
            bounds.content_extent().unwrap(),
            &mapping,
            SchematicHardcopySetup::default().with_solved_values(letters),
        );
        compiler.schematic(page).unwrap();
        compiler.primitives
    };
    let without = drawn(&page, false);
    let with = drawn(&page, true);
    assert_eq!(
        with[..without.len()],
        without[..],
        "the drawing is the same"
    );
    let [
        ScenePrimitive::Line { stroke, .. },
        ScenePrimitive::Rect {
            rect,
            stroke: None,
            fill: Some(SceneFill::Paper),
        },
        ScenePrimitive::Text {
            origin,
            text: first,
            color,
            ..
        },
        ScenePrimitive::Text { text: second, .. },
    ] = &with[without.len()..]
    else {
        panic!("{:?}", &with[without.len()..]);
    };
    assert_eq!((first.as_str(), second.as_str()), ("1.25 V", "2 mA"));
    assert_eq!(stroke.color, *color);
    assert!(rect.x < origin.x && rect.y < origin.y);

    page.solved_values.as_mut().unwrap().out_of_date = true;
    let faded = drawn(&page, true);
    let Some(ScenePrimitive::Text { color: faded, .. }) = faded.last() else {
        panic!("a value is lettered last");
    };
    let SemanticColor::Exact(ink) = *color else {
        panic!("{color:?}");
    };
    assert_eq!(*faded, SemanticColor::Faded(ink));
}
