//! Which net is the reference node, judged by what the deck writes.
//!
//! The extractor merges every net a ground name labels — `0`, `GND`, `GND!`,
//! `GROUND`, any case — into the ground net, and the netlister writes it as
//! node 0, whatever else is written on the net. Every rule here is held to
//! that, flat and one level down.

use super::*;

/// `top` checked with every rule on, the way the run gate checks it. A global
/// is declared by a label in the project's views, so the views that label one
/// are among `views`.
fn checked(top: &SchematicDocument, views: &HashMap<String, SchematicDocument>) -> DrcResult {
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, views);
    run_check_with_hierarchy(top, &hierarchy, DrcConfig::default())
}

/// The messages of every finding of `kind`.
fn messages(result: &DrcResult, kind: DrcViolationType) -> Vec<String> {
    of_type(result, kind)
        .into_iter()
        .map(|finding| finding.message.clone())
        .collect()
}

/// A two-terminal part from `plus` to `minus`.
fn two(
    id: u64,
    kind: ComponentType,
    name: &str,
    plus: &'static str,
    minus: &'static str,
) -> (Component, Vec<(&'static str, &'static str)>) {
    (part(id, kind, name), vec![("+", plus), ("-", minus)])
}

/// A terminal of `component`, where the drawing places it.
fn terminal(component: &Component, pin: &str) -> Point {
    terminal_positions_with_hierarchy(component, None)
        .into_iter()
        .find_map(|(name, point)| (name == pin).then_some(point))
        .expect("a two-terminal part has both terminals")
}

/// A source and its load, returned only through `GND!`.
fn grounded_by_bang() -> SchematicDocument {
    labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "in", "GND!"),
        two(2, ComponentType::Resistor, "R1", "in", "GND!"),
    ])
}

/// V1 from `vdd` to `0` beside V2 from `vdd` to `ground`, with a load.
fn sources_across(ground: &'static str) -> SchematicDocument {
    labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "vdd", "0"),
        two(2, ComponentType::VoltageSource, "V2", "vdd", ground),
        two(3, ComponentType::Resistor, "RL", "vdd", "0"),
    ])
}

/// A source and its load returned to `0`, with a `GND` label placed on the
/// source's `-` after a `VSS` label named that net.
fn ground_label_after_vss() -> SchematicDocument {
    let mut drawing = labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "in", "VSS"),
        two(2, ComponentType::Resistor, "R1", "in", "0"),
    ]);
    let minus = drawing.net_labels[1].pos;
    drawing.net_labels.push(NetLabel::new(900, minus, "GND"));
    drawing
}

/// R2 with its `+` wired to a ground symbol and labelled `label` there, and
/// its `-` labelled `x`.
fn tied_to_ground(label: &'static str) -> SchematicDocument {
    let resistor = part(1, ComponentType::Resistor, "R2");
    let ground = Component::new(2, ComponentType::Ground, Point::new(0, 200));
    let (plus, minus) = (terminal(&resistor, "+"), terminal(&resistor, "-"));
    let wire = Wire::segment(
        10,
        plus,
        terminal_positions_with_hierarchy(&ground, None)[0].1,
    );
    SchematicDocument {
        components: vec![resistor, ground],
        wires: vec![wire],
        net_labels: vec![
            NetLabel::new(20, plus, label),
            NetLabel::new(21, minus, "x"),
        ],
        ..SchematicDocument::default()
    }
}

/// R2 with `first`, then `second`, labelling its `+`, and its `-` labelled
/// `x`.
fn named_twice(first: &'static str, second: &'static str) -> SchematicDocument {
    let resistor = part(1, ComponentType::Resistor, "R2");
    let (plus, minus) = (terminal(&resistor, "+"), terminal(&resistor, "-"));
    SchematicDocument {
        components: vec![resistor],
        net_labels: vec![
            NetLabel::new(20, plus, first),
            NetLabel::new(21, plus, second),
            NetLabel::new(22, minus, "x"),
        ],
        ..SchematicDocument::default()
    }
}

/// The top of a design whose only content is one instance of `cell`.
fn only(cell: &str) -> SchematicDocument {
    SchematicDocument {
        components: vec![instance(1, "X1", cell)],
        ..SchematicDocument::default()
    }
}

#[test]
fn only_compiled_logic_leaves_can_omit_the_ground_reference() {
    use crate::library::metadata::VERILOGA_LOGIC_ONLY_KEY;
    let mut logic = View::new("veriloga", ViewType::VerilogA);
    logic
        .metadata
        .insert(VERILOGA_LOGIC_ONLY_KEY.to_owned(), "true".to_owned());
    let mut amp = Cell::new("amp");
    amp.add_view(logic);
    amp.add_view(View::new("mixed", ViewType::VerilogAms));
    let mut library = Library::new("work");
    library.add_cell(amp);
    let mut libraries = LibraryCatalog::default();
    libraries.add_library(library);
    let missing = |sheet: SchematicDocument| {
        let views = buffers([("nested", sheet)]);
        let hierarchy = HierarchySource::from_workspace(&libraries, &views);
        let report = run_check_with_hierarchy(&only("nested"), &hierarchy, DrcConfig::default());
        of_type(&report, DrcViolationType::MissingGround).len()
    };
    let module = |view| driving(&SchematicDocument::default(), view, "q", &["q"]);
    assert_eq!(missing(module("veriloga")), 0);
    assert_eq!(missing(module("mixed")), 1);
    assert_eq!(missing(SchematicDocument::default()), 1);
    let mut analog = module("veriloga");
    analog
        .components
        .push(part(2, ComponentType::Resistor, "R1"));
    assert_eq!(missing(analog), 1);
}

/// A design returned only through `GND!` is returned to node 0, so it has
/// its ground and nothing says otherwise.
#[test]
fn a_design_returned_only_through_a_ground_global_has_its_ground() {
    let views = buffers([("top", grounded_by_bang())]);
    let result = checked(&views["work/top/schematic"], &views);
    assert!(
        of_type(&result, DrcViolationType::MissingGround).is_empty(),
        "{:?}",
        result.violations()
    );
}

/// Node 0 is global, so the design's ground is asked over the whole walk, and
/// `GND!` drawn inside a cell is node 0 there as at the top.
#[test]
fn a_ground_global_below_the_subject_grounds_the_design() {
    let views = buffers([("leg", grounded_by_bang())]);
    let result = checked(&only("leg"), &views);
    assert!(
        of_type(&result, DrcViolationType::MissingGround).is_empty(),
        "{:?}",
        result.violations()
    );
}

/// V1 from `vdd` to `0` beside V2 from `vdd` to ground, however the drawing
/// spells it, is two sources across one pair of nodes of the deck: a loop the
/// engine refuses.
#[test]
fn sources_into_node_zero_under_any_ground_name_close_a_loop() {
    for ground in ["GND!", "gnd!", "GND", "Ground"] {
        let views = buffers([("top", sources_across(ground))]);
        let result = checked(&views["work/top/schematic"], &views);
        assert_eq!(
            of_type(&result, DrcViolationType::SourceToSource).len(),
            1,
            "{ground}: {:?}",
            result.violations()
        );
    }
}

/// Across cellviews the same holds: V2 in a cell from `VDD!` to `GND!` closes
/// a loop with V1 at the top from `VDD!` to `0`.
#[test]
fn a_loop_across_cellviews_closes_through_a_ground_global() {
    let views = buffers([(
        "rail",
        labelled(vec![two(
            1,
            ComponentType::VoltageSource,
            "V2",
            "VDD!",
            "GND!",
        )]),
    )]);
    let mut top = labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "VDD!", "0"),
        two(2, ComponentType::Resistor, "RL", "VDD!", "0"),
    ]);
    top.components.push(instance(9, "X1", "rail"));

    let result = checked(&top, &views);
    assert_eq!(
        of_type(&result, DrcViolationType::SourceToSource).len(),
        1,
        "{:?}",
        result.violations()
    );
}

/// A ground label is node 0 wherever it stands, whichever name the net had
/// first: a source returned to `VSS` and a load returned to `0` are one loop
/// once the `VSS` net carries a `GND` label.
#[test]
fn a_ground_label_makes_a_named_net_node_zero() {
    let drawing = ground_label_after_vss();
    let connectivity = crate::connectivity::extract(&drawing, |_| None, |_| None);
    let vss = connectivity.net_named("VSS").expect("the net named VSS");
    assert_eq!(vss.spice_name(), "0");
    assert_eq!(connectivity.ground_net, Some(vss.id));
}

/// The top of a design that drives `VDD!` from V1 into a load, beside an
/// instance of `cell`.
fn supplied_beside(cell: &str) -> SchematicDocument {
    let mut top = labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "VDD!", "0"),
        two(2, ComponentType::Resistor, "RL", "VDD!", "0"),
    ]);
    top.components.push(instance(9, "X1", cell));
    top
}

const VDD_TIED: &str = "'VDD!' is wired to ground in work/tie, but the top drawing uses 'VDD!' \
                        too and would not be connected to ground";

/// A ground symbol names its net `0` over every label on it, so a cell that
/// ties `VDD!` to one writes that net as node 0 while the top writes `VDD!` as
/// the rail. The deck shorts nothing — no source closes a loop — and the tie
/// the drawing shows is simply not there.
#[test]
fn a_supply_global_tied_to_ground_in_one_cellview_is_an_error() {
    let views = buffers([("tie", tied_to_ground("VDD!"))]);
    let result = checked(&supplied_beside("tie"), &views);

    let tied = of_type(&result, DrcViolationType::SplitGlobalNet);
    assert_eq!(tied.len(), 1, "{:?}", result.violations());
    assert_eq!(tied[0].severity, DrcSeverity::Error);
    assert_eq!(tied[0].message, VDD_TIED);
    let DrcLocation::InsideInstance { path, view, inner } = &tied[0].location else {
        panic!("stated inside the occurrence: {:?}", tied[0].location);
    };
    assert_eq!(
        (path.to_string(), view.key(), inner.as_ref().clone()),
        (
            "/X1".to_owned(),
            "work/tie/schematic".to_owned(),
            DrcLocation::NetLabel {
                name: "VDD!".to_owned()
            }
        )
    );
    assert!(
        matches!(
            tied[0].related.as_slice(),
            [DrcRelated {
                location: DrcLocation::InsideInstance { path: within, inner, .. },
                relation: DrcRelation::GroundTie,
            }] if within == path && matches!(inner.as_ref(), DrcLocation::Component { id: 2, .. })
        ),
        "the finding involves the ground symbol that ties the net: {:?}",
        tied[0].related
    );
    assert!(
        of_type(&result, DrcViolationType::SourceToSource).is_empty(),
        "{:?}",
        result.violations()
    );
}

/// A ground label ties a global to node 0 as a ground symbol does, whichever
/// of the two was placed first.
#[test]
fn a_ground_label_ties_a_global_in_either_order() {
    for (first, second) in [("GND", "VDD!"), ("VDD!", "GND")] {
        let views = buffers([("tie", named_twice(first, second))]);
        let result = checked(&supplied_beside("tie"), &views);
        assert_eq!(
            messages(&result, DrcViolationType::SplitGlobalNet),
            [VDD_TIED],
            "{first} then {second}"
        );
    }
}

/// A global no other cellview names is only another name for node 0 where it
/// is tied. Tied in the cellview that drives it, every label of the name
/// joins the one net, the source then stands across node 0, and that is the
/// source rule's to say. A ground global on a ground symbol's net is ground.
#[test]
fn a_global_tied_to_ground_is_a_finding_only_where_the_design_parts_it() {
    let tied = |top: &SchematicDocument, views: &HashMap<String, SchematicDocument>| {
        let result = checked(top, views);
        (
            of_type(&result, DrcViolationType::SplitGlobalNet).len(),
            of_type(&result, DrcViolationType::SourceToSource).len(),
        )
    };

    let views = buffers([("tie", tied_to_ground("VDD!"))]);
    let mut alone = labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "in", "0"),
        two(2, ComponentType::Resistor, "RL", "in", "0"),
    ]);
    alone.components.push(instance(9, "X1", "tie"));
    assert_eq!(tied(&alone, &views), (0, 0));

    let mut flat = tied_to_ground("VDD!");
    let driven = labelled(vec![
        two(5, ComponentType::VoltageSource, "V1", "VDD!", "0"),
        two(6, ComponentType::Resistor, "RL", "VDD!", "0"),
    ]);
    flat.components.extend(driven.components);
    flat.net_labels.extend(driven.net_labels);
    let views = buffers([("top", flat)]);
    assert_eq!(tied(&views["work/top/schematic"], &views), (0, 1));

    let views = buffers([("tie", tied_to_ground("GND!"))]);
    let mut returned = labelled(vec![
        two(1, ComponentType::VoltageSource, "V1", "in", "0"),
        two(2, ComponentType::Resistor, "RL", "in", "GND!"),
    ]);
    returned.components.push(instance(9, "X1", "tie"));
    assert_eq!(tied(&returned, &views), (0, 0));
}

/// Two names on one net are one node, which goes by one of them. The check
/// says so once, at the name the deck does not write.
#[test]
fn two_names_written_on_one_net_are_reported_once() {
    let one_net = "'A' and 'B' name one net; the netlist calls it 'A'";
    let grounded = "'VSS' is connected to ground, so the netlist calls it 0";
    for (drawing, other, message) in [
        (named_twice("A", "B"), "B", one_net),
        (tied_to_ground("VSS"), "VSS", grounded),
    ] {
        let result = checked(&drawing, &buffers([]));
        let joined = of_type(&result, DrcViolationType::JoinedNetNames);
        let [joined] = joined.as_slice() else {
            panic!("one finding for the pair: {:?}", result.violations());
        };
        assert_eq!(joined.message, message);
        assert_eq!(joined.severity, DrcSeverity::Warning);
        let name = other.to_owned();
        assert_eq!(joined.location, DrcLocation::NetLabel { name });
    }
    for same in [named_twice("A", "A"), named_twice("A", "a")] {
        let result = checked(&same, &buffers([]));
        let joined = of_type(&result, DrcViolationType::JoinedNetNames);
        assert!(joined.is_empty(), "{joined:?}");
    }
}

/// The deck is refused over a name it cannot carry, so the check calls it an
/// error at the label that writes it, whatever the project sets the rule to.
#[test]
fn a_net_name_the_deck_cannot_carry_is_an_error_at_its_label() {
    let drawing = named_twice("A 1", "A 1");
    let views = buffers([]);
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let mut lowered = DrcConfig::default();
    let rule = DrcViolationType::InvalidName;
    lowered.severity_overrides.insert(rule, DrcSeverity::Info);
    for config in [DrcConfig::default(), lowered] {
        let result = run_check_with_hierarchy(&drawing, &hierarchy, config);
        let invalid = of_type(&result, rule);
        assert!(!invalid.is_empty(), "{:?}", result.violations());
        for finding in invalid {
            assert_eq!(finding.severity, DrcSeverity::Error, "{finding:?}");
            let name = "A 1".to_owned();
            assert_eq!(finding.location, DrcLocation::NetLabel { name });
        }
    }
}

/// A cell that draws a global on the net of its own pin writes that net by
/// the pin's name, and the global of the top drawing is another node unless
/// the pin is connected to it.
#[test]
fn a_global_on_a_pin_of_a_cell_is_an_error_where_the_pin_goes_elsewhere() {
    let resistor = part(1, ComponentType::Resistor, "R2");
    let port = Component::new(2, ComponentType::Port, Point::new(0, 200)).with_name_value("P", "A");
    let mut cell = labelled(vec![(resistor, vec![("+", "VDD!"), ("-", "x")])]);
    let pin = terminal_positions_with_hierarchy(&port, None)[0].1;
    cell.net_labels.push(NetLabel::new(30, pin, "VDD!"));
    cell.components.push(port);
    let views = buffers([("amp", cell)]);
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);

    for (net, split) in [("other", 1), ("VDD!", 0)] {
        let mut top = supplied_beside("amp");
        let instance = top.components.last_mut().expect("the instance");
        let binding = instance.library_cell.as_mut().expect("its cell");
        binding.bind_interface(&views["work/amp/schematic"].interface_ports());
        let pins = terminal_positions_with_hierarchy(instance, Some(&hierarchy));
        top.net_labels.push(NetLabel::new(900, pins[0].1, net));

        let result = checked(&top, &views);
        let found = messages(&result, DrcViolationType::SplitGlobalNet);
        assert_eq!(found.len(), split, "{net}: {found:?}");
        let expected = "'VDD!' is wired to 'A' in work/amp, but the top drawing uses 'VDD!' too";
        assert!(
            found.iter().all(|said| said.starts_with(expected)),
            "{found:?}"
        );
    }
}
