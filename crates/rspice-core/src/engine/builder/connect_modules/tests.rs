//! The engine's half of the delegation: selection, and the converter law it
//! reads from the shipped declarations.

use super::*;
use rspice_veriloga::VerilogACompiler;
use rspice_veriloga::connect::library::builtin_connect_library_source;

use super::super::XspiceAutoBridgeKind as Kind;

fn select_for_test(
    table: &ConnectRuleTable,
    db: &DisciplineDb,
    kind: Kind,
    node: &str,
    instance: &str,
    port: &str,
    discipline: &str,
) -> Result<Option<PlannedConnectModule>, SimulationError> {
    select_for_boundary((table, db), None, kind, node, instance, port, discipline)
        .map(|selected| selected.map(|(plan, _)| plan))
}

fn table(source: &str) -> (ConnectRuleTable, DisciplineDb) {
    let specification = VerilogACompiler::default()
        .connect_specification_from_preprocessed(source)
        .unwrap_or_else(|error| panic!("connect rules read: {error}"));
    (specification.rules, specification.disciplines)
}

fn select(kind: Kind, source: &str) -> PlannedConnectModule {
    let (table, db) = table(source);
    select_for_test(&table, &db, kind, "din", "a_inv", "in", "logic")
        .unwrap_or_else(|error| panic!("selects: {error}"))
        .expect("a connect module is selected")
}

/// The library selects for all three boundary kinds, and the direction clause
/// 7 derives from the port matches the one the bridge planner derived from the
/// port types — [`select_for_boundary`] refuses if they ever disagree.
#[test]
fn the_built_in_library_selects_for_every_boundary_kind() {
    let source = builtin_connect_library_source();
    for (kind, expected) in [
        (Kind::Adc, "a2d"),
        (Kind::Dac, "d2a"),
        (Kind::Bidi, "bidir"),
    ] {
        let selected = select(kind, &source);
        assert_eq!(selected.name, expected, "{expected}");
        assert_eq!(
            selected.name,
            expected_library_module(kind).expect("a library module"),
            "the delegation and the selection name the same module"
        );
    }
}

/// Section 7.8.5's `merged` name: the signal, the module, and the bottom
/// discipline, separated by double underscores.
#[test]
fn the_generated_instance_name_is_section_7_8_5s() {
    let selected = select(Kind::Adc, &builtin_connect_library_source());
    assert_eq!(selected.instance, "din__a2d__logic");
}

/// A logic-only library does not select a four-state body for a real net.
#[test]
fn a_logic_only_library_leaves_real_conversion_policy_unchanged() {
    let (table, db) = table(&builtin_connect_library_source());
    for kind in [Kind::RealToV, Kind::VToReal] {
        assert!(
            select_for_test(&table, &db, kind, "w", "a1", "r", "logic")
                .expect("no error")
                .is_none()
        );
    }
}

// ---------------------------------------------------------------------------
// The delegation
// ---------------------------------------------------------------------------

fn law(
    kind: Kind,
    source: &str,
    vcc: crate::Value,
) -> Result<ConverterLaw, crate::SimulationError> {
    let mut selected = select(kind, source);
    selected.execution = Some(std::sync::Arc::new(
        super::super::connect_execution::ConnectExecution::Delegated(BuiltinSignature::Full),
    ));
    let level = selected.stated_supply().unwrap_or(vcc);
    converter_law(
        Some(&selected),
        kind,
        ConverterSupply::new(level, None, ParameterSource::Default(vcc)),
    )
}

fn delegated(kind: Kind, source: &str, vcc: crate::Value) -> Vec<(String, crate::Value)> {
    law(kind, source, vcc)
        .unwrap_or_else(|error| panic!("delegates: {error}"))
        .model_parameters()
}

/// The built-in converters take their defaults from the shipped declarations
/// and from nowhere else. A converter no connect rule reaches records every
/// parameter its declaration states, at the value the declaration gives it
/// with the deck's supply, as the built-in rule set's, quoting the
/// declaration's own rule for a default that names other parameters.
#[test]
fn the_rule_sets_defaults_are_the_shipped_declarations() {
    use rspice_veriloga::connect::library::{BuiltinSignature, resolve_declared_parameters};
    let vcc = 5.0;
    for (kind, module) in [
        (Kind::Adc, "a2d"),
        (Kind::Dac, "d2a"),
        (Kind::Bidi, "bidir"),
    ] {
        let law = ConverterLaw::resolve(
            kind,
            None,
            ConverterSupply::new(vcc, None, ParameterSource::Default(vcc)),
        )
        .unwrap_or_else(|error| panic!("{module} resolves: {error}"));
        let declared: Vec<_> =
            resolve_declared_parameters(module, BuiltinSignature::Full, vcc, &[])
                .expect("the declaration resolves")
                .into_iter()
                .filter(|parameter| parameter.name != "vsup")
                .map(|parameter| (parameter.name.to_string(), parameter.value, parameter.rule))
                .collect();
        let recorded: Vec<_> = law
            .record()
            .into_iter()
            .map(|parameter| {
                assert_eq!(
                    parameter.source,
                    ParameterSource::RuleSet(crate::circuit::BUILTIN_RULE_SET.into()),
                    "{module} {}",
                    parameter.name
                );
                (parameter.name, parameter.value, parameter.rule)
            })
            .collect();
        assert_eq!(recorded, declared, "{module}");
    }
}

const SUPPLIED: &str = "\
connectrules supplied;
    connect a2d #(.vsup(1.8));
    connect d2a #(.vsup(1.8), .trise(2e-9), .tfall(3e-9));
endconnectrules
";

/// The three built-in modules with no `connectrules` block, so a test can
/// supply its own without making section 7.8.4's rule 3 ambiguous.
fn library_modules() -> String {
    let mut source = String::new();
    for (_, module) in rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    source
}

/// Section 7.7.3's parameters reach the code model, and the supply moves every
/// level derived from it.
#[test]
fn a_supplied_connect_module_moves_every_derived_level() {
    // Two rules for one direction pair would be ambiguous under section
    // 7.8.4's rule 3, so the supplied block stands alone.
    let source = format!("{}{SUPPLIED}", library_modules());

    let value = |kind, name: &str| {
        delegated(kind, &source, 3.3)
            .into_iter()
            .find(|(parameter, _)| parameter == name)
            .map(|(_, value)| value)
    };
    assert_eq!(
        value(Kind::Adc, "vthi"),
        Some(0.9),
        "the deck's vcc is overridden by the connect statement's vsup"
    );
    assert_eq!(value(Kind::Adc, "vtlo"), Some(0.9));
    assert_eq!(value(Kind::Dac, "vhi"), Some(1.8));
    assert_eq!(value(Kind::Dac, "trise"), Some(2e-9));
    assert_eq!(value(Kind::Dac, "tfall"), Some(3e-9));
}

/// Without an override the supply is the deck's, because a node's supply is a
/// property of the deck.
#[test]
fn the_supply_defaults_to_the_decks() {
    let law = law(Kind::Adc, &builtin_connect_library_source(), 5.0).expect("resolves");
    assert_eq!(law.get("vthi").map(|parameter| parameter.value), Some(2.5));
}

/// A parameter the delegation cannot carry is refused rather than dropped: a
/// knob a deck sets and nothing hears is worse than an error.
#[test]
fn an_uncarried_parameter_is_refused() {
    let mut source = library_modules();
    source.push_str(
        "\
connectrules unknown_parameter;
    connect a2d #(.tdrise(2e-9), .vlo(0.4));
endconnectrules
",
    );
    let error = law(Kind::Adc, &source, 3.3).expect_err("vlo is refused");
    let error = format!("{error}");
    assert!(error.contains("'vlo'"), "unexpected: {error}");
    assert!(
        error.contains("vthi, vtlo, txdel"),
        "lists the accepted set: {error}"
    );
}

/// Authored declarations retain their source instead of a name-based fallback.
#[test]
fn an_authored_connect_module_selects_its_executable_body() {
    let source = "connectmodule my_a2d(a,d); input a; output d; electrical a; logic d; endmodule\nconnectrules mine; connect my_a2d; endconnectrules";
    let mut design = DesignConnectRules::default();
    design
        .register(
            std::path::Path::new("library.va"),
            VerilogACompiler::default()
                .connect_specification_from_preprocessed(source)
                .unwrap(),
        )
        .unwrap();
    design.finish_selection().unwrap();
    let selected = design
        .select_for_boundary_node(Kind::Adc, "din", "a1", "in", "logic")
        .unwrap()
        .unwrap();
    assert!(matches!(
        selected.execution.as_deref(),
        Some(super::super::connect_execution::ConnectExecution::Authored(
            _
        ))
    ));
    check_execution(&selected, Kind::Adc, "din", "a1").unwrap();
}

/// A design whose rules do not cover the boundary is an error naming the net
/// and both disciplines, which is the diagnostic section 7.8.4 asks for, and
/// the instance whose port the boundary is, which is where it is shown.
#[test]
fn an_uncovered_boundary_names_the_net_and_both_disciplines() {
    let source = "\
connectmodule d2a(d, a);
    input d;
    output a;
    logic d;
    electrical a;
endmodule
connectrules only_d2a;
    connect d2a;
endconnectrules
";
    let (table, db) = table(source);
    let error = select_for_test(&table, &db, Kind::Adc, "din", "a1", "in", "logic")
        .expect_err("no analog-to-discrete rule");
    assert_eq!(error.instance_name(), Some("a1"));
    let error = format!("{error}");
    assert!(error.contains("din"), "names the net: {error}");
    assert!(error.contains("electrical"), "{error}");
    assert!(error.contains("logic"), "{error}");
}

/// A constant expression in a connect statement has no enclosing instance
/// from which to read the identifier `delay`.
#[test]
fn a_connect_parameter_that_cannot_be_folded_is_refused() {
    let mut source = library_modules();
    source.push_str(
        "\
connectrules folded;
    connect a2d #(.tdrise(delay));
endconnectrules
",
    );
    let (table, db) = table(&source);
    let error = select_for_test(&table, &db, Kind::Adc, "din", "a1", "in", "logic")
        .expect_err("an identifier is refused");
    let error = error.to_string();
    assert!(
        error.contains("invalid parameter override") && error.contains("tdrise"),
        "unexpected: {error}"
    );
}

/// `vsup` is the one parameter a bare identifier may give: it names the deck
/// net the boundary's supply binds to, and leaves the numbers to fold.
#[test]
fn a_supply_named_as_a_net_is_carried_beside_the_numbers() {
    let mut source = library_modules();
    source.push_str(
        "\
connectrules net_supply;
    connect a2d #(.vsup(vdd), .tdrise(2e-9));
endconnectrules
",
    );
    let (table, db) = table(&source);
    let selected = select_for_test(&table, &db, Kind::Adc, "din", "a1", "in", "logic")
        .expect("a net-named supply selects")
        .expect("the a2d rule applies");
    assert_eq!(selected.supply_net(), Some("vdd"));
    assert!(!selected.states_supply(), "a net is not a stated level");
    assert_eq!(selected.parameter("tdrise"), Some(2e-9));
}
