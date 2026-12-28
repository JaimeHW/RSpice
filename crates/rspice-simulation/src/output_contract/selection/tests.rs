use super::*;
use rspice_design::connectivity::summary::NetClass;

fn output_test_net(
    name: &str,
    authored_name: bool,
    class: NetClass,
    port: Option<PortDirection>,
) -> DesignNet {
    DesignNet {
        name: name.to_owned(),
        authored_name,
        other_names: Vec::new(),
        class,
        terminals: Vec::new(),
        port,
        wire_ids: Vec::new(),
        domain: Default::default(),
    }
}

/// The design root and the nets its sheet owns, which is the shape automatic
/// selection reads when the design is one level deep.
fn root_occurrence(nets: Vec<DesignNet>) -> Vec<OccurrenceNets> {
    vec![OccurrenceNets {
        occurrence: InstancePath::root(),
        scope: String::new(),
        cell: "top".to_owned(),
        nets: std::sync::Arc::new(nets),
        devices: std::sync::Arc::default(),
        left_out: std::sync::Arc::default(),
    }]
}

/// One occurrence below the root, owning the nets of the master it instantiates.
fn instance_occurrence(path: &str, nets: Vec<DesignNet>) -> OccurrenceNets {
    let occurrence = InstancePath::parse(path).expect("a legal occurrence path");
    OccurrenceNets {
        scope: occurrence.to_engine_name().unwrap_or_default(),
        occurrence,
        cell: "block".to_owned(),
        nets: std::sync::Arc::new(nets),
        devices: std::sync::Arc::default(),
        left_out: std::sync::Arc::default(),
    }
}

#[test]
fn save_all_plots_the_roots_output_ports_with_stable_ids() {
    let plan_id = SimulationPlanId::new();
    let mut nets = vec![
        output_test_net("0", true, NetClass::Ground, Some(PortDirection::Supply)),
        output_test_net("z_out", true, NetClass::Signal, Some(PortDirection::Out)),
        output_test_net("a_io", true, NetClass::Signal, Some(PortDirection::InOut)),
        output_test_net("mid", true, NetClass::Signal, None),
    ];
    nets.extend(
        (0..40).map(|index| output_test_net(&format!("net{index}"), false, NetClass::Signal, None)),
    );

    let occurrences = root_occurrence(nets);
    let select = || {
        effective_plan_saved_outputs(
            OutputSelectionMode::SaveAll,
            &[],
            &[],
            &occurrences,
            plan_id,
        )
        .expect("selection")
    };
    let first = select();
    let second = select();

    assert_eq!(
        first
            .iter()
            .map(|output| output.source_expression.as_str())
            .collect::<Vec<_>>(),
        vec!["V(z_out)", "V(a_io)"]
    );
    assert_eq!(
        first.iter().map(|output| output.id).collect::<Vec<_>>(),
        second.iter().map(|output| output.id).collect::<Vec<_>>()
    );
    assert!(
        first.iter().all(|output| {
            output.save && output.display_intent == SavedOutputDisplayIntent::Plot
        }),
        "each keeps every point and plots, so it streams while the run goes"
    );
}

#[test]
fn selected_only_invents_no_quantities() {
    let plan_id = SimulationPlanId::new();
    let occurrences = root_occurrence(vec![output_test_net(
        "out",
        true,
        NetClass::Signal,
        Some(PortDirection::Out),
    )]);
    let outputs = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        &[],
        &[],
        &occurrences,
        plan_id,
    )
    .expect("selection");
    assert!(outputs.is_empty());
}

/// A first run plots something: the output ports when the design has any,
/// else the nets the drawing names, else every node.
#[test]
fn save_all_plots_ports_else_named_nets_else_every_node() {
    let plan_id = SimulationPlanId::new();
    let plotted = |nets: Vec<DesignNet>| {
        effective_plan_saved_outputs(
            OutputSelectionMode::SaveAll,
            &[],
            &[],
            &root_occurrence(nets),
            plan_id,
        )
        .expect("selection")
        .into_iter()
        .map(|output| output.source_expression)
        .collect::<Vec<_>>()
    };
    let ground = || output_test_net("0", true, NetClass::Ground, None);

    assert_eq!(
        plotted(vec![
            ground(),
            output_test_net("out", true, NetClass::Signal, None),
            output_test_net("net1", false, NetClass::Signal, None),
        ]),
        vec!["V(out)"],
        "with no port, the named net"
    );
    assert_eq!(
        plotted(vec![
            ground(),
            output_test_net("net1", false, NetClass::Signal, None),
            output_test_net("net2", false, NetClass::Signal, None),
        ]),
        vec!["V(net1)", "V(net2)"],
        "with nothing named, every node"
    );
    assert_eq!(
        plotted(vec![
            ground(),
            output_test_net("vdd", true, NetClass::Supply, None),
            output_test_net("net1", false, NetClass::Signal, None),
        ]),
        vec!["V(net1)"],
        "a supply rail is named by its symbol, not plotted for it"
    );
}

/// A probe joins what Save all plots rather than replacing it, so a net
/// probed after a run does not take the other nets out of the next one. A net
/// asked for both ways is saved once, as the probe asked for it; a
/// Selected only plan still saves just what it asks for.
#[test]
fn a_probe_joins_what_save_all_plots_rather_than_replacing_it() {
    let plan_id = SimulationPlanId::new();
    let occurrences = root_occurrence(vec![
        output_test_net("out", true, NetClass::Signal, None),
        output_test_net("mid", true, NetClass::Signal, None),
    ]);
    let probe = SchematicProbe::new(
        1,
        rspice_design_model::primitives::Point::origin(),
        "V(out)",
        Some("V(out)".to_owned()),
    )
    .expect("probe marker");

    let outputs = effective_plan_saved_outputs(
        OutputSelectionMode::SaveAll,
        &[],
        std::slice::from_ref(&probe),
        &occurrences,
        plan_id,
    )
    .expect("selection");
    assert_eq!(
        outputs
            .iter()
            .map(|output| (output.source_expression.as_str(), output.origin))
            .collect::<Vec<_>>(),
        vec![
            ("V(out)", SavedOutputOrigin::SchematicProbe),
            ("V(mid)", SavedOutputOrigin::Automatic),
        ]
    );

    let outputs = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        &[],
        std::slice::from_ref(&probe),
        &occurrences,
        plan_id,
    )
    .expect("selection");
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].source_expression, "V(out)");
}

/// Save all plots the root's nets only: every node below it and every
/// part's current is a quantity the engine saves under its own name, so no
/// output stands in for one, and two instances of one master do not plot
/// one trace each per node.
#[test]
fn save_all_plots_the_root_and_leaves_every_level_to_the_engine() {
    let plan_id = SimulationPlanId::new();
    let device = |drawn: &str, written: &str| OccurrenceDevice {
        drawn: drawn.to_owned(),
        written: written.to_owned(),
    };
    let master_net = || vec![output_test_net("n1", true, NetClass::Signal, None)];
    let mut occurrences = root_occurrence(vec![output_test_net(
        "out",
        true,
        NetClass::Signal,
        Some(PortDirection::Out),
    )]);
    occurrences[0].devices = std::sync::Arc::new(vec![device("V1", "V1"), device("C4", "RC4")]);
    let mut block = instance_occurrence("/X1", master_net());
    block.devices = std::sync::Arc::new(vec![device("R1", "R1")]);
    occurrences.push(block);
    occurrences.push(instance_occurrence("/X2", master_net()));

    let outputs = effective_plan_saved_outputs(
        OutputSelectionMode::SaveAll,
        &[],
        &[],
        &occurrences,
        plan_id,
    )
    .expect("selection");
    assert_eq!(
        outputs
            .iter()
            .map(|output| (output.name.as_str(), output.source_expression.as_str()))
            .collect::<Vec<_>>(),
        vec![("V(out)", "V(out)")]
    );
}

#[test]
fn probe_owned_output_is_effective_only_while_enabled_marker_references_it() {
    let plan_id = SimulationPlanId::new();
    let output = SavedOutput::new(
        "V(out)",
        "V(out)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("probe output")
    .with_origin(SavedOutputOrigin::SchematicProbe);
    let mut probe = SchematicProbe::new(
        1,
        rspice_design_model::primitives::Point::origin(),
        "V(out)",
        Some("V(out)".to_owned()),
    )
    .expect("probe marker");
    probe.bind_saved_output(plan_id, output.id);

    let linked = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        std::slice::from_ref(&output),
        std::slice::from_ref(&probe),
        &[],
        plan_id,
    )
    .expect("linked selection");
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].display_intent, SavedOutputDisplayIntent::Plot);

    probe.plot_on_materialization = false;
    let browser_only = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        std::slice::from_ref(&output),
        std::slice::from_ref(&probe),
        &[],
        plan_id,
    )
    .expect("browser-only selection");
    assert_eq!(
        browser_only[0].display_intent,
        SavedOutputDisplayIntent::DataBrowserOnly
    );

    let mut rebound_row = output.clone();
    rebound_row.name = "V(other)".to_owned();
    rebound_row.source_expression = "V(other)".to_owned();
    let stale_binding = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        std::slice::from_ref(&rebound_row),
        std::slice::from_ref(&probe),
        &[],
        plan_id,
    )
    .expect("stale binding replacement");
    assert_eq!(stale_binding.len(), 1);
    assert_eq!(stale_binding[0].source_expression, "V(out)");
    assert_ne!(stale_binding[0].id, rebound_row.id);

    probe.enabled = false;
    let disabled = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        std::slice::from_ref(&output),
        std::slice::from_ref(&probe),
        &[],
        plan_id,
    )
    .expect("disabled selection");
    assert!(disabled.is_empty());

    probe.enabled = true;
    probe.bind_saved_output(SimulationPlanId::new(), output.id);
    let cross_plan = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        std::slice::from_ref(&output),
        std::slice::from_ref(&probe),
        &[],
        plan_id,
    )
    .expect("cross-plan probe selection");
    assert_eq!(cross_plan.len(), 1);
    assert_ne!(cross_plan[0].id, output.id);
    assert_eq!(cross_plan[0].source_expression, "V(out)");
    assert_eq!(cross_plan[0].origin, SavedOutputOrigin::SchematicProbe);

    let deleted = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        &[output],
        &[],
        &[],
        plan_id,
    )
    .expect("deleted marker selection");
    assert!(deleted.is_empty());
}

/// An occurrence is found by the name the engine knows it by, however the
/// design spells it, and the occurrences inside one are the run directly
/// below it: not itself, not theirs, and not a sibling's whose name begins
/// with its own.
#[test]
fn occurrences_are_found_by_engine_name_and_list_the_instances_inside() {
    let mut occurrences = root_occurrence(Vec::new());
    for path in [
        "/X10/X2",
        "/amp",
        "/X1/X3",
        "/X1",
        "/X1/X2/X4",
        "/X10",
        "/X1/X2",
    ] {
        occurrences.push(instance_occurrence(path, Vec::new()));
    }
    occurrences[1..].sort_by(|left, right| left.order().cmp(&right.order()));
    let at = |text: &str| {
        occurrence_at(&occurrences, &InstancePath::parse(text).expect("a path"))
            .map(|at| occurrences[at].occurrence().to_string())
    };
    assert_eq!(at("/").as_deref(), Some("/"));
    assert_eq!(at("/x10").as_deref(), Some("/X10"));
    assert_eq!(at("xamp").as_deref(), Some("/amp"));
    assert_eq!(at("x1.x2.x4").as_deref(), Some("/X1/X2/X4"));
    assert_eq!(at("/X2"), None);
    let inside = |text: &str| {
        let index = occurrence_at(&occurrences, &InstancePath::parse(text).expect("a path"))
            .expect("the occurrence is listed");
        occurrences_inside(&occurrences, index)
            .iter()
            .map(|inside| inside.occurrence().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(inside("/"), ["/X1", "/X10", "/amp"]);
    assert_eq!(inside("/X1"), ["/X1/X2", "/X1/X3"]);
    assert_eq!(inside("/X10"), ["/X10/X2"]);
    assert_eq!(inside("/X1/X2"), ["/X1/X2/X4"]);
    assert!(inside("/X1/X3").is_empty());
}

/// An output's node is looked for where its path says it is and its current's
/// part among the parts there that carry one; what the design lacks is said
/// the way the output's row says it.
#[test]
fn a_name_the_design_lacks_is_said_and_one_it_holds_is_not() {
    let device = |drawn: &str, written: &str| OccurrenceDevice {
        drawn: drawn.to_owned(),
        written: written.to_owned(),
    };
    let mut occurrences = root_occurrence(vec![
        output_test_net("0", true, NetClass::Ground, None),
        output_test_net("in", true, NetClass::Signal, None),
        output_test_net("OUT", true, NetClass::Signal, None),
    ]);
    occurrences[0].devices = std::sync::Arc::new(vec![device("C4", "RC4")]);
    let mut block = instance_occurrence(
        "/X1",
        vec![output_test_net("n1", true, NetClass::Signal, None)],
    );
    block.devices = std::sync::Arc::new(vec![device("R1", "R1")]);
    occurrences.push(block);
    let unknown = |expression: &str| {
        let output = SavedOutput::new(
            "probe",
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("a valid output");
        unknown_signal(&output, &occurrences, "ota2s")
    };

    for held in [
        "V(out)",
        "V(in,0)",
        "V(x1.n1)",
        "V(/X1/n1)",
        "I(C4)",
        "I(RC4)",
        "I(x1.r1)",
    ] {
        assert_eq!(unknown(held), None, "{held} is the design's");
    }
    assert_eq!(unknown("db(V(out)/V(in))"), None);
    assert_eq!(unknown("V(outt)").as_deref(), Some("No net outt in ota2s"));
    assert_eq!(
        unknown("V(x1.n2)").as_deref(),
        Some("No net x1.n2 in ota2s")
    );
    assert_eq!(unknown("I(R9)").as_deref(), Some("No part R9 in ota2s"));
    assert_eq!(
        unknown("db(V(outt)/V(in))").as_deref(),
        Some("No net outt in ota2s")
    );
    assert!(
        unknown("V(x9.n1)").is_some_and(|reason| reason.starts_with("No instance ")),
        "an instance the design lacks is said"
    );
}

/// An output naming a part, or a node inside an instance, that the author
/// left out of simulation says so rather than that the design lacks it.
#[test]
fn a_name_left_out_of_simulation_is_said_to_be() {
    let device = |drawn: &str, written: &str| OccurrenceDevice {
        drawn: drawn.to_owned(),
        written: written.to_owned(),
    };
    let mut occurrences = root_occurrence(vec![
        output_test_net("0", true, NetClass::Ground, None),
        output_test_net("out", true, NetClass::Signal, None),
    ]);
    occurrences[0].left_out = std::sync::Arc::new(vec![
        device("R2", "R2"),
        device("C4", "RC4"),
        device("X1", "X1"),
    ]);
    let unknown = |expression: &str| {
        let output = SavedOutput::new(
            "probe",
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("a valid output");
        unknown_signal(&output, &occurrences, "top")
    };

    assert_eq!(
        unknown("I(R2)").as_deref(),
        Some("Part R2 is excluded from simulation")
    );
    assert_eq!(
        unknown("I(RC4)").as_deref(),
        Some("Part RC4 is excluded from simulation")
    );
    assert_eq!(
        unknown("V(x1.n1)").as_deref(),
        Some("Instance /x1 is excluded from simulation")
    );
    assert_eq!(unknown("I(R9)").as_deref(), Some("No part R9 in top"));
    assert_eq!(unknown("V(out)"), None);
}

/// A net two labels name carries one of them. An output that asks for it by
/// the other reads the same net, keeping the name it was given, and is not
/// said to name a net the design lacks.
#[test]
fn an_output_reads_a_net_by_any_name_written_on_it() {
    let net = |name: &str, other: &str| DesignNet {
        other_names: vec![other.to_owned()],
        ..output_test_net(name, true, NetClass::Signal, None)
    };
    let mut occurrences = root_occurrence(vec![net("VDDA", "vddd"), net("mid", "tap")]);
    occurrences.push(instance_occurrence("/X1", vec![net("n1", "sense")]));
    let output = SavedOutput::new(
        "Ripple",
        "db(V(VDDD)/V(tap)) - V(x1.sense)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output");

    assert_eq!(unknown_signal(&output, &occurrences, "top"), None);
    let outputs = effective_plan_saved_outputs(
        OutputSelectionMode::ExplicitOnly,
        &[output],
        &[],
        &occurrences,
        SimulationPlanId::new(),
    )
    .expect("outputs");
    assert_eq!(outputs[0].name, "Ripple");
    assert_eq!(
        outputs[0].source_expression,
        "db(V(VDDA)/V(mid)) - V(x1.n1)"
    );
}
