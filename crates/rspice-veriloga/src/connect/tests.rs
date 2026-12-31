//! Tests for clause 7 discipline resolution and connect module planning.
//!
//! Where Verilog-AMS LRM 2.4 states an answer — Figures 7-2 and 7-3 name the
//! discipline each of four interconnects resolves to, section 7.7.2.1 works
//! two `resolveto` examples through — the test reproduces the standard's own
//! topology and asserts the standard's own answer. Those are the tests that
//! can tell a wrong implementation from a right one; the rest pin decisions
//! this compiler made where the standard left room.

use super::*;
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::semantic::SemanticAnalyzer;
use crate::source::SourceId;

fn parse(source: &str) -> SourceFile {
    let tokens = Lexer::new(source, SourceId::new(0))
        .collect_tokens()
        .unwrap_or_else(|error| panic!("lexes: {error}"));
    Parser::new(&tokens)
        .parse()
        .unwrap_or_else(|error| panic!("parses: {error}"))
}

/// The discipline database every test resolves against: the standard set plus
/// the logic families the LRM's figures name.
fn db() -> DisciplineDb {
    let mut db = DisciplineDb::with_standard();
    for name in [
        "cmos1",
        "cmos2",
        "cmos3",
        "cmos4",
        "ttl",
        "ddiscrete",
        "logic18",
        "logic32",
    ] {
        db.add_discipline(crate::disciplines::Discipline::builtin(
            name,
            Domain::Discrete,
            None,
            None,
        ));
    }
    db
}

fn table(source: &str) -> ConnectRuleTable {
    build_connect_rule_table(&parse(source), &db())
        .unwrap_or_else(|error| panic!("connect rules build: {error}"))
}

#[test]
fn supply_overrides_resolve_exact_names_before_legacy_case_folding() {
    let rules = |ports: &str, parameters: &str, bindings: &str| {
        let text = format!(
            "connectmodule drive(d,a,{ports});
             input d; logic d; output a; electrical a;
             inout {ports}; electrical {ports}; {parameters}
             endmodule
             connectrules selected; connect drive #({bindings}); endconnectrules"
        );
        build_connect_rule_table(&parse(&text), &db())
    };
    let single = rules("rail", "", ".RAIL(vdd)").unwrap();
    assert_eq!(
        single.insertions()[0].supply_port_net("rail").as_deref(),
        Some("vdd")
    );

    let exact = rules("rail", "parameter real RAIL=1;", ".rail(vdd),.RAIL(1.5)").unwrap();
    let rule = &exact.insertions()[0];
    assert_eq!(rule.supply_port_net("rail").as_deref(), Some("vdd"));
    assert_eq!(rule.numeric_parameters().unwrap(), [("RAIL".into(), 1.5)]);

    for bindings in [".rail(vdd),.rail(0)", ".RAIL(vdd),.rail(vdd)"] {
        let err = rules("rail", "", bindings).unwrap_err();
        let ConnectError::DuplicateConnectDeclaration { first, second, .. } = err else {
            panic!("expected duplicate binding, got {err}");
        };
        assert!(first.start < second.start);
    }
    let err = rules("rail,RAIL", "", ".Rail(vdd)").unwrap_err();
    assert!(
        err.to_string().contains("ambiguous") && err.span().is_some(),
        "{err}"
    );
}

#[test]
fn connect_parameters_use_declared_types_and_parameter_order() {
    let bind = |args: &str| {
        let source = format!(
            "connectmodule drive(input logic d, output electrical a);
             localparam real private_level=0;
             parameter real gain=1;
             parameter mask=1;
             aliasparam g=gain;
             endmodule
             connectrules chosen; connect drive #({args}); endconnectrules"
        );
        let table = build_connect_rule_table(&parse(&source), &db()).unwrap();
        table.insertions()[0].bound_parameters().map(|p| p.to_vec())
    };
    for args in [
        "-2'd1, 4'b0011",
        ".gain(2'd0 - 2'd1), .mask(4'b0011)",
        ".g(-2'd1), .mask(4'b0011)",
    ] {
        let values = bind(args).unwrap();
        assert_eq!(values[0].name, "gain");
        assert_eq!(values[0].value, 3.0, "{args}");
        assert_eq!(values[1].integral_literal().as_deref(), Some("4'b0011"));
    }
    assert_eq!(bind("-2'sd1").unwrap()[0].value, -1.0);
    for args in [
        ".g(1), .gain(2)",
        "1,2,3",
        ".mask(4'bx0z0)",
        ".gain(outside)",
    ] {
        let error = bind(args).unwrap_err();
        assert!(error.span().is_some(), "{args}: {error}");
    }
}

/// The two connect modules of the LRM's section 7.8 example, verbatim apart
/// from the behavioural bodies, which selection never reads.
const LRM_CONNECT_MODULES: &str = "\
connectmodule elect_to_logic(el, cm);
    input el;
    output cm;
    electrical el;
    ddiscrete cm;
endmodule
connectmodule logic_to_elect(cm, el);
    input cm;
    output el;
    ddiscrete cm;
    electrical el;
endmodule
";

// ---------------------------------------------------------------------------
// Grammar — section 7.7, Syntax 7-5 through 7-7
// ---------------------------------------------------------------------------

#[test]
fn a_connectrules_block_reads_both_forms_of_connect_statement() {
    let source = parse(
        "\
connectrules mixedsignal;
    connect elect_to_logic;
    connect logic_to_elect split #(.vcc(3.3));
    connect cmos3, cmos4 resolveto cmos3;
    connect cmos1, cmos2, cmos3 resolveto exclude;
endconnectrules
",
    );
    let Some(Item::ConnectRules(block)) = source.items.first() else {
        panic!("the file holds one connectrules block");
    };
    assert_eq!(block.name, "mixedsignal");
    assert_eq!(block.items.len(), 4);

    let ConnectRulesItem::Insertion(second) = &block.items[1] else {
        panic!("the second item is an insertion statement");
    };
    assert_eq!(second.connect_module, "logic_to_elect");
    assert_eq!(second.mode, Some(ConnectMode::Split));
    assert_eq!(second.parameters.len(), 1);
    assert_eq!(second.parameters[0].name.as_deref(), Some("vcc"));

    let ConnectRulesItem::Resolution(third) = &block.items[2] else {
        panic!("the third item is a resolution statement");
    };
    assert_eq!(third.disciplines, ["cmos3", "cmos4"]);
    assert!(matches!(
        &third.target,
        ConnectResolveTarget::Discipline(name) if name == "cmos3"
    ));

    let ConnectRulesItem::Resolution(fourth) = &block.items[3] else {
        panic!("the fourth item is a resolution statement");
    };
    assert!(matches!(fourth.target, ConnectResolveTarget::Exclude));
}

#[test]
fn a_resolveto_list_may_be_written_with_spaces_as_the_figures_write_it() {
    // Figures 7-2 through 7-5 write `connect cmos3 cmos4 resolveto cmos3;`
    // while grammar A.1.8 separates the list with commas. Both are read.
    let source = parse(
        "\
connectrules figures;
    connect cmos3 cmos4 resolveto cmos3;
endconnectrules
",
    );
    let Some(Item::ConnectRules(block)) = source.items.first() else {
        panic!("the file holds one connectrules block");
    };
    let ConnectRulesItem::Resolution(rule) = &block.items[0] else {
        panic!("a resolution statement");
    };
    assert_eq!(rule.disciplines, ["cmos3", "cmos4"]);
}

#[test]
fn a_connectmodule_parses_as_a_module_and_is_no_longer_refused() {
    let source = parse(LRM_CONNECT_MODULES);
    assert_eq!(source.items.len(), 2);
    let Some(Item::ConnectModule(module)) = source.items.first() else {
        panic!("a connectmodule item");
    };
    assert_eq!(module.name, "elect_to_logic");
    assert_eq!(module.ports.len(), 2);
}

#[test]
fn port_override_directions_reach_the_rule() {
    // Section 7.7.1: "the specified directions are used to define the type of
    // connect module". `bidir` is declared unidirectional and made
    // bidirectional by the statement.
    let source = format!(
        "{LRM_CONNECT_MODULES}\
connectrules example;
    connect elect_to_logic inout electrical, inout ddiscrete;
endconnectrules
"
    );
    let table = table(&source);
    assert_eq!(table.insertions().len(), 1);
    assert_eq!(
        table.insertions()[0].direction,
        ConnectDirection::Bidirectional
    );
}

#[test]
fn a_port_override_naming_two_disciplines_of_one_domain_is_refused() {
    let source = format!(
        "{LRM_CONNECT_MODULES}\
connectrules bad;
    connect elect_to_logic cmos1, ddiscrete;
endconnectrules
"
    );
    let error = build_connect_rule_table(&parse(&source), &db())
        .expect_err("two discrete disciplines is not a mixed pair");
    assert!(
        matches!(error, ConnectError::RuleDomains { .. }),
        "got {error}"
    );
}

#[test]
fn a_connect_statement_naming_an_undeclared_module_is_refused() {
    let source = "\
connectrules bad;
    connect nowhere;
endconnectrules
";
    let error = build_connect_rule_table(&parse(source), &db())
        .expect_err("a connect statement must name a declared connectmodule");
    assert!(
        matches!(error, ConnectError::UnknownConnectModule { ref name, .. } if name == "nowhere"),
        "got {error}"
    );
}

#[test]
fn a_connectmodule_bridging_one_domain_twice_is_refused() {
    let source = "\
connectmodule not_a_bridge(a, b);
    input a;
    output b;
    electrical a;
    electrical b;
endmodule
connectrules bad;
    connect not_a_bridge;
endconnectrules
";
    let error = build_connect_rule_table(&parse(source), &db())
        .expect_err("section 7.8 requires one discrete and one continuous port");
    assert!(
        matches!(error, ConnectError::ConnectModuleDomains { .. }),
        "got {error}"
    );
}

#[test]
fn a_connectmodule_outside_table_7_2_is_refused() {
    let source = "\
connectmodule two_inputs(el, cm);
    input el;
    input cm;
    electrical el;
    ddiscrete cm;
endmodule
connectrules bad;
    connect two_inputs;
endconnectrules
";
    let error = build_connect_rule_table(&parse(source), &db())
        .expect_err("Table 7-2 admits three direction combinations, and this is not one");
    assert!(
        matches!(error, ConnectError::ConnectModuleDirections { .. }),
        "got {error}"
    );
}

// ---------------------------------------------------------------------------
// Compatibility — section 3.11.1
// ---------------------------------------------------------------------------

#[test]
fn discipline_compatibility_follows_section_3_11_1() {
    let db = db();
    // Self Rule.
    assert!(disciplines_compatible(&db, "electrical", "electrical"));
    // Domain Incompatibility Rule.
    assert!(!disciplines_compatible(&db, "electrical", "ddiscrete"));
    // Natureless Discipline Rule: `ddiscrete` and `cmos1` both declare no
    // nature, so they are compatible with every discipline of their domain.
    assert!(disciplines_compatible(&db, "ddiscrete", "cmos1"));
    // Potential Incompatibility Rule: voltage and temperature are different
    // natures with different units.
    assert!(!disciplines_compatible(&db, "electrical", "thermal"));
    // Non-Existent Binding Rule: `voltage` declares a potential and no flow,
    // and its potential is `electrical`'s.
    assert!(disciplines_compatible(&db, "electrical", "voltage"));
}

// ---------------------------------------------------------------------------
// Resolution — section 7.4.4.1 and Annex F.2.1, against the LRM's Figure 7-3
// ---------------------------------------------------------------------------

/// The LRM's Figure 7-3 hierarchy, as a signal.
///
/// ```text
/// NetD ─┬─ NetA ─┬─ cmos1 (blk1)
///       │        ├─ cmos2 (blk2)
///       │        └─ NetB ─┬─ cmos3 (blk3)
///       │                 └─ cmos4 (blk4)
///       └─ NetC ─┬─ cmos2      (blk2)
///                └─ electrical (ablk)
/// ```
fn figure_7_3() -> (Signal, usize, usize, usize, usize) {
    let mut signal = Signal::default();
    let cmos3 = signal.push(NetSegment::new("blk3_out").declared("cmos3"));
    let cmos4 = signal.push(NetSegment::new("blk4_out").declared("cmos4"));
    let net_b = signal.push(
        NetSegment::new("NetB")
            .with_child(PortLink::new(cmos3, PortDirection::Output, "blk3", "out"))
            .with_child(PortLink::new(cmos4, PortDirection::Output, "blk4", "out")),
    );
    let cmos1 = signal.push(NetSegment::new("blk1_out").declared("cmos1"));
    let cmos2a = signal.push(NetSegment::new("blk2_out").declared("cmos2"));
    let net_a = signal.push(
        NetSegment::new("NetA")
            .with_child(PortLink::new(cmos1, PortDirection::Output, "blk1", "out"))
            .with_child(PortLink::new(cmos2a, PortDirection::Output, "blk2", "out"))
            .with_child(PortLink::new(
                net_b,
                PortDirection::Output,
                "twoblks",
                "out",
            )),
    );
    let cmos2b = signal.push(NetSegment::new("mix_blk2_out").declared("cmos2"));
    let electrical = signal.push(NetSegment::new("ablk_out").declared("electrical"));
    let net_c = signal.push(
        NetSegment::new("NetC")
            .with_child(PortLink::new(cmos2b, PortDirection::Output, "blk2", "out"))
            .with_child(PortLink::new(
                electrical,
                PortDirection::Output,
                "ablk",
                "out",
            )),
    );
    let net_d = signal.push(
        NetSegment::new("NetD")
            .with_child(PortLink::new(
                net_a,
                PortDirection::Output,
                "digital_blk",
                "out",
            ))
            .with_child(PortLink::new(net_c, PortDirection::Output, "mix", "out")),
    );
    (signal, net_a, net_b, net_c, net_d)
}

const FIGURE_7_3_RULES: &str = "\
connectrules figure_7_3;
    connect cmos3, cmos4 resolveto cmos3;
    connect cmos1, cmos2, cmos3 resolveto cmos1;
endconnectrules
";

#[test]
fn basic_resolution_reproduces_the_disciplines_figure_7_3_states() {
    let (signal, net_a, net_b, net_c, net_d) = figure_7_3();
    let resolved = resolve_disciplines(
        &signal,
        &table(FIGURE_7_3_RULES),
        &db(),
        None,
        ResolutionMode::Basic,
    )
    .expect("Figure 7-3 resolves");

    // "NetB resolves to cmos3 based on the first resolveto connect statement."
    assert_eq!(resolved.discipline(net_b), Some("cmos3"));
    // "NetA resolves to cmos1 based on the second resolveto connect statement."
    assert_eq!(resolved.discipline(net_a), Some("cmos1"));
    // "NetC resolves to electrical based on continuous (electrical) winning
    //  over discrete (cmos2)."
    assert_eq!(resolved.discipline(net_c), Some("electrical"));
    // "NetD resolves to electrical based on continuous (electrical) winning
    //  over discrete (cmos1)."
    assert_eq!(resolved.discipline(net_d), Some("electrical"));
}

#[test]
fn a_declared_interconnect_coerces_resolution_as_section_7_4_4_3_case_2_says() {
    // Case 2 of section 7.4.4.3: "NetA is declared as cmos1 (the others are
    // undeclared). discipline resolution basic: NetA stays cmos1, NetB is
    // assigned cmos3, and NetC and NetD become electrical."
    let (mut signal, net_a, net_b, net_c, net_d) = figure_7_3();
    signal.segments[net_a].declared = Some("cmos1".into());
    let resolved = resolve_disciplines(
        &signal,
        &table(FIGURE_7_3_RULES),
        &db(),
        None,
        ResolutionMode::Basic,
    )
    .expect("the coerced signal resolves");

    assert_eq!(resolved.discipline(net_a), Some("cmos1"));
    assert_eq!(resolved.discipline(net_b), Some("cmos3"));
    assert_eq!(resolved.discipline(net_c), Some("electrical"));
    assert_eq!(resolved.discipline(net_d), Some("electrical"));
}

#[test]
fn a_default_discipline_fills_a_net_with_no_declared_children() {
    // Annex F.2.1 step 4b: "If there are no disciplines in the list apply any
    // `default_discipline` directives to the net, provided their domain is the
    // same as the domain of the net."
    let mut signal = Signal::default();
    let leaf = signal.push(NetSegment::new("leaf"));
    let root = signal.push(NetSegment::new("top").with_child(PortLink::new(
        leaf,
        PortDirection::Output,
        "u1",
        "out",
    )));
    let resolved = resolve_disciplines(
        &signal,
        &ConnectRuleTable::default(),
        &db(),
        Some("ddiscrete"),
        ResolutionMode::Basic,
    )
    .expect("the default applies");
    assert_eq!(resolved.discipline(leaf), Some("ddiscrete"));
    assert_eq!(resolved.discipline(root), Some("ddiscrete"));
}

#[test]
fn a_continuous_default_discipline_is_not_applied_to_a_discrete_net() {
    // The same clause's proviso, the other way round: a continuous default has
    // no business on a net the traversal decided is discrete.
    let mut signal = Signal::default();
    let leaf = signal.push(NetSegment::new("leaf").digital_behavioral());
    let resolved = resolve_disciplines(
        &signal,
        &ConnectRuleTable::default(),
        &db(),
        Some("electrical"),
        ResolutionMode::Basic,
    )
    .expect("an unresolved net with no mixed port is legal");
    assert_eq!(resolved.discipline(leaf), None);
    assert_eq!(resolved.domain(leaf), Some(Domain::Discrete));
}

#[test]
fn resolveto_matching_follows_section_7_7_2_1_example_1() {
    // "connect x,y,a resolveto a; connect x,y resolveto x;" gives:
    //   x,y   -> x      (exact match on the second rule)
    //   x,y,a -> a      (exact match on the first)
    //   y,a   -> a      (no exact fit; the first rule's subset is the fit)
    let mut db = db();
    for name in ["x", "y", "a"] {
        db.add_discipline(crate::disciplines::Discipline::builtin(
            name,
            Domain::Discrete,
            None,
            None,
        ));
    }
    let table = build_connect_rule_table(
        &parse(
            "\
connectrules example1;
    connect x, y, a resolveto a;
    connect x, y resolveto x;
endconnectrules
",
        ),
        &db,
    )
    .expect("the rules build");

    let resolve = |names: &[&str]| {
        let mut warnings = Vec::new();
        let found: BTreeSet<SmolStr> = names.iter().map(|name| SmolStr::from(*name)).collect();
        table
            .resolve_list(&found, "net", &mut warnings)
            .expect("no exclusion")
    };
    assert_eq!(resolve(&["x", "y"]).as_deref(), Some("x"));
    assert_eq!(resolve(&["x", "y", "a"]).as_deref(), Some("a"));
    assert_eq!(resolve(&["y", "a"]).as_deref(), Some("a"));
}

#[test]
fn two_rules_matching_one_list_warn_and_take_the_first() {
    // Section 7.7.2.1 Example 2: "disciplines x,y,a would resolve to
    // discipline y with a warning."
    let mut db = db();
    for name in ["x", "y", "a", "b"] {
        db.add_discipline(crate::disciplines::Discipline::builtin(
            name,
            Domain::Discrete,
            None,
            None,
        ));
    }
    let table = build_connect_rule_table(
        &parse(
            "\
connectrules example2;
    connect x, y, a resolveto y;
    connect x, y, a resolveto a;
    connect x, y, b resolveto b;
endconnectrules
",
        ),
        &db,
    )
    .expect("the rules build");

    let resolve = |names: &[&str]| {
        let mut warnings = Vec::new();
        let found: BTreeSet<SmolStr> = names.iter().map(|name| SmolStr::from(*name)).collect();
        let resolved = table
            .resolve_list(&found, "net", &mut warnings)
            .expect("no exclusion");
        (resolved, warnings.len())
    };

    // "disciplines x,y would resolve to discipline y with a warning" — no
    // exact fit, and all three rules contain {x,y}.
    let (resolved, warnings) = resolve(&["x", "y"]);
    assert_eq!(resolved.as_deref(), Some("y"));
    assert_eq!(warnings, 1);

    // "disciplines x,y,a would resolve to discipline y with a warning" — two
    // exact fits, and the first wins.
    let (resolved, warnings) = resolve(&["x", "y", "a"]);
    assert_eq!(resolved.as_deref(), Some("y"));
    assert_eq!(warnings, 1);

    // "disciplines y,b would resolve to b" — only the third rule contains it,
    // so there is nothing to warn about.
    let (resolved, warnings) = resolve(&["y", "b"]);
    assert_eq!(resolved.as_deref(), Some("b"));
    assert_eq!(warnings, 0);
}

#[test]
fn resolveto_exclude_makes_the_listed_disciplines_an_error() {
    // Section 7.7.2's own example: two supplies that must never meet.
    let mut db = db();
    for name in ["logic18", "logic32"] {
        db.add_discipline(crate::disciplines::Discipline::builtin(
            name,
            Domain::Discrete,
            None,
            None,
        ));
    }
    let table = build_connect_rule_table(
        &parse(
            "\
connectrules supplies;
    connect logic18, logic32 resolveto exclude;
endconnectrules
",
        ),
        &db,
    )
    .expect("the rules build");

    let mut signal = Signal::default();
    let low = signal.push(NetSegment::new("low").declared("logic18"));
    let high = signal.push(NetSegment::new("high").declared("logic32"));
    signal.push(
        NetSegment::new("shared")
            .with_child(PortLink::new(low, PortDirection::Output, "u1", "out"))
            .with_child(PortLink::new(high, PortDirection::Output, "u2", "out")),
    );

    let error = resolve_disciplines(&signal, &table, &db, None, ResolutionMode::Basic)
        .expect_err("the excluded pair is an error");
    assert!(
        matches!(error, ConnectError::ExcludedDisciplines { ref net, .. } if net == "shared"),
        "got {error}"
    );
}

#[test]
fn detail_moves_the_boundaries_to_the_five_leaves_of_figure_7_4() {
    let (signal, a, b, c, d) = figure_7_3();
    let mut source = String::new();
    let mut rules = String::new();
    for i in 1..=4 {
        source.push_str(&format!(
            "connectmodule drive{i}(d, a);
            input d; output a; cmos{i} d; electrical a; endmodule\n"
        ));
        rules.push_str(&format!("connect drive{i};\n"));
    }
    source
        .push_str(&FIGURE_7_3_RULES.replace("endconnectrules", &format!("{rules}endconnectrules")));
    let table = table(&source);
    let db = db();
    let boundaries = |mode| {
        let resolved = resolve_disciplines(&signal, &table, &db, None, mode).unwrap();
        if mode == ResolutionMode::Detail {
            for i in [a, b, c, d] {
                assert_eq!(resolved.discipline(i), Some("electrical"));
            }
        }
        plan_connect_modules(&signal, &resolved, &table, &db)
            .unwrap()
            .insertions
            .into_iter()
            .map(|insertion| (insertion.context, insertion.discrete.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        boundaries(ResolutionMode::Basic),
        [(c, "cmos2".into()), (d, "cmos1".into())]
    );
    assert_eq!(
        boundaries(ResolutionMode::Detail),
        [
            (b, "cmos3".into()),
            (b, "cmos4".into()),
            (a, "cmos1".into()),
            (a, "cmos2".into()),
            (c, "cmos2".into()),
        ]
    );
}

#[test]
fn detail_preserves_all_three_coercions_in_figure_7_5() {
    let (signal, a, b, c, d) = figure_7_3();
    let table = table(FIGURE_7_3_RULES);
    for (i, declared, expected) in [
        (
            b,
            "cmos3",
            ["electrical", "cmos3", "electrical", "electrical"],
        ),
        (a, "cmos1", ["cmos1", "cmos3", "electrical", "electrical"]),
        (c, "cmos2", ["cmos1", "cmos3", "cmos2", "cmos1"]),
    ] {
        let mut signal = signal.clone();
        signal.segments[i].declared = Some(declared.into());
        let resolved =
            resolve_disciplines(&signal, &table, &db(), None, ResolutionMode::Detail).unwrap();
        assert_eq!(
            [a, b, c, d].map(|i| resolved.discipline(i).unwrap()),
            expected
        );
    }
}

#[test]
fn detail_applies_discrete_exclusions_only_inside_a_digital_region() {
    let (mut signal, _, b, _, _) = figure_7_3();
    let table = table(&FIGURE_7_3_RULES.replace("resolveto cmos3", "resolveto exclude"));
    let resolve =
        |signal: &Signal| resolve_disciplines(signal, &table, &db(), None, ResolutionMode::Detail);
    assert_eq!(resolve(&signal).unwrap().discipline(b), Some("electrical"));
    signal.segments[b].digital_behavioral = true;
    assert!(
        matches!(resolve(&signal), Err(ConnectError::ExcludedDisciplines { net, .. }) if net == "NetB")
    );
}

#[test]
fn detail_collects_all_continuous_parents_before_applying_resolveto() {
    let mut signal = Signal::default();
    let child = signal.push(NetSegment::new("u.p").with_default_discipline("logic"));
    for discipline in ["electrical", "voltage"] {
        signal.push(
            NetSegment::new(discipline)
                .declared(discipline)
                .with_child(PortLink::new(child, PortDirection::Inout, "u", "p")),
        );
    }
    let resolve = |signal: &Signal, target| {
        let table = table(&format!(
            "connectrules join_domains;
            connect electrical, voltage resolveto {target}; endconnectrules"
        ));
        resolve_disciplines(signal, &table, &db(), None, ResolutionMode::Detail)
    };
    assert_eq!(
        resolve(&signal, "voltage").unwrap().discipline(child),
        Some("voltage")
    );
    assert!(
        matches!(resolve(&signal, "exclude"), Err(ConnectError::ExcludedDisciplines { net, .. }) if net == "u.p")
    );
    signal.segments[2].declared = Some("thermal".into());
    assert!(
        matches!(resolve(&signal, "voltage"), Err(ConnectError::IncompatibleNetDisciplines { net, .. }) if net == "u.p")
    );
}

#[test]
fn a_mixed_net_with_no_resolvable_discipline_is_an_error() {
    // Annex F.2.1's last bullet: unknown is legal only when the net has no
    // mixed-port connection.
    let mut db = db();
    for name in ["p", "q"] {
        db.add_discipline(crate::disciplines::Discipline::builtin(
            name,
            Domain::Discrete,
            None,
            None,
        ));
    }
    let mut signal = Signal::default();
    let analog = signal.push(NetSegment::new("a").declared("electrical"));
    let first = signal.push(NetSegment::new("d1").declared("p"));
    let second = signal.push(NetSegment::new("d2").declared("q"));
    // Digital behavioural use makes the net discrete despite its analog child,
    // so the two discrete children are the list — and with no rule to resolve
    // them the net stays unknown while still carrying a mixed port.
    signal.push(
        NetSegment::new("undeclared")
            .digital_behavioral()
            .with_child(PortLink::new(analog, PortDirection::Input, "ablk", "in"))
            .with_child(PortLink::new(first, PortDirection::Output, "u1", "out"))
            .with_child(PortLink::new(second, PortDirection::Output, "u2", "out")),
    );

    let error = resolve_disciplines(
        &signal,
        &ConnectRuleTable::default(),
        &db,
        None,
        ResolutionMode::Basic,
    )
    .expect_err("two discrete disciplines and no rule leave the net unknown");
    assert!(
        matches!(error, ConnectError::UnresolvedDiscipline { ref net } if net == "undeclared"),
        "got {error}"
    );
}

// ---------------------------------------------------------------------------
// Insertion planning — section 7.8
// ---------------------------------------------------------------------------

/// One analog upper connection with `count` discrete ports below it.
fn fanout(count: usize, direction: PortDirection) -> Signal {
    let mut signal = Signal::default();
    let mut links = Vec::new();
    for index in 0..count {
        let lower = signal.push(NetSegment::new(format!("d{index}")).declared("ddiscrete"));
        links.push(PortLink::new(lower, direction, format!("u{index}"), "port"));
    }
    let mut top = NetSegment::new("mixed").declared("electrical");
    top.children = links;
    signal.push(top);
    signal
}

fn plan(signal: &Signal, rules: &str) -> Result<ConnectModulePlan, ConnectError> {
    let db = db();
    let table = table(rules);
    let resolved = resolve_disciplines(signal, &table, &db, None, ResolutionMode::Basic)
        .expect("the signal resolves");
    plan_connect_modules(signal, &resolved, &table, &db)
}

const LRM_RULES: &str = "\
connectrules mixedsignal;
    connect elect_to_logic;
    connect logic_to_elect;
endconnectrules
";

fn lrm_source() -> String {
    format!("{LRM_CONNECT_MODULES}{LRM_RULES}")
}

#[test]
fn an_analog_upper_connection_driving_a_digital_input_takes_the_a2d_module() {
    // The port is an `input`, so section 7.6 makes the upper connection the
    // driver: analog drives discrete, and `elect_to_logic` is the module whose
    // continuous port is the input.
    let plan = plan(&fanout(1, PortDirection::Input), &lrm_source()).expect("planned");
    assert_eq!(plan.insertions.len(), 1);
    assert_eq!(plan.insertions[0].connect_module, "elect_to_logic");
    assert_eq!(
        plan.insertions[0].direction,
        ConnectDirection::AnalogToDiscrete
    );
    assert_eq!(plan.insertions[0].continuous, "electrical");
    assert_eq!(plan.insertions[0].discrete, "ddiscrete");
    // The port binding: which of the connect module's own ports takes which
    // side of the boundary.
    assert_eq!(plan.insertions[0].continuous_port, "el");
    assert_eq!(plan.insertions[0].discrete_port, "cm");
}

#[test]
fn a_digital_lower_connection_driving_an_analog_net_takes_the_d2a_module() {
    let plan = plan(&fanout(1, PortDirection::Output), &lrm_source()).expect("planned");
    assert_eq!(plan.insertions.len(), 1);
    assert_eq!(plan.insertions[0].connect_module, "logic_to_elect");
    assert_eq!(
        plan.insertions[0].direction,
        ConnectDirection::DiscreteToAnalog
    );
}

#[test]
fn a_bidirectional_port_with_no_bidirectional_module_is_refused_by_name() {
    let error = plan(&fanout(1, PortDirection::Inout), &lrm_source())
        .expect_err("neither module bridges an inout port");
    let ConnectError::NoConnectRule {
        net,
        continuous,
        discrete,
        direction,
    } = &error
    else {
        panic!("got {error}");
    };
    assert_eq!(net, "mixed");
    assert_eq!(continuous, "electrical");
    assert_eq!(discrete, "ddiscrete");
    assert_eq!(*direction, ConnectDirection::Bidirectional);
    let message = error.to_string();
    assert!(message.contains("'mixed'"), "got {message}");
    assert!(message.contains("electrical"), "got {message}");
    assert!(message.contains("ddiscrete"), "got {message}");
}

#[test]
fn merged_is_the_default_and_gives_one_instance_for_a_whole_fanout() {
    // Section 7.8.3: "The default is merged." Section 7.8.4 insertion rule 3:
    // ports sharing the upper connection, the module, and the bottom
    // discipline share one instance.
    let plan = plan(&fanout(3, PortDirection::Output), &lrm_source()).expect("planned");
    assert_eq!(plan.insertions.len(), 1);
    assert_eq!(plan.insertions[0].mode, ConnectMode::Merged);
    assert_eq!(plan.insertions[0].bindings.len(), 3);
    // Section 7.8.5: SigName__ModuleName__BottomDiscipline.
    assert_eq!(
        plan.insertions[0].instance,
        "mixed__logic_to_elect__ddiscrete"
    );
}

#[test]
fn opposing_bindings_preserve_the_selected_rule_and_each_direction_in_either_order() {
    const BIDIR: &str = "connectmodule bridge(d,a);
        inout d,a; ddiscrete d; electrical a;
        endmodule";
    for reverse in [false, true] {
        let mut signal = fanout(2, PortDirection::Input);
        let links = &mut signal.segments[2].children;
        links[1].direction = PortDirection::Output;
        if reverse {
            links.reverse();
        }
        for mode in ["merged", "split"] {
            let rules = format!(
                "{BIDIR}
                connectrules chosen;
                    connect bridge {mode} #(.vsup(vdd));
                endconnectrules"
            );
            let planned = plan(&signal, &rules).unwrap();
            assert_eq!(
                planned.insertions.len(),
                if mode == "merged" { 1 } else { 2 }
            );
            let rules = table(&rules);
            for insertion in &planned.insertions {
                let rule = &rules.insertions()[insertion.rule_index];
                assert_eq!(rule.direction, ConnectDirection::Bidirectional);
                assert_eq!(rule.supply_net().unwrap().as_str(), "vdd");
                if mode == "merged" {
                    assert_eq!(insertion.direction, ConnectDirection::Bidirectional);
                }
                for binding in &insertion.bindings {
                    assert_eq!(
                        binding.required,
                        if binding.instance == "u0" {
                            ConnectDirection::AnalogToDiscrete
                        } else {
                            ConnectDirection::DiscreteToAnalog
                        }
                    );
                    if mode == "split" {
                        assert_eq!(insertion.direction, binding.required);
                    }
                }
            }
        }
        for (supply, conflict) in [("vdd", false), ("other", true)] {
            let rules = format!(
                "{BIDIR}
                connectrules chosen;
                    connect bridge merged #(.vsup(vdd));
                    connect bridge merged #(.vsup({supply})) input electrical, output ddiscrete;
                endconnectrules"
            );
            let planned = plan(&signal, &rules);
            if conflict {
                assert!(matches!(
                    planned,
                    Err(ConnectError::ConflictingMergedRules { .. })
                ));
            } else {
                let planned = planned.unwrap();
                assert_eq!(planned.insertions.len(), 1);
                assert_eq!(planned.insertions[0].rule_index, 0);
                assert_eq!(
                    planned.insertions[0].direction,
                    ConnectDirection::Bidirectional
                );
            }
        }
    }
}

#[test]
fn split_gives_one_instance_per_port_named_after_the_port() {
    let source = format!(
        "{LRM_CONNECT_MODULES}\
connectrules split_rules;
    connect logic_to_elect split;
endconnectrules
"
    );
    let plan = plan(&fanout(3, PortDirection::Output), &source).expect("planned");
    assert_eq!(plan.insertions.len(), 3);
    // Section 7.8.5: SigName__InstName__PortName.
    let names: Vec<&str> = plan
        .insertions
        .iter()
        .map(|insertion| insertion.instance.as_str())
        .collect();
    assert_eq!(
        names,
        ["mixed__u0__port", "mixed__u1__port", "mixed__u2__port"]
    );
    for insertion in &plan.insertions {
        assert_eq!(insertion.bindings.len(), 1);
    }
}

#[test]
fn an_analog_only_signal_needs_no_connect_module() {
    // Section 7.8.4: the rules "apply only to mixed signals".
    let mut signal = Signal::default();
    let lower = signal.push(NetSegment::new("lo").declared("electrical"));
    signal.push(
        NetSegment::new("hi")
            .declared("electrical")
            .with_child(PortLink::new(lower, PortDirection::Output, "u0", "out")),
    );
    let plan = plan(&signal, &lrm_source()).expect("planned");
    assert!(plan.insertions.is_empty());
}

#[test]
fn the_plan_names_the_insertion_context_and_both_sides_of_every_binding() {
    let signal = fanout(2, PortDirection::Output);
    let plan = plan(&signal, &lrm_source()).expect("planned");
    let insertion = &plan.insertions[0];
    // Section 7.8.4 insertion rule 2: the instance lives in the context of the
    // upper connection, which is the last segment the fanout builder pushed.
    assert_eq!(insertion.context, signal.segments.len() - 1);
    assert_eq!(
        insertion.bindings,
        vec![
            ConnectModuleBinding {
                upper: 2,
                lower: 0,
                instance: "u0".into(),
                port: "port".into(),
                direction: PortDirection::Output,
                required: ConnectDirection::DiscreteToAnalog,
            },
            ConnectModuleBinding {
                upper: 2,
                lower: 1,
                instance: "u1".into(),
                port: "port".into(),
                direction: PortDirection::Output,
                required: ConnectDirection::DiscreteToAnalog,
            },
        ]
    );
}

#[test]
fn a_bidirectional_module_serves_a_unidirectional_port_when_it_is_the_only_rule() {
    // Section 7.6 Example 3: an inout/inout connect module "can bridge any
    // mixed port".
    let source = "\
connectmodule bidir(cm, el);
    inout cm;
    inout el;
    ddiscrete cm;
    electrical el;
endmodule
connectrules only_bidir;
    connect bidir;
endconnectrules
";
    let plan = plan(&fanout(1, PortDirection::Output), source).expect("planned");
    assert_eq!(plan.insertions[0].connect_module, "bidir");
}

#[test]
fn a_directed_rule_beats_a_bidirectional_one_and_a_tie_is_refused() {
    let modules = "\
connectmodule bidir(cm, el);
    inout cm;
    inout el;
    ddiscrete cm;
    electrical el;
endmodule
connectmodule d2a(cm, el);
    input cm;
    output el;
    ddiscrete cm;
    electrical el;
endmodule
connectmodule d2a_alt(cm, el);
    input cm;
    output el;
    ddiscrete cm;
    electrical el;
endmodule
";
    // The directed rule is the closer match, so the bidirectional one does not
    // make the choice ambiguous.
    let ranked = format!(
        "{modules}\
connectrules ranked;
    connect bidir;
    connect d2a;
endconnectrules
"
    );
    let ranked_plan = plan(&fanout(1, PortDirection::Output), &ranked).expect("planned");
    assert_eq!(ranked_plan.insertions[0].connect_module, "d2a");

    // Two rules at the same rank are section 7.8.4 rule 3's "one and only one"
    // violated, and the refusal names both.
    let tied = format!(
        "{modules}\
connectrules tied;
    connect d2a;
    connect d2a_alt;
endconnectrules
"
    );
    let error =
        plan(&fanout(1, PortDirection::Output), &tied).expect_err("two equally specific rules");
    let ConnectError::AmbiguousConnectRule { first, second, .. } = &error else {
        panic!("got {error}");
    };
    assert_eq!(first, "d2a");
    assert_eq!(second, "d2a_alt");
}

#[test]
fn a_rule_is_reused_for_a_compatible_discipline_only_where_it_names_it() {
    // Section 7.7.1: "Connect modules can be reused for different, but
    // compatible disciplines by specifying different discipline combinations
    // in which the connect module can be used." `cmos1` is natureless, so
    // section 3.11.1 makes it compatible with the module's `ddiscrete`; the
    // statement that names it is what makes the module serve it.
    let cmos1_port = || {
        let mut signal = Signal::default();
        let lower = signal.push(NetSegment::new("d").declared("cmos1"));
        signal.push(
            NetSegment::new("mixed")
                .declared("electrical")
                .with_child(PortLink::new(lower, PortDirection::Output, "u0", "out")),
        );
        signal
    };
    let named = format!(
        "{LRM_CONNECT_MODULES}\
connectrules reuse;
    connect logic_to_elect input cmos1, output electrical;
endconnectrules
"
    );
    let plan_named = plan(&cmos1_port(), &named).expect("planned");
    assert_eq!(plan_named.insertions[0].connect_module, "logic_to_elect");
    assert_eq!(plan_named.insertions[0].discrete, "cmos1");
    assert_eq!(
        plan_named.insertions[0].instance, "mixed__logic_to_elect__cmos1",
        "section 7.8.5 names the instance after the bottom discipline, which is the net's"
    );

    // Without the override the statement declares `ddiscrete`, and a `cmos1`
    // port matches no statement: the refusal names the port's discipline.
    let error = plan(&cmos1_port(), &lrm_source()).expect_err("no statement names cmos1");
    let ConnectError::NoConnectRule { discrete, .. } = &error else {
        panic!("got {error}");
    };
    assert_eq!(discrete, "cmos1");
}

/// Two supply families, as section 7.7.2's `logic18` and `logic32` example
/// names them: each port converts through the statement for its own family.
/// Every natureless discrete discipline is compatible with every other
/// (section 3.11.1), so compatibility gave the `logic32` port the `logic18`
/// converter and made two family-specific converters ambiguous.
#[test]
fn each_discrete_family_converts_through_the_statement_that_names_it() {
    let families = "\
connectmodule l2e18(d, a);
    input d; output a; logic18 d; electrical a;
endmodule
connectmodule l2e32(d, a);
    input d; output a; logic32 d; electrical a;
endmodule
connectmodule bid32(d, a);
    inout d; inout a; logic32 d; electrical a;
endmodule
";
    let port = |discipline: &str| {
        let mut signal = Signal::default();
        let lower = signal.push(NetSegment::new("o").declared(discipline));
        signal.push(
            NetSegment::new("a")
                .declared("electrical")
                .with_child(PortLink::new(lower, PortDirection::Output, "x1", "o")),
        );
        signal
    };
    let module = |rules: &str, discipline: &str| {
        plan(&port(discipline), &format!("{families}{rules}"))
            .map(|plan| plan.insertions[0].connect_module.to_string())
    };

    // A directed 1.8 V converter and a bidirectional 3.2 V one: only the
    // bidirectional module names `logic32`.
    let mixed = "connectrules fam; connect l2e18; connect bid32; endconnectrules\n";
    assert_eq!(module(mixed, "logic18").unwrap(), "l2e18");
    assert_eq!(module(mixed, "logic32").unwrap(), "bid32");

    // Two directed converters, one per family: neither is ambiguous.
    let both = "connectrules fam; connect l2e18; connect l2e32; endconnectrules\n";
    assert_eq!(module(both, "logic18").unwrap(), "l2e18");
    assert_eq!(module(both, "logic32").unwrap(), "l2e32");

    // Section 7.8.4 rule 3: a mixed port matches one connect statement, and a
    // `logic32` port with only the `logic18` statement matches none.
    let only18 = "connectrules fam; connect l2e18; endconnectrules\n";
    let error = module(only18, "logic32").expect_err("no statement names logic32");
    assert!(
        error.to_string().contains("'logic32'") && error.to_string().contains("net 'a'"),
        "{error}"
    );
}

#[test]
fn a_connectrules_block_is_validated_by_the_compiler_front_end() {
    // The table is built during semantic analysis, so a connect statement that
    // names nothing reaches the author as a compile error rather than being
    // carried as an inert item.
    let source = parse(
        "\
connectrules bad;
    connect nowhere;
endconnectrules
module dut(p);
    inout p;
    electrical p;
    analog V(p) <+ 0.0;
endmodule
",
    );
    let error = SemanticAnalyzer::new()
        .analyze(&source)
        .expect_err("the connect statement names no declared connectmodule");
    let message = error.to_string();
    assert!(message.contains("nowhere"), "got {message}");
}

// ---------------------------------------------------------------------------
// Attributes on port and net declarations
// ---------------------------------------------------------------------------

fn modules(file: &SourceFile) -> Vec<&Module> {
    file.items
        .iter()
        .filter_map(|item| match item {
            Item::Module(module) | Item::ConnectModule(module) => Some(module),
            _ => None,
        })
        .collect()
}

fn attribute_text(attributes: &[crate::ast::Attribute]) -> Vec<(String, Option<String>)> {
    attributes
        .iter()
        .map(|attribute| {
            (
                attribute.name.to_string(),
                attribute.text_value().map(str::to_owned),
            )
        })
        .collect()
}

#[test]
fn port_and_net_declarations_keep_their_attributes_in_both_spellings() {
    let file = parse(
        r#"
module ansi((* supplySensitivity = "vdd" *) input electrical (* groundSensitivity = vss *) a, b);
endmodule
module plain(y, vsup, d);
  (* supplySensitivity = "vdd" *) output y; electrical y;
  inout vsup;
  electrical (* integer inh_conn_prop_name = "vdd"; integer inh_conn_def_value = "cds_globals.\\vdd! "; *) vsup;
  input (* integer inh_conn_prop_name = "vlogic"; *) d;
  logic (* string inh_conn_def_value = "vlogic"; *) d;
endmodule
"#,
    );
    let modules = modules(&file);
    let ansi = &modules[0].port_declarations;
    assert_eq!(
        attribute_text(&ansi[0].attributes),
        [
            ("supplySensitivity".into(), Some("vdd".into())),
            ("groundSensitivity".into(), Some("vss".into())),
        ]
    );
    assert!(
        ansi[1].attributes.is_empty(),
        "a bare name after an ANSI port declares another port, with no attributes of its own"
    );

    let plain = modules[1];
    assert_eq!(
        attribute_text(&plain.port_declarations[0].attributes),
        [("supplySensitivity".into(), Some("vdd".into()))]
    );
    assert!(plain.port_declarations[1].attributes.is_empty());
    assert_eq!(
        attribute_text(&plain.port_declarations[2].attributes),
        [("inh_conn_prop_name".into(), Some("vlogic".into()))]
    );
    let net = |name: &str| {
        plain
            .nets
            .iter()
            .find(|net| net.names.iter().any(|declared| declared == name))
            .unwrap_or_else(|| panic!("net {name}"))
    };
    assert!(net("y").attributes.is_empty());
    let vsup = attribute_text(&net("vsup").attributes);
    assert_eq!(
        vsup,
        [
            ("inh_conn_prop_name".into(), Some("vdd".into())),
            (
                "inh_conn_def_value".into(),
                Some(r"cds_globals.\vdd! ".into())
            ),
        ]
    );
    assert_eq!(inherited_net_name(vsup[1].1.as_deref().unwrap()), "vdd!");
    assert_eq!(
        attribute_text(&net("d").attributes),
        [("inh_conn_def_value".into(), Some("vlogic".into()))]
    );
}

#[test]
fn an_attribute_before_a_plain_port_name_is_refused() {
    let tokens = Lexer::new(
        "module m((* supplySensitivity = \"vdd\" *) a); endmodule",
        SourceId::new(0),
    )
    .collect_tokens()
    .unwrap();
    let error = Parser::new(&tokens)
        .parse()
        .expect_err("attributes belong to a port declaration");
    assert!(error.to_string().contains("port direction"), "got {error}");
}
