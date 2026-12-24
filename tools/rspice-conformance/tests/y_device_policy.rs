//! Parser policy for Xyce-style Y-device keywords.
//!
//! RSpice uses `Y` for legacy lossy transmission lines. Xyce also has
//! keyword-style Y devices such as `YDELAY` and `YLIN`: one RSpice has reads as
//! that device, and any other must fail explicitly instead of parsing as a
//! shifted-node transmission line.
//!
//! Uses the Xyce harness for deck fixtures, so it is gated behind
//! `circuit-suites` alongside it.

use rspice_conformance::suites::xyce::{XyceRunnerConfig, XyceTestRunner};
use rspice_core::SpiceDialect;
use rspice_core::engine::{ConvergenceConfig, Engine, SimulationConfig};
use rspice_core::netlist::{ElementKind, NPortTerminals, Netlist, flatten_netlist_with_models};
use rspice_core::numerics::integration::IntegrationMethod;
use rspice_core::xspice::{register_data_file, unregister_data_file};
use std::path::PathBuf;

#[test]
fn an_unsupported_xyce_ydevice_keyword_fails_instead_of_parsing_as_a_line() {
    let message =
        Netlist::parse("* Xyce delay Y-device\nYDELAY delay1 2 0 1 0 TD=10N\n.op\n.end\n")
            .expect_err("YDELAY must fail before Y-line parsing")
            .to_string();
    assert!(
        message.contains("YDELAY") && message.contains("unsupported") && message.contains("native"),
        "the error should identify the unsupported native Y-device, got: {message}"
    );
}

/// Xyce's linear device is an N-port: its nodes are pairs, one for each port,
/// and the last word is its model, none of them a transmission line's.
#[test]
fn a_xyce_ylin_line_reads_as_an_n_port() {
    let netlist =
        Netlist::parse("* Xyce linear Y-device\nYLIN YLIN1 1 0 2 0 YLIN_MOD1\n.op\n.end\n")
            .expect("a YLIN line parses");
    let [element] = netlist.elements.as_slice() else {
        panic!("one element, got {:?}", netlist.elements);
    };
    assert_eq!(element.name, "YLIN!YLIN1");
    assert_eq!(element.nodes, ["1", "0", "2", "0"]);
    let ElementKind::NPort {
        model, terminals, ..
    } = &element.kind
    else {
        panic!("expected an N-port, got {:?}", element.kind);
    };
    assert_eq!(model.as_deref(), Some("YLIN_MOD1"));
    assert_eq!(*terminals, NPortTerminals::Pairs);
}

#[test]
fn xyce_team_memristor_parses_with_canonical_device_namespace() {
    let deck = "Xyce TEAM memristor\n\
                .model mrm1 memristor level=2 ron=50 roff=1k\n\
                ymemristor mr1 in 0 mrm1 ivrelation=1\n\
                .tran 1n 10n\n\
                .print tran I(YMEMRISTOR!MR1) N(YMEMRISTOR!MR1_X) N(YMEMRISTOR!MR1:R)\n\
                .end\n";

    let netlist = Netlist::parse_validated(deck)
        .expect("TEAM memristor and its Xyce output namespace parse and validate");
    assert_eq!(netlist.elements.len(), 1);
    let element = &netlist.elements[0];
    assert_eq!(element.name, "YMEMRISTOR!MR1");
    assert_eq!(element.nodes, ["IN", "0"]);
    match &element.kind {
        ElementKind::XyceMemristor {
            model,
            instance_params,
            deferred_params,
        } => {
            assert_eq!(model, "MRM1");
            assert_eq!(instance_params, &[("IVRELATION".to_string(), 1.0)]);
            assert!(deferred_params.is_empty());
        }
        other => panic!("expected TEAM memristor, got {other:?}"),
    }
}

#[test]
fn xyce_memristor_family_selection_runs_native_pem_oracles() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("xyce")
        .canonicalize()
        .expect("vendored Xyce regression root exists");
    let runner = XyceTestRunner::new(&root, XyceRunnerConfig::default());

    for relative in [
        "Netlists/MEMRISTOR/memristorPEM1.cir",
        "Netlists/MEMRISTOR/memristorPEM1wIC.cir",
        "Netlists/MEMRISTOR/memristorPEM2.cir",
    ] {
        let result = runner.run_test(root.join(relative));
        assert!(
            result.passed && !result.expected_unsupported,
            "{relative} must run as a native PEM numeric oracle, got {result:?}"
        );
        assert_ne!(result.contract, "unsupported_xyce_contract");
        assert!(result.mismatches.is_empty());
    }
}

#[test]
fn xyce_pem_whitespace_table_trajectory_matches_the_legacy_parser_contract() {
    let deck = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/xyce/Netlists/MEMRISTOR/memristorPEM2.cir")
        .canonicalize()
        .expect("PEM2 deck exists");
    let netlist = Netlist::parse_file(&deck).expect("PEM2 deck parses with source-relative tables");
    let defaults = SimulationConfig::default();
    let mut convergence_config = ConvergenceConfig::robust();
    convergence_config.voltage_reltol = 1.0e-4;
    let config = SimulationConfig {
        max_iterations: defaults.max_iterations.max(1200),
        convergence_config,
        spice_dialect: SpiceDialect::Xyce,
        numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
        temperature: 300.15,
        transient_initial_timestep: Some(1.0e-10),
        integration_method: IntegrationMethod::Trapezoidal,
        ..defaults
    };
    let result = Engine::new(config)
        .run_tran(&netlist, 6.0e-3, 1.0 / (100.0 * 64.0))
        .expect("native PEM2 transient converges");
    let state = result
        .try_voltage_waveform_named("YMEMRISTOR!MR1_X")
        .expect("PEM state waveform exists");
    for (target_time, expected_state) in [
        (2.0e-4, 0.458),
        (4.0e-4, 0.773),
        (1.0e-3, 0.918),
        (2.0e-3, 0.931),
        (3.0e-3, 0.938),
        (4.0e-3, 0.942),
        (5.0e-3, 0.965),
    ] {
        let (index, actual_time) = result
            .time
            .iter()
            .enumerate()
            .min_by(|(_, lhs), (_, rhs)| {
                (*lhs - target_time)
                    .abs()
                    .total_cmp(&(*rhs - target_time).abs())
            })
            .map(|(index, time)| (index, *time))
            .expect("PEM state time grid is nonempty");
        assert!(
            (state[index] - expected_state).abs() <= 5.0e-2,
            "legacy DAT state at t={actual_time:.12e} was {:.12e}, expected approximately {expected_state:.12e}",
            state[index]
        );
    }
    let final_state = *state.last().expect("PEM state waveform is nonempty");
    assert!(
        (final_state - 1.101_333_28).abs() <= 1.0e-2,
        "legacy DAT parser trajectory ended at {final_state:.12e}"
    );
}

#[test]
fn xyce_team_model_parameters_require_scalar_numeric_values() {
    let deck = "TEAM scalar model-parameter policy\n\
                V1 in 0 0\n\
                .model mrm1 memristor level=2 ron=[50 60]\n\
                YMEMRISTOR mr1 in 0 mrm1\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM vector-value deck validates");
    let message = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("a scalar TEAM parameter must reject a vector value")
        .to_string();
    assert!(
        message.contains("RON")
            && message.contains("vector-valued")
            && message.contains("scalar numeric"),
        "error must identify the scalar TEAM parameter contract: {message}"
    );
}

#[test]
fn xyce_team_memristor_hierarchy_resolves_params_and_local_model_scope() {
    let deck = "hierarchical Xyce TEAM memristor\n\
                X1 in 0 cell PARAMS: relation=1\n\
                .subckt cell p n PARAMS: relation=0\n\
                .model local_team memristor level=2 ron=50 roff=1k\n\
                ymemristor state p n local_team ivrelation={relation}\n\
                .ends\n\
                .end\n";

    let netlist = Netlist::parse(deck).expect("hierarchical TEAM memristor parses");
    let body = netlist.subcircuits[0]
        .elements()
        .next()
        .expect("body element");
    match &body.kind {
        ElementKind::XyceMemristor {
            model,
            instance_params,
            deferred_params,
        } => {
            assert_eq!(model, "cell::LOCAL_TEAM");
            assert!(instance_params.is_empty());
            assert_eq!(
                deferred_params,
                &[("IVRELATION".to_string(), "relation".to_string())]
            );
        }
        other => panic!("expected deferred TEAM memristor, got {other:?}"),
    }

    let flattened =
        flatten_netlist_with_models(&netlist).expect("hierarchical TEAM memristor flattens");
    let element = &flattened.elements[0];
    assert_eq!(element.name, "X1.YMEMRISTOR!STATE");
    match &element.kind {
        ElementKind::XyceMemristor {
            model,
            instance_params,
            deferred_params,
        } => {
            assert_eq!(model, "cell::LOCAL_TEAM");
            assert!(
                netlist
                    .models
                    .iter()
                    .any(|candidate| candidate.name == *model),
                "the resolved subcircuit-local model must remain available to construction"
            );
            assert_eq!(instance_params, &[("IVRELATION".to_string(), 1.0)]);
            assert!(deferred_params.is_empty());
        }
        other => panic!("expected flattened TEAM memristor, got {other:?}"),
    }
}

#[test]
fn xyce_team_generated_names_reject_authored_node_collisions_order_independently() {
    let decks = [
        (
            "state",
            "TEAM state namespace collision before device\n\
             VCOLLIDE ymemristor!mr1_x 0 0\n\
             .model mrm1 memristor level=2\n\
             YMEMRISTOR mr1 in 0 mrm1\n\
             .op\n\
             .end\n",
        ),
        (
            "store",
            "TEAM store namespace collision after device\n\
             .model mrm1 memristor level=2\n\
             YMEMRISTOR mr1 in 0 mrm1\n\
             RCOLLIDE YMEMRISTOR!MR1.R 0 1\n\
             .op\n\
             .end\n",
        ),
    ];

    for (namespace_kind, deck) in decks {
        let netlist = Netlist::parse_validated(deck).expect("collision fixture parses");
        let message = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect_err("authored nodes must not alias generated TEAM namespaces")
            .to_string();
        assert!(
            message.contains("YMEMRISTOR!MR1")
                && message.contains(namespace_kind)
                && message.contains("collides with authored node")
                && message.contains("case-insensitively"),
            "collision error must identify the reserved TEAM namespace: {message}"
        );
    }
}

#[test]
fn xyce_pem_reserves_the_shared_memristor_generated_namespace() {
    let positive = "virtual://pem/y-policy-namespace-positive";
    let negative = "virtual://pem/y-policy-namespace-negative";
    register_data_file(positive, "0,1\n1,0\n").expect("register PEM positive table");
    register_data_file(negative, "0,0\n1,1\n").expect("register PEM negative table");
    let deck = "PEM namespace boundary\n\
                VCOLLIDE ymemristor!mr1_x 0 0\n\
                .model pem memristor level=4 fxpdata=virtual://pem/y-policy-namespace-positive fxmdata=virtual://pem/y-policy-namespace-negative\n\
                YMEMRISTOR mr1 in 0 pem\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("PEM namespace fixture parses");
    let message = Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect_err("PEM must reserve the shared generated state namespace")
        .to_string();
    unregister_data_file(positive).expect("unregister PEM positive table");
    unregister_data_file(negative).expect("unregister PEM negative table");
    assert!(
        message.contains("Xyce memristor")
            && message.contains("state")
            && message.contains("collides with authored node"),
        "PEM must share the canonical Xyce memristor namespace: {message}"
    );
}

#[test]
fn xyce_pem_loads_virtual_tables_and_reports_malformed_resources() {
    let positive = "virtual://pem/y-policy-load-positive";
    let negative = "virtual://pem/y-policy-load-negative";
    register_data_file(positive, "0,1\n1,0\n").expect("register PEM positive table");
    register_data_file(negative, "0,0\n1,1\n").expect("register PEM negative table");

    let deck = "PEM virtual table resource\n\
                V1 in 0 0.1\n\
                .model pem memristor level=4 fxpdata=virtual://pem/y-policy-load-positive fxmdata=virtual://pem/y-policy-load-negative\n\
                YMEMRISTOR mr1 in 0 pem\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("PEM virtual-resource deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("PEM reads registered virtual tables");
    assert_eq!(
        result
            .try_voltage_named("YMEMRISTOR!MR1_X")
            .expect("PEM state exists")
            .to_bits(),
        1.0f64.to_bits()
    );

    register_data_file(positive, "0,1\n0,0\n").expect("replace with malformed PEM table");
    let message = Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect_err("non-increasing PEM table abscissae must fail closed")
        .to_string();
    unregister_data_file(positive).expect("unregister PEM positive table");
    unregister_data_file(negative).expect("unregister PEM negative table");
    assert!(
        message.contains("PEM memristor")
            && message.contains("FXPDATA")
            && message.contains(positive)
            && message.contains("strictly increasing"),
        "PEM table diagnostic must preserve parameter and resource context: {message}"
    );
}

#[test]
fn xyce_pem_dc_resistance_store_retains_its_last_defined_value() {
    let positive = "virtual://pem/y-policy-store-positive";
    let negative = "virtual://pem/y-policy-store-negative";
    register_data_file(positive, "0,1\n1,0\n").expect("register PEM positive table");
    register_data_file(negative, "0,0\n1,1\n").expect("register PEM negative table");
    let deck = "PEM DC store persistence\n\
                V1 in 0 0.1\n\
                .model pem memristor level=4 fxpdata=virtual://pem/y-policy-store-positive fxmdata=virtual://pem/y-policy-store-negative\n\
                YMEMRISTOR mr1 in 0 pem\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("PEM store fixture parses");
    let points = Engine::default()
        .run_dc_sweep(&netlist, "V1", 0.1, 0.0, -0.1)
        .expect("PEM store sweep runs");
    unregister_data_file(positive).expect("unregister PEM positive table");
    unregister_data_file(negative).expect("unregister PEM negative table");

    assert_eq!(points.len(), 2);
    let defined = points[0]
        .1
        .try_dc_observable_named("N(YMEMRISTOR!MR1:R)")
        .expect("defined resistance store exists");
    let held = points[1]
        .1
        .try_dc_observable_named("N(YMEMRISTOR!MR1:R)")
        .expect("held resistance store exists");
    assert!(defined.is_finite() && defined != 0.0);
    assert_eq!(held.to_bits(), defined.to_bits());
}

#[test]
fn xyce_pem_pss_analysis_fails_closed() {
    let positive = "virtual://pem/y-policy-pss-positive";
    let negative = "virtual://pem/y-policy-pss-negative";
    register_data_file(positive, "0,1\n1,0\n").expect("register PEM positive table");
    register_data_file(negative, "0,0\n1,1\n").expect("register PEM negative table");
    let deck = "PEM PSS policy\n\
                V1 in 0 SIN(0 0.1 1k)\n\
                .model pem memristor level=4 fxpdata=virtual://pem/y-policy-pss-positive fxmdata=virtual://pem/y-policy-pss-negative\n\
                YMEMRISTOR mr1 in 0 pem\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("PEM PSS deck validates");
    let message = Engine::new(SimulationConfig::default())
        .run_pss(&netlist, rspice_core::analysis::PssConfig::default())
        .expect_err("PEM PSS must fail until its periodic state contract is implemented")
        .to_string();
    unregister_data_file(positive).expect("unregister PEM positive table");
    unregister_data_file(negative).expect("unregister PEM negative table");
    assert!(
        message.contains("PEM") && message.contains("periodic dynamic-state"),
        "error must identify the unsupported PEM PSS contract: {message}"
    );
}

#[test]
fn xyce_team_generated_names_reject_cross_instance_aliases() {
    let deck = "TEAM generated namespace alias\n\
                V1 in 0 0\n\
                V2 in2 0 0\n\
                .model team memristor level=2\n\
                YMEMRISTOR a:b in 0 team\n\
                YMEMRISTOR a.b in2 0 team\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM alias fixture parses");
    let message = Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect_err("two TEAM devices must not share a generated namespace alias")
        .to_string();
    assert!(
        message.contains("flattened element name 'YMEMRISTOR!A.B'")
            && message
                .contains("collides with an existing element in the same hierarchical expansion"),
        "error must identify the cross-instance generated-name alias: {message}"
    );
}

#[test]
fn xyce_memristor_private_capacitor_has_internal_provenance_and_is_not_an_authored_device() {
    let deck = "TEAM private capacitor provenance\n\
                V1 in 0 0.1\n\
                C1 in 0 1p\n\
                .model mrm1 memristor level=2\n\
                YMEMRISTOR mr1 in 0 mrm1\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM provenance fixture validates");
    let circuit = Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect("TEAM provenance fixture builds");
    let capacitors = circuit.capacitor_storage();

    assert_eq!(
        capacitors.len(),
        2,
        "authored and private capacitors are stored"
    );
    assert_eq!(capacitors.authored_len(), 1);
    assert!(!capacitors.is_internal(0));
    assert!(capacitors.is_internal(1));
    assert_eq!(capacitors.names[0], "C1");
    assert_eq!(
        capacitors.names[1],
        "__RSPICE_XYCE_MEMRISTOR_Q!YMEMRISTOR!MR1"
    );
    assert_eq!(
        circuit.device_count(),
        3,
        "V1, C1, and the TEAM instance are authored devices; its private Q(x) companion is not"
    );

    let cloned = circuit.clone();
    assert_eq!(
        cloned.capacitor_storage().internal,
        capacitors.internal,
        "private-capacitor provenance must survive circuit snapshots/clones"
    );
}

#[test]
fn ordinary_yline_transmission_line_still_parses() {
    let deck = "* ordinary Y-line transmission line\n\
                Y1 in 0 out 0 Z0=50 TD=1n\n\
                .op\n\
                .end\n";

    let netlist = Netlist::parse(deck).expect("ordinary Y-line transmission line parses");
    assert_eq!(netlist.elements.len(), 1);
    assert_eq!(netlist.elements[0].name, "Y1");
}

#[test]
fn xyce_team_memristor_transient_exposes_only_the_physical_branch_current() {
    let deck = "TEAM transient output contract\n\
                V1 in 0 0.1\n\
                .model mrm1 memristor level=2 ron=50 roff=1k xon=0 xoff=1\n\
                YMEMRISTOR mr1 in 0 mrm1 ivrelation=0\n\
                .tran 1n 4n\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM transient deck validates");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 4.0e-9, 1.0e-9)
        .expect("TEAM transient runs");

    let branch_index = result
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("YMEMRISTOR!mr1"))
        .expect("the physical TEAM branch current is public");
    assert!(
        result
            .branch_names
            .iter()
            .all(|name| !name.starts_with("__RSPICE_TEAM_Q!")),
        "the private integration companion must not leak into output"
    );
    assert_eq!(
        result.branch_currents[branch_index].len(),
        result.time.len()
    );
    assert!(
        result.branch_currents[branch_index]
            .iter()
            .all(|current| current.is_finite()),
        "accepted TEAM branch-current samples must be finite"
    );
    let resistance = result
        .try_store_waveform_named("YMEMRISTOR!MR1:R")
        .expect("TEAM resistance store waveform is public");
    assert_eq!(resistance.len(), result.time.len());
    assert!(resistance.iter().all(|value| value.is_finite()));
}

#[test]
fn xyce_team_memristor_dc_uses_the_physical_state_equation_and_store_outputs() {
    let deck = "TEAM DC equation and output contract\n\
                V1 in 0 0.1\n\
                .model mrm1 memristor level=2 ron=50 roff=150 xon=0 xoff=1\n\
                + ion=-1m ioff=1m kon=-1 koff=1 alphaon=1 alphaoff=1 wt=0\n\
                YMEMRISTOR mr1 in 0 mrm1\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM DC deck validates");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("biased TEAM DC operating point converges");

    let x = result
        .try_voltage_named("YMEMRISTOR!MR1_X")
        .expect("TEAM state is an MNA unknown");
    assert!((x - 0.5).abs() <= 1.0e-8, "physical DC state is {x}");
    assert_eq!(
        result.node_index_named("YMEMRISTOR!MR1:R"),
        None,
        "resistance is a store output, not an MNA unknown"
    );
    let resistance = result
        .try_dc_observable_named("N(YMEMRISTOR!MR1:R)")
        .expect("TEAM DC resistance store is available");
    let current = result
        .try_dc_observable_named("I(YMEMRISTOR!MR1)")
        .expect("TEAM DC lead current is available");
    assert!((resistance - 100.0).abs() <= 1.0e-6);
    assert!((current - 1.0e-3).abs() <= 1.0e-11);
}

#[test]
fn xyce_team_deadband_gauge_and_active_dc_root_are_independent_of_nodal_gmin() {
    let deadband = Netlist::parse_validated(
        "TEAM deadband gauge\n\
         V1 in 0 0\n\
         .model mrm1 memristor level=2 ion=-8.9u\n\
         YMEMRISTOR mr1 in 0 mrm1\n\
         .op\n\
         .end\n",
    )
    .expect("TEAM deadband fixture validates");
    let mut zero_gmin = SimulationConfig::default();
    zero_gmin.convergence_config.gmin_target = 0.0;
    let deadband_result = Engine::new(zero_gmin.clone())
        .run_dc_op(&deadband)
        .expect("rank-deficient deadband receives its explicit DC gauge");
    assert_eq!(
        deadband_result
            .try_voltage_named("YMEMRISTOR!MR1_X")
            .expect("TEAM state exists")
            .to_bits(),
        0.0f64.to_bits()
    );

    let active = Netlist::parse_validated(
        "TEAM GMIN-invariant active root\n\
         V1 in 0 0.1\n\
         .model mrm1 memristor level=2 ron=50 roff=150 xon=0 xoff=1\n\
         + ion=-1m ioff=1m kon=-1 koff=1 alphaon=1 alphaoff=1 wt=0\n\
         YMEMRISTOR mr1 in 0 mrm1\n\
         .op\n\
         .end\n",
    )
    .expect("TEAM active-root fixture validates");
    let zero_root = Engine::new(zero_gmin)
        .run_dc_op(&active)
        .expect("zero-GMIN active root converges")
        .try_voltage_named("YMEMRISTOR!MR1_X")
        .expect("TEAM state exists");

    let mut large_gmin = SimulationConfig::default();
    large_gmin.convergence_config.gmin_target = 1.0e-2;
    large_gmin.convergence_config.gmin_initial = 1.0e-2;
    let large_root = Engine::new(large_gmin)
        .run_dc_op(&active)
        .expect("large electrical GMIN cannot perturb the TEAM state row")
        .try_voltage_named("YMEMRISTOR!MR1_X")
        .expect("TEAM state exists");
    assert!((zero_root - 0.5).abs() <= 1.0e-8);
    assert!((large_root - zero_root).abs() <= 1.0e-10);
}

#[test]
fn xyce_team_transient_state_trajectory_is_independent_of_nodal_gmin() {
    let netlist = Netlist::parse_validated(
        "TEAM transient GMIN invariance\n\
         V1 in 0 0.1\n\
         .model mrm1 memristor level=2 ron=50 roff=150 xon=0 xoff=1\n\
         + ion=-1m ioff=1m kon=-1 koff=1 alphaon=1 alphaoff=1 wt=0\n\
         YMEMRISTOR mr1 in 0 mrm1\n\
         .tran 1m 4m\n\
         .end\n",
    )
    .expect("TEAM transient GMIN fixture validates");

    let run = |gmin: f64| {
        let mut config = SimulationConfig::default();
        config.convergence_config.gmin_target = gmin;
        config.convergence_config.gmin_initial = gmin;
        Engine::new(config)
            .run_tran(&netlist, 4.0e-3, 1.0e-3)
            .expect("TEAM transient trajectory converges")
    };
    let zero = run(0.0);
    let large = run(1.0e-2);
    assert_eq!(zero.time, large.time);
    let zero_r = zero
        .try_store_waveform_named("YMEMRISTOR!MR1:R")
        .expect("zero-GMIN resistance trace exists");
    let large_r = large
        .try_store_waveform_named("YMEMRISTOR!MR1:R")
        .expect("large-GMIN resistance trace exists");
    assert_eq!(zero_r.len(), large_r.len());
    for (index, (&expected, &actual)) in zero_r.iter().zip(large_r).enumerate() {
        assert!(
            (actual - expected).abs() <= 1.0e-9,
            "electrical GMIN perturbed TEAM resistance at sample {index}: {expected} vs {actual}"
        );
    }
}

#[test]
fn xyce_team_memristor_malformed_stochastic_selector_fails_closed_exactly() {
    let deck = "TEAM stochastic policy\n\
                V1 in 0 0\n\
                .model mrm1 memristor level=2 resnoise=1e-16\n\
                YMEMRISTOR mr1 in 0 mrm1\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM stochastic deck validates");
    let message = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("a non-boolean stochastic selector must fail closed")
        .to_string();
    assert!(
        message.contains("RESNOISE") && message.contains("0 or 1"),
        "error must identify the malformed stochastic selector: {message}"
    );
}

#[test]
fn xyce_team_memristor_small_signal_analysis_fails_closed() {
    let deck = "TEAM AC policy\n\
                V1 in 0 0.1 AC 1\n\
                .model mrm1 memristor level=2\n\
                YMEMRISTOR mr1 in 0 mrm1\n\
                .ac dec 1 1 10\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM AC deck validates");
    let message = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0])
        .expect_err("TEAM small-signal analysis must fail until it is implemented")
        .to_string();
    assert!(
        message.contains("TEAM") && message.contains("small-signal"),
        "error must identify the unsupported TEAM small-signal contract: {message}"
    );
}

#[test]
fn xyce_team_memristor_pss_analysis_fails_closed() {
    let deck = "TEAM PSS policy\n\
                V1 in 0 SIN(0 0.1 1k)\n\
                .model mrm1 memristor level=2\n\
                YMEMRISTOR mr1 in 0 mrm1\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM PSS deck validates");
    let message = Engine::new(SimulationConfig::default())
        .run_pss(&netlist, rspice_core::analysis::PssConfig::default())
        .expect_err("TEAM PSS must fail until its periodic state contract is implemented")
        .to_string();
    assert!(
        message.contains("TEAM") && message.contains("periodic dynamic-state"),
        "error must identify the unsupported TEAM PSS contract: {message}"
    );
}

#[test]
fn xyce_team_memristor_transient_solves_from_a_dc_operating_point() {
    // A constant bias drives the TEAM state row far past IOFF, where its only
    // root has a vanishing derivative. Xyce 7.10 aborts this deck with
    // "Numerically singular matrix found by Amesos"; RSpice gauges the hidden
    // state to XON at the operating point instead, so no UIC is required.
    let deck = "team memristor probe\n\
                .model mrm1 memristor level=2 ron=50 roff=1k\n\
                ymemristor mr1 in 0 mrm1 ivrelation=1\n\
                V1 in 0 DC 0.2\n\
                .tran 1n 100n\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM probe deck validates");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 100.0e-9, 1.0e-9)
        .expect("TEAM transient starts from a DC operating point without UIC");

    assert!(
        result.time.len() > 50,
        "TEAM transient should advance a full time grid, got {} points",
        result.time.len()
    );
    let state = result
        .try_voltage_waveform_named("YMEMRISTOR!MR1_X")
        .expect("TEAM state waveform exists");

    // XON defaults to zero, so the gauged operating point is x=0 and R=RON.
    // That is exactly the operating point Xyce reaches on the decks it can
    // start, and the kinetics move x by only ~3e-15 over 100 ns here.
    assert!(
        state[0].abs() <= 1.0e-9,
        "gauged operating-point state should be XON=0, got {:.12e}",
        state[0]
    );
    let bias = result
        .try_voltage_waveform_named("IN")
        .expect("bias node waveform exists");
    for (index, time) in result.time.iter().enumerate() {
        assert!(
            (bias[index] - 0.2).abs() <= 1.0e-9,
            "bias should hold 0.2 V at t={time:.12e}, got {:.12e}",
            bias[index]
        );
        assert!(
            state[index].abs() <= 1.0e-9,
            "state should stay near XON at t={time:.12e}, got {:.12e}",
            state[index]
        );
    }
}

#[test]
fn xyce_team_memristor_operating_point_reports_ron_at_xon() {
    let deck = "team memristor operating point\n\
                .model mrm1 memristor level=2 ron=50 roff=1k\n\
                ymemristor mr1 in 0 mrm1 ivrelation=1\n\
                V1 in 0 DC 0.2\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse_validated(deck).expect("TEAM .op deck validates");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("TEAM DC operating point is well posed without UIC");
    let state = result
        .try_voltage_named("YMEMRISTOR!MR1_X")
        .expect("TEAM state node is solved at the operating point");
    assert!(
        state.abs() <= 1.0e-9,
        "operating point should gauge the state to XON=0, got {state:.12e}"
    );
    let bias = result
        .try_voltage_named("IN")
        .expect("bias node is solved at the operating point");
    assert!(
        (bias - 0.2).abs() <= 1.0e-9,
        "bias node should hold 0.2 V, got {bias:.12e}"
    );

    // Gauging to XON puts the device at RON, so the reported store and lead
    // current are the pristine-state values rather than an arbitrary root.
    let resistance = result
        .try_dc_observable_named("N(YMEMRISTOR!MR1:R)")
        .expect("TEAM DC resistance store is available");
    assert!(
        (resistance - 50.0).abs() <= 1.0e-6,
        "operating point should report RON=50, got {resistance:.12e}"
    );
    let current = result
        .try_dc_observable_named("I(YMEMRISTOR!MR1)")
        .expect("TEAM DC lead current is available");
    assert!(
        (current - 4.0e-3).abs() <= 1.0e-12,
        "operating point current should be 0.2V/RON=4mA, got {current:.12e}"
    );
}

#[test]
fn xyce_team_memristor_runs_the_native_canonical_oracle() {
    // Xyce's own TEAM deck has no UIC and starts from a zero-current operating
    // point, which the gauge must reproduce bit-for-bit against the vendored
    // baseline rather than merely converge on.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests")
        .join("xyce")
        .canonicalize()
        .expect("vendored Xyce regression root exists");
    let runner = XyceTestRunner::new(&root, XyceRunnerConfig::default());
    let relative = "Netlists/MEMRISTOR/memristorTEAM_test.cir";
    let result = runner.run_test(root.join(relative));
    assert!(
        result.passed && !result.expected_unsupported,
        "{relative} must run as a native TEAM numeric oracle, got {result:?}"
    );
    assert_ne!(result.contract, "unsupported_xyce_contract");
    assert!(result.mismatches.is_empty());
}

#[test]
fn xyce_pem_memristor_transient_solves_from_a_dc_operating_point() {
    // PEM's operating point is the `x - XO` gauge with a unit diagonal, so it
    // never shares the TEAM state row's DC degeneracy. Pin that under the same
    // constant bias that TEAM needed the gauge for.
    let table_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/xyce/Netlists/MEMRISTOR")
        .canonicalize()
        .expect("vendored PEM tables exist");
    let positive = table_dir.join("fxp_table.csv");
    let negative = table_dir.join("fxm_table.csv");
    let deck = format!(
        "PEM memristor DC operating point\n\
         .model mrm1 memristor level=4\n\
         + fxpdata={} fxmdata={}\n\
         + I1=85.37e-6 I2=90.16e-6 V1=0.265 V2=0.265 G0=130.72e-6\n\
         + VP=0.7 VN=1.0 d1=9.87 d2=-4.82 C1=1000 C2=1000\n\
         YMEMRISTOR mr1 in 0 mrm1 xo=0.25\n\
         V1 in 0 DC 0.2\n\
         .tran 1u 100u\n\
         .end\n",
        positive.display(),
        negative.display()
    );
    let netlist = Netlist::parse_validated(&deck).expect("PEM constant-bias deck validates");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 100.0e-6, 1.0e-6)
        .expect("PEM transient starts from a DC operating point without UIC");
    let state = result
        .try_voltage_waveform_named("YMEMRISTOR!MR1_X")
        .expect("PEM state waveform exists");
    assert!(
        (state[0] - 0.25).abs() <= 1.0e-8,
        "PEM operating point should gauge the state to XO=0.25, got {:.12e}",
        state[0]
    );
    assert!(
        state.iter().all(|value| value.is_finite()),
        "PEM state trajectory must stay finite"
    );
}
