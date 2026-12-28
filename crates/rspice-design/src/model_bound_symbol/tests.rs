//! Model-bound symbol tests.

use super::*;
use rspice_design_model::port::{PinRole, PortDirection};
use rspice_design_model::symbol_geometry::SymbolDash;
use rspice_vocabulary::property::{DisplayMode, PropertyType};

fn definition(revision: u64) -> ModelBoundSymbolDefinition {
    let model = SymbolModelReference::new("vendor", "OPA189_A").with_source_path(
        std::env::current_dir()
            .unwrap()
            .join("models/opa189.lib")
            .display()
            .to_string(),
    );
    let pins = vec![
        SymbolPinDefinition::new(
            "INP",
            SymbolElectricalType::Analog,
            PortDirection::In,
            SymbolPinSide::Left,
            1,
        )
        .with_role(PinRole::NonInvertingInput),
        SymbolPinDefinition::new(
            "INN",
            SymbolElectricalType::Analog,
            PortDirection::In,
            SymbolPinSide::Left,
            2,
        )
        .with_role(PinRole::InvertingInput),
        SymbolPinDefinition::new(
            "VSS",
            SymbolElectricalType::Power,
            PortDirection::Supply,
            SymbolPinSide::Bottom,
            3,
        )
        .with_role(PinRole::NegativeSupply),
        SymbolPinDefinition::new(
            "OUT",
            SymbolElectricalType::Analog,
            PortDirection::Out,
            SymbolPinSide::Right,
            4,
        )
        .with_role(PinRole::Output),
        SymbolPinDefinition::new(
            "VDD",
            SymbolElectricalType::Power,
            PortDirection::Supply,
            SymbolPinSide::Top,
            5,
        )
        .with_role(PinRole::PositiveSupply),
    ];
    let ports = pins.iter().map(SymbolPinDefinition::port_spec).collect();
    let form = SymbolParameterForm {
        revision,
        sections: vec![SymbolParameterSection {
            key: "electrical".to_owned(),
            label: "Electrical parameters".to_owned(),
            help: "Model-safe electrical overrides.".to_owned(),
            fields: vec![SymbolParameterField {
                key: "gain".to_owned(),
                label: "Gain".to_owned(),
                help: "Closed-loop gain override.".to_owned(),
                property_type: PropertyType::Number,
                default: SymbolParameterDefault::Number {
                    engineering: "100".to_owned(),
                    unit: None,
                },
                unit: None,
                constraints: SymbolParameterConstraints {
                    minimum: Some("1".to_owned()),
                    maximum: Some("1Meg".to_owned()),
                    enum_values: Vec::new(),
                    max_length: None,
                },
                inheritance: ParameterInheritance::InstanceOverride,
                visibility: SymbolParameterVisibility::Visible,
                required: true,
                aliases: vec!["av".to_owned()],
            }],
        }],
    };
    ModelBoundSymbolDefinition::new(
        SymbolIdentity::new(
            "analog_blocks",
            "precision_opamp",
            revision,
            "symbol-opa189",
        ),
        SymbolSourceContract::model(model.clone(), ports),
        pins,
        SymbolGraphicTemplate::OperationalAmplifier5Pin,
        form,
        SymbolNetlistBinding {
            device_prefix: "X".to_owned(),
            model: Some(model),
            template: "X{name} {nodes} {model} {params}".to_owned(),
            parameter_order: vec!["gain".to_owned()],
        },
    )
}

#[test]
fn strict_definition_round_trip_preserves_contract_and_metadata_projection() {
    let definition = definition(1);
    let encoded = to_json_pretty(&definition).unwrap();
    let restored =
        ModelBoundSymbolDefinition::from_json_bytes(encoded.as_bytes(), "opamp.json").unwrap();
    assert_eq!(restored, definition);

    let mut view = View::new("symbol", ViewType::Symbol);
    store_model_bound_symbol(&restored, &mut view).unwrap();
    assert_eq!(load_model_bound_symbol(&view).unwrap(), Some(definition));
    assert!(view.metadata["cdf.parameter_contract"].contains("\"default\":\"100\""));
    assert_eq!(view.metadata["model.family"], "OPA189_A");
}

#[test]
fn duplicate_names_orders_and_gaps_are_rejected() {
    let mut duplicate_name = definition(1);
    duplicate_name.pins[1].name = "inp".to_owned();
    assert!(matches!(
        duplicate_name.validate(),
        Err(SymbolDefinitionError::DuplicatePin(_))
    ));

    let mut duplicate_order = definition(1);
    duplicate_order.pins[1].order = 1;
    assert_eq!(
        duplicate_order.validate(),
        Err(SymbolDefinitionError::DuplicatePinOrder(1))
    );

    let mut gap = definition(1);
    gap.pins[4].order = 6;
    assert!(matches!(
        gap.validate(),
        Err(SymbolDefinitionError::NonContiguousPinOrder { .. })
    ));
}

#[test]
fn malformed_or_extended_import_is_rejected_without_coercion() {
    let encoded = to_json_pretty(&definition(1)).unwrap();
    let with_unknown = encoded.replacen(
        "\"schema_version\": 1,",
        "\"schema_version\": 1, \"future_behavior\": true,",
        1,
    );
    assert!(
        ModelBoundSymbolDefinition::from_json_bytes(with_unknown.as_bytes(), "bad.json").is_err()
    );
}

#[test]
fn construction_plan_is_atomic_and_stale_guarded() {
    let mut library = Library::new("analog_blocks");
    let before = serde_json::to_string(&library).unwrap();
    let plan = prepare_symbol_construction(&definition(1), &library).unwrap();
    assert_eq!(
        serde_json::to_string(&library).unwrap(),
        before,
        "planning is read-only"
    );

    library.add_cell(Cell::new("precision_opamp"));
    assert!(matches!(
        plan.commit(&mut library),
        Err(SymbolDefinitionError::StaleTarget(_))
    ));
    assert_eq!(library.get_cell("precision_opamp").unwrap().view_count(), 0);

    library.remove_cell("precision_opamp");
    prepare_symbol_construction(&definition(1), &library)
        .unwrap()
        .commit(&mut library)
        .unwrap();
    assert!(
        library
            .get_cell("precision_opamp")
            .unwrap()
            .get_view("symbol")
            .is_some()
    );
}

#[test]
fn parameter_form_reports_field_addressed_type_and_constraint_failures() {
    let mut definition = definition(1);
    let field = &mut definition.parameter_form.sections[0].fields[0];
    field.default = SymbolParameterDefault::String {
        value: "wrong".to_owned(),
    };
    field.help.clear();

    let refusal = definition
        .parameter_form
        .validate()
        .expect_err("the form is refused")
        .to_string();
    let findings = refusal
        .trim_start_matches("invalid parameter form: ")
        .split("; ")
        .collect::<Vec<_>>();
    assert!(
        findings.iter().all(|finding| finding.contains("/gain: ")),
        "{refusal}"
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("typed default")),
        "{refusal}"
    );
}

#[test]
fn parameter_form_projects_ordered_typed_inheritance_and_constraints() {
    let mut form = definition(1).parameter_form;
    form.sections[0].fields.push(SymbolParameterField {
        key: "label".to_owned(),
        label: "Instance label".to_owned(),
        help: "Immutable cell-authored label.".to_owned(),
        property_type: PropertyType::String,
        default: SymbolParameterDefault::String {
            value: "precision".to_owned(),
        },
        unit: None,
        constraints: SymbolParameterConstraints {
            max_length: Some(16),
            ..Default::default()
        },
        inheritance: ParameterInheritance::CellDefault,
        visibility: SymbolParameterVisibility::Advanced,
        required: true,
        aliases: Vec::new(),
    });
    form.sections[0].fields.push(SymbolParameterField {
        key: "corner".to_owned(),
        label: "Model corner".to_owned(),
        help: "Authoritative default supplied by the referenced model.".to_owned(),
        property_type: PropertyType::Enum,
        default: SymbolParameterDefault::Enum {
            selected: "tt".to_owned(),
        },
        unit: None,
        constraints: SymbolParameterConstraints {
            enum_values: vec!["tt".to_owned(), "ss".to_owned(), "ff".to_owned()],
            ..Default::default()
        },
        inheritance: ParameterInheritance::ModelDefault,
        visibility: SymbolParameterVisibility::Visible,
        required: false,
        aliases: Vec::new(),
    });

    let sheet = form.to_property_sheet().unwrap();
    assert_eq!(
        serde_json::to_value(&sheet).unwrap()["order"],
        serde_json::json!(["gain", "label", "corner"])
    );
    assert!(!sheet.get("gain").unwrap().read_only);
    let label = sheet.get("label").unwrap();
    assert!(label.read_only);
    assert_eq!(label.max_length, Some(16));
    assert_eq!(label.display_mode, DisplayMode::Advanced);
    assert_eq!(label.category, "Electrical parameters");
    assert!(sheet.get("corner").unwrap().read_only);
    assert_eq!(form.netlist_parameter_order(), ["gain", "label"]);

    let mut invalid = form.clone();
    invalid.sections[0].fields[1].constraints.max_length = Some(4);
    assert!(invalid.validate().is_err());
}

/// A new parameter form changes nothing the symbol is drawn from, so the
/// drawing its author made since keeps every edit; a revision that changes
/// the pins draws the symbol again from the contract.
#[test]
fn a_form_revision_keeps_the_drawing_and_a_pin_revision_redraws_it() {
    let original = definition(1);
    let mut view = View::new("symbol", ViewType::Symbol);
    store_model_bound_symbol(&original, &mut view).unwrap();
    let mut drawn = SymbolDocument::load_from_view(&view).unwrap();
    let out = drawn.pins.iter_mut().find(|pin| pin.name == "OUT").unwrap();
    let moved = Point::new(90, 30);
    out.position = Some(moved);
    drawn.store_in_view(&mut view).unwrap();

    let mut form = original.parameter_form.clone();
    form.revision = 2;
    form.sections[0].fields[0].label = "Closed-loop gain".to_owned();
    let mut form_revision = original.clone();
    form_revision.identity.revision = 2;
    form_revision.parameter_form = form;
    store_model_bound_symbol(&form_revision, &mut view).unwrap();

    assert_eq!(
        load_model_bound_symbol(&view).unwrap(),
        Some(form_revision.clone()),
        "the new form is stored"
    );
    let kept = SymbolDocument::load_from_view(&view).unwrap();
    assert_eq!(kept, drawn, "the drawing is the author's, edits and all");

    let mut pin_revision = form_revision;
    pin_revision.identity.revision = 3;
    pin_revision.pins[3].side = SymbolPinSide::Top;
    pin_revision.pins[4].side = SymbolPinSide::Right;
    store_model_bound_symbol(&pin_revision, &mut view).unwrap();
    assert_eq!(
        SymbolDocument::load_from_view(&view).unwrap(),
        materialize_symbol_document(&pin_revision),
        "new pins are drawn from the contract"
    );
}

/// An amplifier template draws the triangle every generated amplifier
/// draws: `+` beside the non-inverting input wherever the subcircuit lists
/// it, the output at the apex, the rails top and bottom, each pin typed as
/// declared. The drawing names every pin, so it letters none.
#[test]
fn an_amplifier_template_marks_its_inputs_and_letters_no_pin_name() {
    let plus = SymbolShape::Polyline {
        points: vec![Point::new(-22, -24), Point::new(-22, -16)],
        closed: false,
        style: Default::default(),
    };
    let document = materialize_symbol_document(&definition(1));
    let at =
        |document: &SymbolDocument, name: &str| document.pin(name).and_then(|pin| pin.position);
    assert_eq!(at(&document, "INP"), Some(Point::new(-40, -20)));
    assert_eq!(at(&document, "INN"), Some(Point::new(-40, 20)));
    assert_eq!(at(&document, "OUT"), Some(Point::new(40, 0)));
    assert_eq!(at(&document, "VDD"), Some(Point::new(0, -40)));
    assert_eq!(at(&document, "VSS"), Some(Point::new(0, 40)));
    assert!(document.body.contains(&plus), "{:?}", document.body);
    assert!(
        document.pins.iter().all(|pin| pin.name_hidden),
        "{:?}",
        document.pins
    );
    assert_eq!(
        document.pin("VDD").map(SymbolPin::electrical_type),
        Some(SymbolElectricalType::Power)
    );

    // A vendor that numbers its pins and lists the inverting input first.
    let mut numbered = definition(1);
    numbered.pins[0].name = "1".to_owned();
    numbered.pins[0].role = Some(PinRole::InvertingInput);
    numbered.pins[1].name = "2".to_owned();
    numbered.pins[1].role = Some(PinRole::NonInvertingInput);
    let document = materialize_symbol_document(&numbered);
    assert_eq!(at(&document, "2"), Some(Point::new(-40, -20)));
    assert_eq!(at(&document, "1"), Some(Point::new(-40, 20)));
    assert!(document.body.contains(&plus));
}

/// A block template letters every pin's name, and so does an amplifier
/// template whose pins' roles are not known: it is drawn as a block.
#[test]
fn a_block_letters_every_pin_name() {
    let mut block = definition(1);
    block.graphic_template = SymbolGraphicTemplate::RectangularIc;
    let mut unknown = definition(1);
    for pin in &mut unknown.pins {
        pin.role = None;
    }
    for definition in [block, unknown] {
        let document = materialize_symbol_document(&definition);
        assert!(matches!(document.body[..], [SymbolShape::Rectangle { .. }]));
        assert!(document.pins.iter().all(|pin| !pin.name_hidden));
    }
}

/// An LTspice symbol draws the definition it binds as an imported schematic
/// draws it: its pins on the grid, its lettering where its windows put it, a
/// name it hides hidden, and any corner of a box first. It may hold what
/// LTspice writes besides: a text, an oval, a dotted line, a pin attribute of
/// its own, an attribute with no value. A symbol whose pins are not the
/// definition's is refused.
#[test]
fn an_ltspice_symbol_draws_the_definition_it_binds() {
    let asy = "Version 4.1\nSymbolType CELL\nRECTANGLE Normal 32 48 -32 -48 2\n\
CIRCLE Normal -16 -8 16 8\nTEXT 0 24 Center 2 AMP\n\
WINDOW 0 16 -64 Left 2\nWINDOW 3 16 64 Invisible 2\n\
PIN -32 -16 NONE 8\nPINATTR PinName INP\nPINATTR SpiceOrder 1\nPINATTR Note bias\n\
PIN -32 16 LEFT 8\nPINATTR PinName INN\nPINATTR SpiceOrder 2\n\
PIN 0 48 BOTTOM 8\nPINATTR PinName VSS\nPINATTR SpiceOrder 3\n\
PIN 32 0 RIGHT 8\nPINATTR PinName OUT\nPINATTR SpiceOrder 4\n\
PIN 0 -48 TOP 8\nPINATTR PinName VDD\n\
SYMATTR Prefix X\nSYMATTR Description\n";
    let drawn = with_ltspice_drawing(asy, "opamp.asy", definition(1)).unwrap();
    let document = materialize_symbol_document(&drawn);
    let pins = (document.pins.iter())
        .map(|pin| {
            (
                pin.name.as_str(),
                pin.position.expect("a drawn pin"),
                pin.name_hidden,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        pins,
        [
            ("INP", Point::new(-20, -10), true),
            ("INN", Point::new(-20, 10), false),
            ("VSS", Point::new(0, 30), false),
            ("OUT", Point::new(20, 0), false),
            ("VDD", Point::new(0, -30), false),
        ]
    );
    assert_eq!(document.name_anchor, Point::new(10, -40));
    assert!(!document.name_hidden && document.value_hidden);
    let [
        SymbolShape::Polyline { points, style, .. },
        _,
        SymbolShape::Text { text, .. },
    ] = document.body.as_slice()
    else {
        panic!("a box, an oval and a text: {:?}", document.body);
    };
    assert_eq!(points[0], Point::new(20, 30));
    assert_eq!(style.dash, SymbolDash::Dotted);
    assert_eq!(text, "AMP");

    let one_pin =
        "Version 4\nSymbolType CELL\nPIN 0 16 LEFT 8\nPINATTR PinName IN\nPINATTR SpiceOrder 1\n";
    assert!(with_ltspice_drawing(one_pin, "buffer.asy", definition(1)).is_err());
    assert!(with_ltspice_drawing("<svg/>", "drawing.svg", definition(1)).is_err());
}

fn to_json_pretty(
    definition: &ModelBoundSymbolDefinition,
) -> Result<String, SymbolDefinitionError> {
    definition.validate()?;
    serde_json::to_string_pretty(definition)
        .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))
}
