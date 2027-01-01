//! Explicit physical tolerances must reach the assembled equations.
use super::veriloga_source_fixture::Fixture;
use rspice_core::{
    Engine, Netlist, SimulationConfig, analysis::PssConfig, config::NumericalPolicy,
};
use rspice_veriloga_runtime::NatureTolerances;

const SOURCE: &str = r#"
discipline precise;
  potential Voltage;
  flow Current;
  potential.abstol = 1e-18;
  flow.abstol = 1e-24;
enddiscipline
module rootnet(p);
  inout p;
  precise p;
  analog I(p) <+ 1e-14*(exp(V(p)*1e10)-4.0);
endmodule
module mixedroot(p);
  inout p;
  electrical p;
  reg clk;
  initial clk=0;
  analog I(p)<+clk*1e-14;
  rootnet u(p);
endmodule
"#;

#[test]
fn deck_aliases_reduce_the_two_physical_limits_in_either_order() {
    let fixture = Fixture::new("node_limits");
    let source = fixture.write("root.vams", SOURCE);
    let cell = fixture.write(
        "cell.va",
        r#"
discipline volt_only;
  potential Voltage;
  flow Current;
  potential.abstol = 1e-19;
enddiscipline
module cell2(a,b);
  inout a,b;
  volt_only a,b,mid;
  analog begin
    I(a,mid)<+V(a,mid);
    I(mid,b)<+V(mid,b);
  end
endmodule"#,
    );
    for instances in [
        "X1 p mixedroot\nX2 p 0 cell2",
        "X2 p 0 cell2\nX1 p mixedroot",
    ] {
        let net = Netlist::parse(&format!(
            "* shared terminal\n{instances}\nR1 free 0 1k\n.va \"{}\" mixedroot module=mixedroot\n.va \"{}\" cell2\n.end\n",
            source.to_string_lossy().replace('\\', "/"),
            cell.to_string_lossy().replace('\\', "/"),
        )).unwrap();
        let circuit = Engine::default().build_circuit(&net).unwrap();
        let p = circuit.get_node_by_name("p").unwrap();
        let free = circuit.get_node_by_name("free").unwrap();
        assert_eq!(
            circuit.node_nature_tolerances(p),
            NatureTolerances {
                potential: Some(1e-19),
                flow: Some(1e-24),
            }
        );
        assert_eq!(
            circuit.node_nature_tolerances(0),
            NatureTolerances::default()
        );
        assert_eq!(
            circuit.node_nature_tolerances(free),
            NatureTolerances::default()
        );
        let internal: Vec<_> = (1..=circuit.num_nodes())
            .filter(|&node| node != p && node != free)
            .map(|node| circuit.node_nature_tolerances(node))
            .filter(|limits| !limits.is_empty())
            .collect();
        assert_eq!(
            internal,
            [NatureTolerances {
                potential: Some(1e-19),
                flow: None
            }]
        );
    }
}

#[test]
fn automatically_chosen_ground_does_not_inherit_or_displace_a_limit() {
    let fixture = Fixture::new("ground_limits");
    let file = fixture.write(
        "pair.va",
        r#"
discipline small_current;
  potential Voltage;
  flow Current;
  flow.abstol = 1e-21;
enddiscipline
module pair(a,b);
  inout a,b;
  small_current a,b;
  analog I(a,b)<+1e-4*V(a,b);
endmodule"#,
    );
    let net = Netlist::parse(&format!(
        "* automatic reference\nV1 src ref 1\nR1 src out 10k\nX1 out ref pair\nR2 spare ref 10k\n.va \"{}\" pair\n.op\n.end\n",
        file.to_string_lossy().replace('\\', "/"),
    )).unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&net).unwrap();
    assert_eq!(circuit.get_node_by_name("ref"), Some(0));
    for name in ["src", "out", "spare", "ref"] {
        let node = circuit.get_node_by_name(name).unwrap();
        assert_eq!(
            circuit.node_nature_tolerances(node),
            NatureTolerances {
                potential: None,
                flow: (name == "out").then_some(1e-21)
            },
            "{name}"
        );
    }
    let v = engine
        .run_dc_op(&net)
        .unwrap()
        .try_voltage_named("out")
        .unwrap();
    assert!((v - 0.5).abs() < 1e-7, "divider output {v}");
}

#[test]
fn mixed_tiny_current_root_honors_leaf_discipline() {
    for (potential, flow) in [(true, true), (true, false), (false, true)] {
        for clk in [0, 1] {
            let fixture = Fixture::new("mixedroot");
            let mut text = SOURCE.replace("clk=0", &format!("clk={clk}"));
            if !potential {
                text = text.replace("potential.abstol = 1e-18;", "");
            }
            if !flow {
                text = text.replace("flow.abstol = 1e-24;", "");
            }
            let source = fixture.write("root.vams", &text);
            let net = Netlist::parse(&format!(
            "* tiny root\nX1 p mixedroot\n.va \"{}\" mixedroot module=mixedroot\n.options reltol=1e-6\n.op\n.end\n",
            source.to_string_lossy().replace('\\', "/"),
        )).unwrap();
            let expected = (4.0 - clk as f64).ln() / 1e10;
            for policy in [NumericalPolicy::NATIVE, NumericalPolicy::XYCE] {
                let engine = Engine::new(SimulationConfig {
                    numerical_policy: Some(policy),
                    ..Default::default()
                });
                let description =
                    format!("{policy:?}, clk={clk}, potential={potential}, flow={flow}");
                let circuit = engine.build_circuit(&net).unwrap();
                let p = circuit.get_node_by_name("p").unwrap();
                assert_eq!(
                    circuit.node_nature_tolerances(p),
                    NatureTolerances {
                        potential: potential.then_some(1e-18),
                        flow: flow.then_some(1e-24)
                    }
                );
                let check = |v: f64| {
                    // Re-evaluate both physical branches independently of the
                    // solver's stamped rows and its convergence diagnostics.
                    let a = 1e-14 * ((1e10 * v).exp() - 4.);
                    let b = 1e-14 * clk as f64;
                    let bound = if flow { 1e-24 } else { 1e-12 };
                    let ratio = (a + b).abs() / (bound + 1e-6 * a.abs().max(b));
                    assert!(ratio <= 1., "{description} at {v:e}, KCL ratio {ratio:e}");
                    assert!(
                        (v / expected - 1.0).abs() <= 5e-6,
                        "{description}, got {v:e}, expected {expected:e}"
                    );
                };
                check(
                    engine
                        .run_dc_op(&net)
                        .unwrap()
                        .try_voltage_named("p")
                        .unwrap(),
                );
                let tran = engine.run_tran(&net, 1e-9, 2e-10).unwrap();
                let wave = tran.try_voltage_waveform_named("p").unwrap();
                assert!(wave.len() >= 5);
                for &v in wave {
                    check(v);
                }
                let orbit = engine
                    .run_pss(&net, PssConfig::new(1e9).with_harmonics(2))
                    .unwrap_or_else(|error| panic!("{description}: {error}"))
                    .result;
                let index = orbit
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("p"))
                    .unwrap();
                let samples = &orbit.waveforms[index].values;
                assert!(!samples.is_empty());
                for &v in samples {
                    check(v);
                }
            }
        }
    }
}

/// Xyce chooses its steps without reading the tolerances a model declares, so
/// in its policy a resistor written in Verilog-A takes a built-in one's steps.
#[test]
fn xyce_steps_ignore_the_tolerances_a_model_declares() {
    let fixture = Fixture::new("xyce_steps");
    let source = fixture.write(
        "res.va",
        r#"
discipline stated;
  potential Voltage;
  flow Current;
  potential.abstol = 1e-6;
  flow.abstol = 1e-12;
enddiscipline
module vares(p,n); inout p,n; stated p,n; analog I(p,n)<+V(p,n)/1e3; endmodule
"#,
    );
    let source = source.to_string_lossy().replace('\\', "/");
    let times = |first: &str| {
        let net = Netlist::parse(&format!(
            "* ladder\nV1 in 0 SIN(0 10 1k)\n{first}\nC1 a 0 0.47u\nR2 a b 3.3k\nC2 b 0 10n\n\
             R3 b c 5.6k\nC3 c 0 1n\n.va \"{source}\" vares\n.tran 2n 2m\n.end\n"
        ))
        .unwrap();
        let engine = Engine::new(SimulationConfig {
            numerical_policy: Some(NumericalPolicy::XYCE),
            ..Default::default()
        });
        engine.run_tran(&net, 2e-3, 1e-4).unwrap().time
    };
    let (built_in, declared) = (times("R1 in a 1k"), times("X1 in a vares"));
    assert!(built_in.len() > 50, "{} points", built_in.len());
    assert_eq!(declared.len(), built_in.len());
    for (declared, built_in) in declared.iter().zip(&built_in) {
        assert!(
            (declared - built_in).abs() <= 1e-9 * 2e-3,
            "{declared:e} against {built_in:e}"
        );
    }
}
