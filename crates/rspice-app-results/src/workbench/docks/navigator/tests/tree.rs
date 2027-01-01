//! Hierarchical names, the glob, and the instance tree they build.

use super::super::results_tree::{
    BrowserQuery, ModuleLeaf, SignalKind, TreeItem, build_tree, hierarchical_path,
    is_generated_node, leaf_inside, module_leaf, split_hierarchy,
};

#[test]
fn a_hierarchical_name_splits_at_its_instances() {
    let split = split_hierarchy("V(x1.x2.out)");
    assert_eq!(split.instances, ["x1", "x2"]);
    assert_eq!(split.leaf, "V(out)");
    let split = split_hierarchy("I(X1:V1)");
    assert_eq!(split.instances, ["X1"]);
    assert_eq!(split.leaf, "I(V1)");
    // Top-level, differential, device parameters and bus ranges stay whole.
    for whole in ["V(out)", "V(a.b,c)", "@m1[id]", "b[7:0]", "V(x1.)", "time"] {
        let split = split_hierarchy(whole);
        assert!(split.instances.is_empty(), "{whole} split as {split:?}");
        assert_eq!(split.leaf, whole);
    }
    let split = split_hierarchy("xsar.bits[7:0]");
    assert_eq!(split.instances, ["xsar"]);
    assert_eq!(split.leaf, "bits[7:0]");
    assert_eq!(hierarchical_path("D(xsar.q)"), "xsar.q");
    assert_eq!(hierarchical_path("V(a,b)"), "V(a,b)");
}

/// A name inside an instance says what it is by the separator before its
/// last segment and the function around it, as the engine spells them: a
/// port's current `I(X1:out)`, a module's variable `X1:vdiff`, a node
/// `V(X1.mid)`. A device's current inside a subcircuit, a top-level name and
/// a device parameter are none of these.
#[test]
fn a_name_inside_an_instance_says_what_it_is() {
    assert_eq!(module_leaf("I(X1:out)"), Some(ModuleLeaf::PortCurrent));
    assert_eq!(module_leaf("X1:vdiff"), Some(ModuleLeaf::Variable));
    assert_eq!(module_leaf("x1.x2:gm"), Some(ModuleLeaf::Variable));
    assert_eq!(module_leaf("V(X1.mid)"), Some(ModuleLeaf::Node));
    for none in [
        "V(out)", "I(V1)", "I(X1.V1)", "X1.mid", "@x1[ip]", "time", "b[7:0]",
    ] {
        assert_eq!(module_leaf(none), None, "{none}");
    }
    assert_eq!(leaf_inside(&split_hierarchy("I(X1:out)").leaf), "out");
    assert_eq!(leaf_inside(&split_hierarchy("V(X1.mid)").leaf), "mid");
    assert_eq!(leaf_inside(&split_hierarchy("X1:vdiff").leaf), "vdiff");
    assert_eq!(leaf_inside(&split_hierarchy("D(xtb.clk)").leaf), "clk");
}

/// A node the simulator generated has a path segment beginning `__`, as the
/// engine names a device's internal nodes and inserted elements; a design's
/// own names, and a double underscore inside a segment, are not generated.
#[test]
fn a_generated_node_is_named_by_a_segment_the_engine_prefixes() {
    for generated in [
        "V(xldo.MP.__gint)",
        "I(xldo.MP.__rg)",
        "V(m1.__body.internal)",
        "x1:__dint",
        "V(__int1)",
        "|V(D1.__aint)|",
        "phase(V(D1.__aint) 2f1/F1)",
    ] {
        assert!(is_generated_node(generated), "{generated}");
    }
    for design in [
        "V(xldo.FB)",
        "V(out)",
        "I(X1.V1)",
        "D(xtb.ok__event_0)",
        "V(a_b)",
        "V(__a,b)",
        "@m1[__id]",
        "xsar.bits[7:0]",
        "|V(out__a)|",
    ] {
        assert!(!is_generated_node(design), "{design}");
    }
}

#[test]
fn exact_signal_filter_treats_brackets_as_name_characters() {
    for name in ["data[3]", "u.g[2].data[3:0]", "u.mem[7]", r"\a?b*", "X[3]"] {
        let full = format!("D({name})");
        for raw in [name, &full] {
            let query = BrowserQuery::parse(&format!("\"{raw}\""));
            assert!(query.matches_name(&full));
            assert!(!query.matches_word(name));
            assert!(!query.matches_name(&format!("D(top.{name})")));
        }
    }
    let bit = BrowserQuery::parse(" \"data[3]\" ");
    assert!(!bit.matches_name("D(data3)"));
    assert!(!bit.matches_name("D(DATA[3])"));
    assert!(bit.matches_name("D(data[3])"));
    assert!(BrowserQuery::parse("data[3]").matches_name("D(data3)"));
    assert!(!BrowserQuery::parse("\"V(out)\"").matches_name("I(out)"));
}

#[test]
fn a_glob_matches_whole_names_without_regard_to_case() {
    let glob = |pattern: &str| BrowserQuery::parse(pattern);
    assert!(matches!(glob("x1.*"), BrowserQuery::Glob(_)));
    assert!(glob("x1.*").matches_name("V(x1.out)"));
    assert!(glob("X1.*").matches_name("V(x1.x2.out)"));
    assert!(!glob("x1.*").matches_name("V(x10out)"));
    assert!(!glob("x1.*").matches_name("V(out)"));
    assert!(glob("V(*)").matches_name("V(out)"));
    assert!(!glob("V(*)").matches_name("I(V1)"));
    assert!(glob("*out").matches_name("V(x1.out)"));
    assert!(!glob("out*").matches_name("V(x1.out)"));
    assert!(glob("b?").matches_name("D(b7)"));
    assert!(!glob("b?").matches_name("D(b10)"));
    assert!(glob("b[0-3]").matches_name("D(b2)"));
    assert!(!glob("b[0-3]").matches_name("D(b5)"));
    assert!(glob("b[!0-3]").matches_name("D(b5)"));
    assert!(glob("*[ab]*").matches_name("V(cab)"));
    // A pattern names signals; it is never a word to find in a label.
    assert!(!glob("tran*").matches_word("TRAN"));
    // Plain text is found anywhere, in names and words alike.
    let text = BrowserQuery::parse(" Out ");
    assert!(text.matches_name("V(x1.out)"));
    assert!(text.matches_word("output stage"));
    assert!(BrowserQuery::parse("   ").is_empty());
    // Stars never make matching exponential.
    let many = glob("*a*a*a*a*a*a*a*a*b");
    assert!(!many.matches_name(&"a".repeat(64)));
}

#[test]
fn the_tree_groups_quantities_under_their_instances_in_retained_order() {
    let names = [
        "V(out)",
        "V(x1.a)",
        "I(X1.V1)",
        "V(x1.x2.b)",
        "V(x3.c)",
        "V(in)",
    ];
    let tree = build_tree(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| (TreeItem::Signal(index), *name)),
    );
    assert_eq!(tree.count, 6);
    assert_eq!(tree.items, [TreeItem::Signal(0), TreeItem::Signal(5)]);
    let instances = tree
        .children
        .iter()
        .map(|child| (child.name.as_str(), child.count))
        .collect::<Vec<_>>();
    assert_eq!(instances, [("x1", 3), ("x3", 1)]);
    let x1 = &tree.children[0];
    assert_eq!(x1.items, [TreeItem::Signal(1), TreeItem::Signal(2)]);
    assert_eq!(x1.children[0].path, "x1.x2");
    assert_eq!(x1.children[0].key, "x1.x2");
    assert_eq!(
        tree.leaves(),
        [3, 1, 2, 4, 0, 5].map(TreeItem::Signal),
        "instances list before the quantities at their own level"
    );
}

#[test]
fn a_level_lists_by_kind_then_by_name_with_numbers_counted() {
    let names = [
        "V(x1.l10)",
        "I(x1.r1)",
        "V(x1.l2)",
        "D(x1.q)",
        "V(x1.m10.g)",
        "V(x1.m2.g)",
    ];
    let mut tree = build_tree(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| (TreeItem::Signal(index), *name)),
    );
    tree.sort(&|item| {
        let TreeItem::Signal(index) = item else {
            panic!("signals only")
        };
        let name = names[index];
        let kind = match &name[..2] {
            "I(" => SignalKind::Current,
            "D(" => SignalKind::Digital,
            _ => SignalKind::Voltage,
        };
        (kind.rank(), split_hierarchy(name).leaf)
    });
    let x1 = &tree.children[0];
    let instances = x1
        .children
        .iter()
        .map(|child| child.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(instances, ["m2", "m10"]);
    assert_eq!(x1.items, [2, 0, 1, 3].map(TreeItem::Signal));
}

/// A nested DC sweep's members of one quantity list in the order the sweep
/// stepped them, point 10 after point 9, whatever values their sources held:
/// negative, fractional or falling.
#[test]
fn nested_dc_members_list_in_point_order() {
    let two = (1..=12)
        .map(|point| format!("V(OUT) [V2={}; point {point}]", 1.5 - 0.25 * point as f64))
        .rev();
    let three = (1..=12).map(|point| {
        let member = point - 1;
        format!(
            "I(V1) [V2={}, V3={}; point {point}]",
            member % 3,
            member / 3
        )
    });
    let mut names = two.chain(three).collect::<Vec<_>>();
    names.reverse();
    names.push("V(A)".to_owned());
    let mut tree = build_tree(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| (TreeItem::Signal(index), name.as_str())),
    );
    tree.sort(&|item| {
        let TreeItem::Signal(index) = item else {
            panic!("signals only")
        };
        (0, names[index].clone())
    });
    let listed = tree
        .items
        .iter()
        .map(|item| {
            let TreeItem::Signal(index) = item else {
                panic!("signals only")
            };
            names[*index].as_str()
        })
        .collect::<Vec<_>>();
    let points = |quantity: &str| {
        listed
            .iter()
            .filter(|name| name.starts_with(quantity))
            .map(|name| {
                let point = name.rsplit_once("; point ").unwrap().1;
                point.trim_end_matches(']').parse::<usize>().unwrap()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(points("V(OUT) ["), (1..=12).collect::<Vec<_>>());
    assert_eq!(points("I(V1) ["), (1..=12).collect::<Vec<_>>());
    assert_eq!(listed[0], "I(V1) [V2=0, V3=0; point 1]");
    assert_eq!(listed[12], "V(A)");
    assert_eq!(listed[13], "V(OUT) [V2=1.25; point 1]");
}

#[test]
fn an_instance_takes_the_spelling_the_design_wrote() {
    // A converter's endpoint comes back in SPICE's capitals; the testbench's
    // own variables keep the deck's spelling. A design written in capitals
    // keeps them.
    let names = ["XTB.OK__EVENT_0", "xtb.pass", "V(X1.A)", "V(X1.B)"];
    let tree = build_tree(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| (TreeItem::Signal(index), *name)),
    );
    let instances = tree
        .children
        .iter()
        .map(|child| (child.name.as_str(), child.path.as_str(), child.count))
        .collect::<Vec<_>>();
    assert_eq!(instances, [("xtb", "xtb", 2), ("X1", "X1", 2)]);
}

#[test]
fn every_row_states_its_kind() {
    assert_eq!(SignalKind::of_waveform("V(out)", "Voltage").glyph(), "V");
    assert_eq!(SignalKind::of_waveform("I(V1)", "Current").glyph(), "I");
    assert_eq!(SignalKind::of_waveform("D(x1.q)", "Voltage").glyph(), "D");
    assert_eq!(SignalKind::of_waveform("E(vref)", "Quantity").glyph(), "R");
    assert_eq!(SignalKind::of_waveform("VP(out)", "Phase").glyph(), "°");
    assert_eq!(
        SignalKind::of_waveform("Re(Loop Gain)", "Ratio").glyph(),
        "÷"
    );
    assert_eq!(SignalKind::Bus.label(), "Digital bus");
}

/// A part of one signal lists with that signal; a name of several lists by
/// its own kind.
#[test]
fn a_part_of_a_signal_lists_with_the_signal() {
    for (name, label, kind) in [
        ("V(out)*I(R1)", "Power", SignalKind::Other("P")),
        ("V(out)/V(in)", "Ratio", SignalKind::Other("÷")),
        ("|V(out) 2f1/F1|", "Ratio", SignalKind::Voltage),
        ("I(V1) THD", "Ratio", SignalKind::Current),
        ("phase(I(V1))", "Current phase", SignalKind::Current),
    ] {
        assert_eq!(SignalKind::listed_with(name, label), kind, "{name}");
    }
    assert_eq!(
        SignalKind::of_waveform("phase(I(V1))", "Current phase").glyph(),
        "°"
    );
}
