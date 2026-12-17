//! End-to-end DC lifecycle pins for runtime-compiled Verilog-A devices.

use crate::model_outcome::RunWithOutcome;
use rspice_core::abort_signal::CountingAbort;
use rspice_core::engine::DcSweepRange;
use rspice_core::notice::{EngineNotice, NoticeCollector};
use rspice_core::{Engine, Netlist, NoAbort};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static MODEL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn write_model(name: &str, source: &str) -> PathBuf {
    let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "rspice_dc_lifecycle_{name}_{}_{sequence}.va",
        std::process::id()
    ));
    let mut file = std::fs::File::create(&path).expect("create model file");
    file.write_all(source.as_bytes()).expect("write model");
    path
}

fn deck_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn node_voltage(result: &rspice_core::solver::SimulationResult, name: &str) -> f64 {
    let index = result
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} is absent from {:?}", result.node_names));
    result.node_voltages[index]
}

#[test]
fn switch_branches_preserve_dc_ac_noise_and_multiplicity() {
    let model = write_model("switched_source", "module switched(p,q); inout p,q; electrical p,q;
        parameter integer mode=0; real process;
        analog begin
            process=white_noise(1,\"shared\");
            I(q)<+I(p);
            if(mode==0) I(p)<+3*V(p)+ddt(2*V(p))+process;
            else V(p)<+2*I(p)+ddt(4*I(p))+process;
            if(mode==2) begin I(p)<+5*V(p)+2*process; V(p)<+3*I(p)+3*process; V(p)<+4*I(p)+4*process; end
        end endmodule");
    for mode in 0..3 {
        for multiplicity in [1.0, 4.0] {
            let netlist=Netlist::parse_validated(&format!("* switched source\nI1 0 out DC 1 AC 1\nR1 probe 0 1\nX1 out probe switched mode={mode} m={multiplicity}\n.va \"{}\" switched\n.end\n",deck_path(&model))).unwrap();
            let engine = Engine::default();
            let resistance = match mode {
                0 => 1.0 / 3.0,
                1 => 2.0,
                _ => 7.0,
            };
            let dc = engine.run_dc_op(&netlist).unwrap();
            assert!(
                (node_voltage(&dc, "out") - resistance / multiplicity).abs() < 1e-8,
                "mode={mode}, m={multiplicity}: {dc:?}"
            );
            assert!((node_voltage(&dc, "probe") + 1.0).abs() < 1e-8);
            let frequency = 1.0 / std::f64::consts::TAU;
            let ac = engine.run_ac(&netlist, &[frequency]).unwrap();
            let out = ac[0]
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            let expected = match mode {
                0 => num_complex::Complex64::new(3.0, 2.0).inv(),
                1 => num_complex::Complex64::new(2.0, 4.0),
                _ => num_complex::Complex64::new(7.0, 0.0),
            } / multiplicity;
            assert!(
                (ac[0].voltages[out] - expected).norm() < 1e-8,
                "mode={mode}, m={multiplicity}: {:?}, expected {expected}",
                ac[0].voltages[out]
            );
            let circuit = engine.build_circuit(&netlist).unwrap();
            let output = circuit.get_node_by_name("out").unwrap();
            let noise = engine
                .run_noise(&netlist, output, &[frequency], 300.15)
                .unwrap();
            let expected = match mode {
                0 => 1.0 / 13.0,
                1 => 1.0,
                _ => 49.0,
            } / multiplicity;
            assert!(
                (noise[0].output_noise_density / expected - 1.0).abs() < 1e-8,
                "mode={mode}, m={multiplicity}: {:?}, expected {expected}",
                noise[0]
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn reversed_noise_flow_replaces_only_its_own_branch_potential_in_dc() {
    // Verilog-AMS 2023 §§4.6.4, 5.4.2 and 5.6.1.3. Reversing an unnamed
    // branch keeps its identity. A flow contribution replaces the short
    // even when its noise expression evaluates to zero in DC. A separate
    // named branch between the same nodes leaves the short in place.
    let model = write_model(
        "noise_links",
        r#"module noise_links(drive, shared, separate);
            inout drive, shared, separate;
            electrical drive, shared, separate;
            branch (separate, drive) aux_noise;
            analog begin
                V(drive, shared) <+ 0;
                I(shared, drive) <+ white_noise(1, "a");
                V(drive, separate) <+ 0;
                I(aux_noise) <+ white_noise(1, "b");
            end
        endmodule"#,
    );
    let netlist = Netlist::parse_validated(&format!(
        "* noise branches\nV1 in 0 1\nR1 open 0 1k\nR2 closed 0 1k\n\
         X1 in open closed noise_links\n.va \"{}\" noise_links\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let dc = Engine::default().run_dc_op(&netlist).unwrap();
    let _ = std::fs::remove_file(model);
    assert!(node_voltage(&dc, "open").abs() < 1e-9, "{dc:?}");
    assert!((node_voltage(&dc, "closed") - 1.0).abs() < 1e-9, "{dc:?}");
    let supply = dc.branch_current_named("V1").unwrap();
    assert!((supply + 1e-3).abs() < 1e-10, "{dc:?}");
}

#[test]
fn parallel_potential_branches_preserve_dc_ac_and_independent_noise() {
    for (name, source, resistance, noise) in [
        (
            "named_parallel",
            "module top(p); inout p; electrical p; branch(p) a,b; analog begin V(a)<+2*I(a)+white_noise(4,\"a\"); V(b)<+3*I(b)+white_noise(9,\"b\"); end endmodule",
            1.2,
            2.88,
        ),
        (
            "same_branch",
            "module top(p); inout p; electrical p; branch(p) a; analog begin V(a)<+2*I(a)+white_noise(4,\"a\"); V(a)<+3*I(a)+white_noise(9,\"b\"); end endmodule",
            5.0,
            13.0,
        ),
        (
            "instance_parallel",
            "module resistor(p); inout p; electrical p; parameter real r=2; analog V(p)<+r*I(p)+white_noise(r*r,\"thermal\"); endmodule module top(p); inout p; electrical p; resistor #(.r(2)) a(p); resistor #(.r(3)) b(p); endmodule",
            1.2,
            2.88,
        ),
    ] {
        let model = write_model(name, source);
        let netlist=Netlist::parse_validated(&format!("* parallel potential branches\nI1 0 out DC 1 AC 1\nX1 out top\n.va \"{}\" top module=top\n.end\n",deck_path(&model))).unwrap();
        let engine = Engine::default();
        let dc = engine.run_dc_op(&netlist).unwrap();
        assert!(
            (node_voltage(&dc, "out") - resistance).abs() < 1e-8,
            "{name}: {dc:?}"
        );
        for point in engine.run_ac(&netlist, &[0.0, 1.0, 1e6]).unwrap() {
            let output = point
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            let value = point.voltages[output];
            assert!(
                (value.re - resistance).abs() < 1e-8 && value.im.abs() < 1e-12,
                "{name}: {value:?}"
            );
        }
        let circuit = engine.build_circuit(&netlist).unwrap();
        let output = circuit.get_node_by_name("out").unwrap();
        for point in engine
            .run_noise(&netlist, output, &[1.0, 1e6], 300.15)
            .unwrap()
        {
            assert!(
                (point.output_noise_density / noise - 1.0).abs() < 1e-8,
                "{name}: {point:?}"
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn hierarchy_port_currents_preserve_dc_ac_and_independent_noise() {
    let model = write_model(
        "hierarchical_port_currents",
        "module leaf(p,n); inout p,n; electrical p,n; parameter real gain=1;
         analog I(p,n)<+gain*V(p,n)+white_noise(1,\"shot\"); endmodule
         module child(p,n,q); inout p,n,q; electrical p,n,q; parameter real gain=1;
         leaf #(.gain(gain)) inner(p,n); analog I(q,n)<+3*I(<p>); endmodule
         module top(p,n,q); inout p,n,q; electrical p,n,q;
         child #(.gain(1)) a(p,n,q); child #(.gain(2)) b(p,n,q); endmodule",
    );
    for (options, resistance) in [("", 1.0), (".options rshunt=2\n", 2.0 / 3.0)] {
        let netlist = Netlist::parse_validated(&format!(
            "* hierarchical branch currents\n{options}V1 in 0 DC 1 AC 1\nR1 out 0 1\nX1 in 0 out top\n.va \"{}\" top module=top\n.end\n", deck_path(&model)
        )).unwrap();
        let engine = Engine::default();
        let expected = -9.0 * resistance;
        let dc = engine.run_dc_op(&netlist).unwrap();
        assert!((node_voltage(&dc, "out") - expected).abs() < 1e-8);
        for point in engine.run_ac(&netlist, &[0.0, 1.0, 1e6]).unwrap() {
            let output = point
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            let value = point.voltages[output];
            assert!((value.re - expected).abs() < 1e-8 && value.im.abs() < 1e-12);
        }
        let circuit = engine.build_circuit(&netlist).unwrap();
        let output = circuit.get_node_by_name("out").unwrap();
        let expected_noise = 18.0 * resistance * resistance;
        for point in engine
            .run_noise(&netlist, output, &[1.0, 1e6], 300.15)
            .unwrap()
        {
            assert!(
                (point.output_noise_density / expected_noise - 1.0).abs() < 1e-8,
                "{point:?}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn flow_probe_feedback_preserves_dc_ac_noise_and_private_state_equations() {
    for feedback in [0.0, 0.1] {
        let model = write_model(
            "flow_probe_feedback",
            &format!(
                "module flow_probe_feedback(p,n,q); inout p,n,q; electrical p,n,q; analog begin
             I(q,n)<+3*I(p,n);
             I(p,n)<+2*V(p,n)+{feedback}*I(p,n)+white_noise(1,\"shot\");
             end endmodule"
            ),
        );
        for (options, resistance) in [("", 1.0), (".options rshunt=2\n", 2.0 / 3.0)] {
            let netlist = Netlist::parse_validated(&format!(
                "* simultaneous branch currents\n{options}V1 in 0 DC 1 AC 1\nR1 out 0 1\nX1 in 0 out flow_probe_feedback\n.va \"{}\" flow_probe_feedback\n.end\n", deck_path(&model)
            )).unwrap();
            let engine = Engine::default();
            let expected = -6.0 * resistance / (1.0 - feedback);
            let dc = engine.run_dc_op(&netlist).unwrap();
            assert!(
                (node_voltage(&dc, "out") - expected).abs() < 1e-8,
                "feedback={feedback}; {options}"
            );
            for point in engine.run_ac(&netlist, &[0.0, 1.0, 1e6]).unwrap() {
                let output = point
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .unwrap();
                let value = point.voltages[output];
                assert!(
                    (value.re - expected).abs() < 1e-8 && value.im.abs() < 1e-12,
                    "{value}"
                );
            }
            let circuit = engine.build_circuit(&netlist).unwrap();
            let output = circuit.get_node_by_name("out").unwrap();
            let expected_noise = (3.0 * resistance / (1.0 - feedback)).powi(2);
            for point in engine
                .run_noise(&netlist, output, &[1.0, 1e6], 300.15)
                .unwrap()
            {
                assert!(
                    (point.output_noise_density / expected_noise - 1.0).abs() < 1e-8,
                    "{point:?}"
                );
            }
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn disk_includes_select_modules_independently_of_model_aliases() {
    let model = write_model(
        "module_selection",
        r#"
module first_load(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule
module second_load(p,n); inout p,n; electrical p,n; analog I(p,n)<+2.0*V(p,n); endmodule
"#,
    );
    for reversed in [false, true, false] {
        let first = format!(
            ".va \"{}\" first_alias module=first_load",
            deck_path(&model)
        );
        let second = format!(
            ".va \"{}\" second_alias module=second_load",
            deck_path(&model)
        );
        let includes = if reversed {
            format!("{second}\n{first}")
        } else {
            format!("{first}\n{second}")
        };
        let deck = format!(
            "* Module selection\n{includes}\nI1 0 a 1\nI2 0 b 1\nX1 a 0 first_alias\nX2 b 0 second_alias\n.op\n.end\n"
        );
        let netlist = Netlist::parse_validated(&deck).unwrap();
        let engine = Engine::default();
        let result = engine.run_dc_op(&netlist).unwrap();
        assert!((node_voltage(&result, "a") - 1.0).abs() < 1e-8);
        assert!((node_voltage(&result, "b") - 0.5).abs() < 1e-8);
    }
    for selector in ["", " module=missing", " module=FIRST_LOAD"] {
        let deck = format!(
            "* Invalid selection must not reuse another module\n.va \"{}\" alias{selector}\nI1 0 a 1\nX1 a 0 alias\n.end\n",
            deck_path(&model)
        );
        let netlist = Netlist::parse_validated(&deck).unwrap();
        let error = Engine::default()
            .run_dc_op(&netlist)
            .expect_err("missing, ambiguous and case-mismatched selectors must fail");
        assert!(error.to_string().contains("VA-MODULE-SELECTION"), "{error}");
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn selected_veriloga_module_needs_no_separate_alias() {
    let model = write_model(
        "no_alias",
        "module Chosen(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\nmodule Other(p,n); inout p,n; electrical p,n; analog I(p,n)<+2*V(p,n); endmodule\n",
    );
    let deck = format!(
        "* Module selection without an alias\n.va \"{}\" module=Chosen\nI1 0 a 1\nX1 a 0 chosen\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse_validated(&deck).unwrap();
    let result = Engine::default().run_dc_op(&netlist).unwrap();
    assert!((node_voltage(&result, "a") - 1.0).abs() < 1e-8);
    let _ = std::fs::remove_file(model);
}

#[test]
fn inferred_veriloga_module_name_survives_hierarchy_flattening() {
    let model = write_model(
        "different_filename",
        "module ActualDevice(p,n); inout p,n; electrical p,n; parameter real g=1; analog I(p,n)<+g*V(p,n); endmodule\n",
    );
    for alias in ["", " user_alias"] {
        let deck = format!(
            "* Resolve the compiled module name\n.va \"{}\"{alias}\n.subckt wrapper p n scale=2\nXmodel p n actualdevice g={{scale}}\n.ends\nI1 0 a 1\nX1 a 0 wrapper\n.end\n",
            deck_path(&model)
        );
        let netlist = Netlist::parse_validated(&deck).unwrap();
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("the compiled module name is an external device inside a subcircuit");
        assert!((node_voltage(&result, "a") - 0.5).abs() < 1e-8);
        let transient = Engine::default().run_tran(&netlist, 1e-6, 1e-7).unwrap();
        let index = transient
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("a"))
            .unwrap();
        assert!(
            transient.voltages[index]
                .iter()
                .all(|voltage| (voltage - 0.5).abs() < 1e-8)
        );
        rspice_core::execution::topology_fingerprint(&Engine::default(), &netlist)
            .expect("execution planning uses the same external leaf semantics");

        let misspelled =
            Netlist::parse_validated(&deck.replace("actualdevice", "misspelled")).unwrap();
        let error = Engine::default()
            .run_dc_op(&misspelled)
            .expect_err("unresolved leaves must fail at model binding");
        let detail = error.to_string().to_ascii_lowercase();
        assert!(
            detail.contains("x1.xmodel") && detail.contains("misspelled"),
            "{detail}"
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn ambiguous_veriloga_bindings_never_select_the_first_loaded_module() {
    let model = write_model(
        "ambiguous_bindings",
        "module First(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\nmodule FIRST(p,n); inout p,n; electrical p,n; analog I(p,n)<+2*V(p,n); endmodule\nmodule Second(p,n); inout p,n; electrical p,n; analog I(p,n)<+2*V(p,n); endmodule\n",
    );
    let stem = model.file_stem().unwrap().to_str().unwrap();
    for (first, second, binding) in [
        ("Shared module=First", "SHARED module=Second", "shared"),
        ("module=First", "module=FIRST", "First"),
        ("a_model module=First", "b_model module=Second", stem),
    ] {
        for reversed in [false, true] {
            let (first, second) = if reversed {
                (second, first)
            } else {
                (first, second)
            };
            let deck = format!(
                "* Ambiguous bindings must be refused\n.va \"{path}\" {first}\n.va \"{path}\" {second}\nI1 0 a 1\nX1 a 0 {binding}\n.end\n",
                path = deck_path(&model)
            );
            let error = Engine::default()
                .run_dc_op(&Netlist::parse_validated(&deck).unwrap())
                .expect_err("an ambiguous alias must not choose a model by include order");
            // The refusal is typed, so what pins it is the kind and the name
            // that turned out to be ambiguous rather than the sentence that
            // reports them. That is the whole difference this makes: a GUI
            // marking X1 and offering to add an alias reads these two fields,
            // where before it had to recognize the prose.
            let rspice_core::SimulationError::Elaboration(refusal) = &error else {
                panic!("an ambiguous binding must be a typed elaboration refusal: {error}");
            };
            assert_eq!(
                refusal.kind,
                rspice_core::ElaborationErrorKind::ModuleNotSelected,
                "{error}"
            );
            assert!(
                refusal
                    .module
                    .as_deref()
                    .is_some_and(|module| module.eq_ignore_ascii_case(binding)),
                "the refusal must name the ambiguous master: {error}"
            );
            assert!(
                error
                    .to_string()
                    .contains("assign distinct explicit aliases"),
                "the refusal must keep the fix it suggests: {error}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn authored_veriloga_aliases_take_precedence_over_implicit_names() {
    let model = write_model(
        "alias_precedence",
        "module First(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\nmodule Second(p,n); inout p,n; electrical p,n; analog I(p,n)<+2*V(p,n); endmodule\n",
    );
    for (first_alias, second_alias) in [
        ("Second", "First"),
        (model.file_stem().unwrap().to_str().unwrap(), "other_model"),
    ] {
        for reversed in [false, true] {
            let first = format!(".va \"{}\" {first_alias} module=First", deck_path(&model));
            let second = format!(".va \"{}\" {second_alias} module=Second", deck_path(&model));
            let includes = if reversed {
                format!("{second}\n{first}")
            } else {
                format!("{first}\n{second}")
            };
            let deck = format!(
                "* Explicit aliases precede implicit names\n{includes}\nI1 0 a 1\nI2 0 b 1\nX1 a 0 {first_alias}\nX2 b 0 {second_alias}\n.end\n"
            );
            let result = Engine::default()
                .run_dc_op(&Netlist::parse_validated(&deck).unwrap())
                .unwrap();
            assert!((node_voltage(&result, "a") - 1.0).abs() < 1e-8);
            assert!((node_voltage(&result, "b") - 0.5).abs() < 1e-8);
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn identical_veriloga_bindings_allow_default_and_explicit_module_selection() {
    let model = write_model(
        "identical_bindings",
        "module Same(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\n",
    );
    for reversed in [false, true] {
        let default = format!(".va \"{}\" shared", deck_path(&model));
        let explicit = format!(".va \"{}\" SHARED module=Same", deck_path(&model));
        let includes = if reversed {
            format!("{explicit}\n{default}")
        } else {
            format!("{default}\n{explicit}")
        };
        let deck = format!(
            "* Identical artifacts may share an alias\n{includes}\nI1 0 a 1\nX1 a 0 shared\n.end\n"
        );
        let result = Engine::default()
            .run_dc_op(&Netlist::parse_validated(&deck).unwrap())
            .unwrap();
        assert!((node_voltage(&result, "a") - 1.0).abs() < 1e-8);
    }
    let _ = std::fs::remove_file(model);
}

#[cfg(feature = "veriloga-model-diode-cmc")]
#[test]
fn authored_veriloga_aliases_take_precedence_over_generated_builtins() {
    let builtin_deck = Netlist::parse_validated(
        "* Built-in fallback remains available\nI1 0 a 1\nX1 a 0 DIODE_CMC\n.end\n",
    )
    .unwrap();
    assert!(
        Engine::default()
            .build_circuit(&builtin_deck)
            .unwrap()
            .has_generated_veriloga_devices()
    );
    let model = write_model(
        "builtin_alias",
        "module Authored(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\n",
    );
    let deck = format!(
        "* Authored source must be executed\n.va \"{}\" DIODE_CMC\nI1 0 a 1\nX1 a 0 DIODE_CMC\n.end\n",
        deck_path(&model)
    );
    let result = Engine::default()
        .run_dc_op(&Netlist::parse_validated(&deck).unwrap())
        .unwrap();
    assert!(
        (node_voltage(&result, "a") - 1.0).abs() < 1e-8,
        "the authored one-siemens model must be used: {}",
        node_voltage(&result, "a")
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn module_selection_reads_connect_rules_once_and_requires_a_device() {
    let mut source = String::new();
    for (_, module) in rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    source.push_str("connectrules deck; connect a2d; connect d2a; endconnectrules\n");
    let connect_only = write_model("selected_connect_library", &source);
    let deck = |path: &std::path::Path, selector: &str| {
        format!(
            "* Connect library selection\n.va \"{}\"{selector}\nV1 a 0 1\nR1 a 0 1k\n.end\n",
            deck_path(path)
        )
    };
    Engine::default()
        .run_dc_op(&Netlist::parse_validated(&deck(&connect_only, "")).unwrap())
        .expect("a connect-only library needs no device selection");
    let error = Engine::default()
        .run_dc_op(&Netlist::parse_validated(&deck(&connect_only, " module=missing")).unwrap())
        .expect_err("an explicit device selection must not be silently ignored");
    assert!(error.to_string().contains("no device module"), "{error}");

    source.push_str("module one(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\nmodule two(p,n); inout p,n; electrical p,n; analog I(p,n)<+2*V(p,n); endmodule\n");
    let devices = write_model("selected_modules_with_connect_rules", &source);
    let deck = format!(
        "* Selected modules share one connect specification\n.va \"{path}\" first module=one\n.va \"{path}\" second module=two\nI1 0 a 1\nI2 0 b 1\nX1 a 0 first\nX2 b 0 second\n.end\n",
        path = deck_path(&devices)
    );
    let result = Engine::default()
        .run_dc_op(&Netlist::parse_validated(&deck).unwrap())
        .expect("two modules from one source must register its connect rules only once");
    assert!((node_voltage(&result, "a") - 1.0).abs() < 1e-8);
    assert!((node_voltage(&result, "b") - 0.5).abs() < 1e-8);
    let _ = std::fs::remove_file(connect_only);
    let _ = std::fs::remove_file(devices);
}

#[test]
fn implicit_integrator_initial_condition_is_determined_by_feedback() {
    for (body, enabled, expected) in [
        ("V(output_node)<+idt(V(input_node,output_node));", 1, None),
        (
            "V(output_node)<+idt(1e-15*V(input_node,output_node));",
            1,
            None,
        ),
        (
            "V(output_node)<+idt(1e15*V(input_node,output_node));",
            1,
            None,
        ),
        (
            "if(enabled>0) begin case(enabled) 1: result=idt(V(input_node,output_node)); default: result=0.25; endcase end else result=0.25; V(output_node)<+result;",
            1,
            None,
        ),
        (
            "if(enabled>0) begin case(enabled) 1: result=idt(V(input_node,output_node)); default: result=0.25; endcase end else result=0.25; V(output_node)<+result;",
            2,
            Some(0.25),
        ),
        (
            "error=V(input_node,output_node); result=idt(error); error=error+7; V(output_node)<+result;",
            1,
            None,
        ),
        (
            "V(output_node)<+idt(idt(V(input_node,output_node))-V(output_node));",
            1,
            None,
        ),
        (
            "if (enabled) result=idt(V(input_node,output_node)); else result=0.25; V(output_node)<+result;",
            1,
            None,
        ),
        (
            "if (enabled) result=idt(V(input_node,output_node)); else result=0.25; V(output_node)<+result;",
            0,
            Some(0.25),
        ),
        (
            "V(output_node)<+(enabled ? idt(V(input_node,output_node)) : 0.25);",
            1,
            None,
        ),
        (
            "V(output_node)<+(enabled ? idt(V(input_node,output_node)) : 0.25);",
            0,
            Some(0.25),
        ),
        (
            "V(output_node)<+idt(V(input_node,output_node),0.5);",
            1,
            Some(0.5),
        ),
        (
            "V(output_node)<+idtmod(V(input_node,output_node));",
            1,
            Some(0.0),
        ),
    ] {
        let model = write_model(
            "implicit_integrator_feedback",
            &format!(
                r#"module implicit_integrator_feedback(input_node,output_node);
inout input_node,output_node; electrical input_node,output_node;
parameter integer enabled={enabled};
real error,result,__idt_out1,__idt_input1;
analog begin {body} end
endmodule"#
            ),
        );
        for (bias, options) in [(-2.5, ""), (1.75, ".options rshunt=1e3\n")] {
            let expected = expected.unwrap_or(bias);
            let netlist = Netlist::parse(&format!(
            "* feedback determines the integration constant\n{options}V1 in 0 {bias}\nX1 in out implicit_integrator_feedback\nR1 out 0 1k\n.va \"{}\" implicit_integrator_feedback\n.end\n",
            deck_path(&model),
        )).unwrap();
            let engine = Engine::default();
            let result = engine.run_dc_op(&netlist).unwrap();
            assert!(
                (node_voltage(&result, "out") - expected).abs() < 1e-9,
                "bias={bias}, enabled={enabled}, {body}: {:?}",
                result.node_voltages,
            );
            // Explicit initial conditions may evolve away from their DC value.
            if expected != bias {
                continue;
            }
            let result = engine.run_tran(&netlist, 1e-3, 1e-4).unwrap();
            let output = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            assert!(
                result.voltages[output]
                    .iter()
                    .all(|value| (*value - bias).abs() < 1e-9),
                "bias={bias}: {:?}",
                result.voltages[output]
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn implicit_integrator_feedback_has_a_finite_dc_small_signal_limit() {
    let model = write_model(
        "implicit_integrator_ac",
        r#"
module implicit_integrator_ac(input_node,output_node);
inout input_node,output_node; electrical input_node,output_node;
analog V(output_node)<+idt(1000*V(input_node,output_node)+white_noise(1,"input"));
endmodule"#,
    );
    let netlist = Netlist::parse(&format!(
        "* first-order feedback\nV1 in 0 DC 2 AC 1\nX1 in out implicit_integrator_ac\nR1 out 0 1k\n.va \"{}\" implicit_integrator_ac\n.end\n", deck_path(&model)
    )).unwrap();
    let frequencies = [0.0, 1.0, 100.0, 1e3, 1e6];
    let points = Engine::default().run_ac(&netlist, &frequencies).unwrap();
    for (frequency, point) in frequencies.into_iter().zip(points) {
        let output = point
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .unwrap();
        let ratio = std::f64::consts::TAU * frequency / 1000.0;
        let actual = point.voltages[output];
        let denominator = 1.0 + ratio * ratio;
        assert!(
            (actual.re - 1.0 / denominator).abs() < 1e-10
                && (actual.im + ratio / denominator).abs() < 1e-10,
            "f={frequency}: {actual}"
        );
    }
    let engine = Engine::default();
    let circuit = engine.build_circuit(&netlist).unwrap();
    let output = circuit.get_node_by_name("out").unwrap();
    let noise = engine
        .run_noise(&netlist, output, &frequencies[1..], 300.15)
        .unwrap();
    for (frequency, point) in frequencies.into_iter().skip(1).zip(noise) {
        let expected = 1.0 / (1e6 + (std::f64::consts::TAU * frequency).powi(2));
        assert!(
            (point.output_noise_density / expected - 1.0).abs() < 1e-9,
            "f={frequency}: {} vs {expected}",
            point.output_noise_density
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn implicit_integrator_hierarchy_keeps_independent_solver_unknowns() {
    let model = write_model(
        "implicit_integrator_pair",
        r#"
module implicit_integrator_leaf(p,n);
inout p,n; electrical p,n; parameter real gain=1;
analog V(n)<+idt(gain*V(p,n));
endmodule
module implicit_integrator_pair(p,a,b);
inout p,a,b; electrical p,a,b;
implicit_integrator_leaf #(.gain(1000)) first(p,a);
implicit_integrator_leaf #(.gain(2000)) second(p,b);
endmodule"#,
    );
    let source_key = PathBuf::from("__rspice_project__/implicit-integrator/feedback/model.va");
    let netlist = Netlist::parse(&format!(
        "* separate hierarchy sites\nV1 in 0 2\nX1 in a b implicit_integrator_pair\nR1 a 0 1k\nR2 b 0 2k\n.va \"{}\" implicit_integrator_pair\n.end\n", deck_path(&source_key)
    )).unwrap();
    let engine = Engine::default();
    // The project runtime API supports selecting a module from a hierarchy.
    let runtime = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            &std::fs::read_to_string(&model).unwrap(),
            Some("implicit_integrator_pair"),
        )
        .unwrap();
    let _installed = rspice_core::hold_project_veriloga_sources_for_session(
        [rspice_core::ProjectVerilogASourceRegistration::Runtime(
            rspice_core::ProjectVerilogARuntimeRegistration {
                source_key,
                aliases: Vec::new(),
                model: runtime.model,
                canonical_ir: runtime.canonical_ir,
                external_cells: None,
                delay_select: Default::default(),
            },
        )],
        rspice_core::ResourceLimits::default(),
    )
    .unwrap();
    let point = engine.run_dc_op(&netlist).unwrap();
    for node in ["a", "b"] {
        assert!((node_voltage(&point, node) - 2.0).abs() < 1e-9);
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn implicit_integrator_history_tracks_a_feedback_step() {
    let model = write_model(
        "implicit_integrator_step",
        r#"
module implicit_integrator_step(input_node,output_node);
inout input_node,output_node; electrical input_node,output_node;
analog V(output_node)<+idt(1000*V(input_node,output_node));
endmodule"#,
    );
    let netlist = Netlist::parse(&format!(
        "* first-order feedback step\nV1 in 0 PWL(0 0 100u 0 100.001u 1)\nX1 in out implicit_integrator_step\nR1 out 0 1k\n.va \"{}\" implicit_integrator_step\n.end\n", deck_path(&model)
    )).unwrap();
    let result = Engine::default().run_tran(&netlist, 3e-3, 1e-5).unwrap();
    let output = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    for (time, value) in result.time.iter().zip(&result.voltages[output]) {
        let expected = 1.0 - (-1000.0 * (time - 100.0005e-6).max(0.0)).exp();
        assert!(
            (value - expected).abs() < 2e-3,
            "t={time}: {value}, expected {expected}"
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn laplace_origin_pole_feedback_matches_idt_and_the_reduced_transfer() {
    for expr in [
        "laplace_nd(V(a)-V(y),'{1},'{0,1})",
        "laplace_np(V(a,y),'{1},'{0,0})",
        "laplace_zp(V(a,y),,'{0,0})",
        "laplace_zd(V(a,y),,'{0,1})",
        "idt(V(a,y))",
        "laplace_nd(V(a),'{1},'{1,1})",
    ] {
        let model = write_model(
            "pole",
            &format!("module pole(a,y); inout a,y; electrical a,y; analog V(y)<+{expr}; endmodule"),
        );
        let deck = |drive: &str| {
            Netlist::parse(&format!(
            "* H = 1/(1+s)\nV1 in 0 {drive}\nX1 in out pole\nR1 out 0 1k\n.va \"{}\" pole\n.end\n",
            deck_path(&model),
        )).unwrap()
        };
        let engine = Engine::default();
        let bias = deck("DC 2 AC 1");
        let op = engine.run_dc_op(&bias).unwrap();
        assert!((node_voltage(&op, "out") - 2.0).abs() < 1e-9, "{expr}");
        let frequencies = [0.0, 1.0, 2.0];
        let ac = engine.run_ac(&bias, &frequencies).unwrap();
        assert_eq!(ac.len(), frequencies.len());
        for (f, point) in frequencies.into_iter().zip(ac) {
            let index = point
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("out"))
                .unwrap();
            let response = point.voltages[index];
            let w = std::f64::consts::TAU * f;
            let real = 1.0 / (1.0 + w * w);
            assert!(
                (response.re - real).abs() < 1e-10 && (response.im + w * real).abs() < 1e-10,
                "{expr} at {f} Hz: {response}"
            );
        }
        let step = deck("PWL(0 2 0.1 2 0.100001 3)");
        let tran = engine.run_tran(&step, 2.0, 0.01).unwrap();
        let index = tran
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("out"))
            .unwrap();
        assert!(tran.time.last().is_some_and(|&t| t > 1.99));
        for (time, value) in tran.time.iter().zip(&tran.voltages[index]) {
            let expected = 3.0 - (-(time - 0.1000005).max(0.0)).exp();
            assert!(
                (value - expected).abs() < 2e-3,
                "{expr} t={time}: {value} vs {expected}"
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn laplace_origin_pole_respects_specialization_guards_and_external_feedback() {
    // x(t) has no local feedback. The controlled source subtracts y from
    // the drive. N/D = (1 + 2s + 3s²)/(2s + s²), including feedthrough.
    let model = write_model(
        "pole_external",
        r#"
module pole_external(a,y);
inout a,y; electrical a,y;
parameter real dc=1;
parameter integer active=1;
real u;
analog begin
    u=V(a);
    V(y)<+(active ? laplace_nd(u,'{1,2,3},'{dc,2,1}) : 0.25);
    u=7;
end
endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* external feedback\nV1 in 0 DC 2 AC 1\nE1 err 0 in out 1\nX1 err out pole_external dc=0\nX2 in finite pole_external\nX3 in off pole_external dc=0 active=0\n.va \"{}\" pole_external\n.end\n",
        deck_path(&model),
    )).unwrap();
    let engine = Engine::default();
    let op = engine.run_dc_op(&deck).unwrap();
    for (node, expected) in [("out", 2.0), ("finite", 2.0), ("off", 0.25)] {
        assert!((node_voltage(&op, node) - expected).abs() < 1e-9, "{node}");
    }
    // H/(1+H) at s = j is (-2+2j)/(-3+4j).
    let ac = engine
        .run_ac(&deck, &[1.0 / std::f64::consts::TAU])
        .unwrap();
    let index = ac[0]
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("out"))
        .unwrap();
    let response = ac[0].voltages[index];
    assert!(
        (response.re - 0.56).abs() < 1e-10 && (response.im - 0.08).abs() < 1e-10,
        "{response}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn laplace_origin_pole_without_feedback_fails_dc_even_at_zero_input() {
    let model = write_model(
        "pole_open",
        "module pole_open(a,y); inout a,y; electrical a,y; analog V(y)<+laplace_nd(V(a),'{1},'{0,1}); endmodule",
    );
    for bias in [0.0, 2.0] {
        let deck = Netlist::parse(&format!(
            "* no feedback\nV1 in 0 {bias}\nX1 in out pole_open\nR1 out 0 1k\n.va \"{}\" pole_open\n.end\n",
            deck_path(&model),
        )).unwrap();
        let error = Engine::default().run_dc_op(&deck).unwrap_err().to_string();
        assert!(
            error.to_ascii_lowercase().contains("singular")
                && error.contains("feedback")
                && error.contains("Laplace"),
            "bias={bias}: {error}"
        );
    }
    let _ = std::fs::remove_file(model);
}

const REBUILT_LIFECYCLE_MODEL: &str = r#"
`include "disciplines.vams"
module va_dc_rebuild_lifecycle(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 1.0;
    real count;
    analog begin
        @(initial_step("dc")) count = count + 1.0;
        @(final_step("dc")) count = count + 10.0;
        V(p, n) <+ count + 0.0 * gain;
    end
endmodule
"#;

const EARLY_SWEEP_FINISH_MODEL: &str = r#"
module early_sweep_finish(sense,out);
inout sense,out; electrical sense,out;
parameter real threshold=2;
real count;
analog begin
  @(initial_step("dc")) count=count+1;
  @(final_step("dc")) count=count+10;
  if (V(sense)>=threshold && count<10) $finish(1);
  V(out)<+count;
end
endmodule
"#;

#[test]
fn simparam_environment_reaches_analog_and_mixed_parameter_defaults() {
    for mixed in [false, true] {
        let model = write_model(
            "parameter_environment",
            &format!(
                r#"module parameter_environment(out);
inout out; electrical out;
parameter real gain=$simparam("tnom")+50+1000*$simparam("pnjmaxi");
{}
analog V(out)<+gain+$simparam("tnom")+50;
endmodule"#,
                if mixed {
                    "initial begin : body integer digital; digital=1; end"
                } else {
                    ""
                }
            ),
        );
        for junction_limit in [None, Some(0.003)] {
            let mut netlist = Netlist::parse(&format!(
                "* simulator-owned defaults\nX1 out parameter_environment\n.va \"{}\" parameter_environment\n.end\n",
                deck_path(&model)
            ))
            .unwrap();
            netlist.options.tnom = Some(-40.0);
            netlist.options.device_pnjmaxi = junction_limit;
            let engine = Engine::default();
            if junction_limit.is_none() {
                let error = engine.build_circuit(&netlist).unwrap_err();
                assert!(
                    error.to_string().contains("pnjmaxi"),
                    "mixed={mixed}: {error}"
                );
                continue;
            }
            if !mixed {
                let result = engine.run_dc_op(&netlist).unwrap();
                assert!((node_voltage(&result, "out") - 23.0).abs() < 1e-10);
            }
            let result = engine.run_tran(&netlist, 1e-6, 1e-7).unwrap();
            let output = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap_or_else(|| panic!("node out is absent from {:?}", result.node_names));
            assert!(
                result.voltages[output]
                    .iter()
                    .all(|value| (*value - 23.0).abs() < 1e-10),
                "mixed={mixed}: {:?}",
                result.voltages[output]
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn model_defined_nodeset_selects_an_equilibrium_without_a_netlist_hint() {
    let model = write_model(
        "intrinsic_nodeset",
        r#"module intrinsic_nodeset(out);
inout out; electrical out;
real target;
analog begin
  while (analysis("nodeset") && target<1) target=target+1;
  if (analysis("nodeset")) V(out)<+target;
  else I(out)<+V(out)-(V(out)>0.5 ? 1 : -1);
end
endmodule"#,
    );
    let netlist = Netlist::parse(&format!(
        "* model-defined nodeset\nX1 out intrinsic_nodeset\n.va \"{}\" intrinsic_nodeset\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let result = Engine::default().run_dc_op(&netlist).unwrap();
    assert!(
        (node_voltage(&result, "out") - 1.0).abs() < 1e-8,
        "{:?}",
        result.node_voltages
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn model_defined_nodesets_work_with_or_without_external_hints() {
    // The unconstrained model has two equilibria, at -1 V and +1 V.
    // Only the nodeset phase selects +1 V; optional authored hints constrain a
    // different node. This observes the actual intermediate solve through
    // its final equilibrium, without relying on speculative event state.
    for mixed in [false, true] {
        let source = format!(
            r#"module nodeset_choice(out);
inout out; electrical out;
{}
analog I(out)<+V(out)-(analysis("nodeset") || V(out)>0.5 ? 1 : -1);
endmodule"#,
            if mixed {
                "initial begin : body integer digital; digital=1; end"
            } else {
                ""
            }
        );
        let model = write_model("nodeset_choice", &source);
        for directives in [
            "",
            ".nodeset V(hint)=0.25",
            ".ic V(hint)=0.25",
            ".nodeset V(hint)=0.25\n.ic V(hint)=0.5",
            ".nodeset V(hint,hint)=0",
        ] {
            let netlist = Netlist::parse(&format!(
                "* nodeset phase selection\nR1 hint 0 1k\nX1 out nodeset_choice\n{directives}\n.va \"{}\" nodeset_choice\n.end\n",
                deck_path(&model)
            ))
            .unwrap();
            let engine = Engine::default();
            if !mixed {
                let dc = engine.run_dc_op(&netlist).unwrap();
                assert!(
                    (node_voltage(&dc, "out") - 1.0).abs() < 1e-8,
                    "{directives}: {:?}",
                    dc.node_voltages
                );
                if directives.contains(".ic") {
                    let (forced, _) = engine
                        .run_dc_op_forced_ic_with_report_and_abort(&netlist, &NoAbort)
                        .unwrap();
                    assert!((node_voltage(&forced, "out") + 1.0).abs() < 1e-8);
                }
            }
            let tran = engine.run_tran(&netlist, 1e-5, 1e-6).unwrap();
            let output = tran
                .node_names
                .iter()
                .position(|node| node.eq_ignore_ascii_case("out"))
                .unwrap();
            assert!(
                tran.voltages[output].iter().all(|v| (v - 1.0).abs() < 1e-8),
                "mixed={mixed}, {directives}: {:?}",
                tran.voltages[output]
            );
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn nodeset_model_evaluation_errors_are_not_discarded_as_startup_nonconvergence() {
    let model = write_model(
        "nodeset_error",
        r#"module nodeset_error(out);
inout out; electrical out;
analog begin
  if (analysis("nodeset")) I(out)<+V(out)+sqrt(-1-abs(V(out)));
  else I(out)<+V(out);
end
endmodule"#,
    );
    let netlist = Netlist::parse(&format!(
        "* nodeset error\nR1 hint 0 1k\nX1 out nodeset_error\n.nodeset V(hint)=0.25\n.va \"{}\" nodeset_error\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    // The point of this pin is that the model's own diagnostic survives
    // instead of being flattened into a startup non-convergence. It is also
    // what proves the rejectable classification stays inside the solver: both
    // analyses spend their whole ladder here, and both report the exhausted
    // result as an ordinary circuit error.
    let error = Engine::default().run_dc_op(&netlist).unwrap_err();
    assert!(
        matches!(error, rspice_core::SimulationError::Circuit(_)),
        "{error}"
    );
    let error = Engine::default()
        .run_tran(&netlist, 1e-5, 1e-6)
        .unwrap_err();
    assert!(
        matches!(error, rspice_core::SimulationError::Circuit(_)),
        "{error}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn nodesets_only_apply_to_the_first_point_of_rebuilt_and_nested_dc_sweeps() {
    let model = write_model(
        "nodeset_sweep",
        r#"module nodeset_sweep(sense,gate,out);
inout sense,gate,out; electrical sense,gate,out;
parameter real gain=0;
analog begin
  if (analysis("nodeset") && (gain>0.5 || V(sense)>0.5 || V(gate)>0.5 || $temperature>300.5))
    I(out)<+sqrt(-1-abs(V(out)));
  else I(out)<+V(out)-1;
end
endmodule"#,
    );
    for directives in ["", ".nodeset V(hint)=0.25"] {
        let netlist = Netlist::parse(&format!(
        "* first sweep point only\n.param GAIN=0\n.temp 27\nVS sense 0 0\nVG gate 0 0\nR1 hint 0 1k\nX1 sense gate out nodeset_sweep gain={{GAIN}}\n{directives}\n.va \"{}\" nodeset_sweep\n.end\n",
        deck_path(&model)
    )).unwrap();
        for route in ["VS", "GAIN", "TEMP", "nested"] {
            let engine = Engine::default();
            let points = match route {
                "TEMP" => engine.run_dc_sweep(&netlist, "TEMP", 27.0, 28.0, 1.0),
                "nested" => engine.run_dc_sweep2_with_abort(
                    &netlist,
                    "VS",
                    DcSweepRange {
                        start: 0.0,
                        stop: 1.0,
                        step: 1.0,
                    },
                    Some(&rspice_core::netlist::DcSecondSweep::linear(
                        "VG".into(),
                        0.0,
                        1.0,
                        1.0,
                    )),
                    &NoAbort,
                ),
                _ => engine.run_dc_sweep(&netlist, route, 0.0, 1.0, 1.0),
            }
            .unwrap_or_else(|error| panic!("{route}: {error}"));
            assert_eq!(points.len(), if route == "nested" { 4 } else { 2 });
            for (_, result) in points {
                assert!((node_voltage(&result, "out") - 1.0).abs() < 1e-8, "{route}");
            }
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn early_sweep_finish_solves_final_step_before_committing_the_endpoint() {
    use rspice_core::{ModelFinishPoint, SimulationOutcome};
    for route in ["source", "parameter", "temperature", "nested"] {
        let source = match route {
            "temperature" => {
                EARLY_SWEEP_FINISH_MODEL.replace("V(sense)>=threshold", "$temperature>=303.0")
            }
            "nested" => EARLY_SWEEP_FINISH_MODEL.replace(
                "V(sense)>=threshold",
                "$temperature>300.5 && V(sense)>=threshold",
            ),
            _ => EARLY_SWEEP_FINISH_MODEL.into(),
        };
        let model = write_model(&format!("early_finish_{route}"), &source);
        let deck = format!(
            "* early sweep finish\n.param GAIN=4\nVSW sense 0 2\nX1 sense out early_sweep_finish {}\n.va \"{}\" early_sweep_finish\n.end\n",
            if route == "parameter" {
                "threshold={GAIN}"
            } else {
                ""
            },
            deck_path(&model)
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let outcome = Engine::default()
            .run_with_outcome(&NoAbort, |engine, signal| match route {
                "parameter" => {
                    engine.run_dc_sweep_with_abort(&netlist, "GAIN", 4.0, 0.0, -1.0, signal)
                }
                "temperature" => {
                    engine.run_dc_sweep_with_abort(&netlist, "TEMP", 27.0, 32.0, 1.0, signal)
                }
                "nested" => engine.run_dc_sweep2_with_abort(
                    &netlist,
                    "VSW",
                    DcSweepRange {
                        start: 0.0,
                        stop: 4.0,
                        step: 1.0,
                    },
                    Some(&rspice_core::netlist::DcSecondSweep::linear(
                        "TEMP".into(),
                        27.0,
                        28.0,
                        1.0,
                    )),
                    signal,
                ),
                _ => engine.run_dc_sweep_with_abort(&netlist, "VSW", 0.0, 4.0, 1.0, signal),
            })
            .unwrap();
        let SimulationOutcome::Finished {
            result: Some(points),
            finish,
        } = outcome
        else {
            panic!("{route}: an early finish must retain the accepted partial sweep");
        };
        let expected_count = match route {
            "temperature" => 4,
            "nested" => 8,
            _ => 3,
        };
        assert_eq!(points.len(), expected_count, "{route}");
        let (value, last) = points.last().unwrap();
        assert_eq!(finish.point, ModelFinishPoint::DcSweep { value: *value });
        assert_eq!(finish.instance, "X1");
        assert_eq!(finish.diagnostic_level, 1);
        assert_eq!(
            node_voltage(last, "out"),
            11.0,
            "{route}: the final_step equation must be solved, with each event assignment accepted once"
        );
        for (_, point) in &points[..points.len() - 1] {
            assert_eq!(node_voltage(point, "out"), 1.0, "{route}");
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn branch_unknowns_must_be_solved_before_an_ordinary_model_can_finish() {
    let model = write_model(
        "branch_only_finish",
        "module branch_only_finish; analog $finish(0); endmodule",
    );
    let netlist = Netlist::parse(&format!("* branch unknown with no non-ground nodes\nVbad 0 0 1\nX1 branch_only_finish\n.va \"{}\" branch_only_finish\n.end\n", deck_path(&model))).unwrap();
    for sweep in [false, true] {
        let error = Engine::default().run_with_outcome(&NoAbort, |engine, signal| {
            if sweep {
                engine.run_dc_sweep_with_abort(&netlist, "Vbad", 1.0, 2.0, 1.0, signal).map(|_| ())
            } else {
                engine.run_dc_op_with_abort(&netlist, signal).map(|_| ())
            }
        }).expect_err("zero node voltages do not eliminate the unsatisfied voltage-source branch equation");
        assert!(
            !matches!(error, rspice_core::SimulationError::ModelFinished(_)),
            "{error}"
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn a_portless_model_can_finish_an_accepted_sweep_point() {
    use rspice_core::{ModelFinishPoint, SimulationOutcome};
    let model = write_model(
        "portless_sweep_finish",
        r#"module portless_sweep_finish;
parameter real gain=0;
analog begin if (gain>=0) $finish(0); @(final_step("dc")) $finish(2); end
endmodule"#,
    );
    let netlist = Netlist::parse(&format!("* portless accepted control\n.param GAIN=0\nX1 portless_sweep_finish gain={{GAIN}}\n.va \"{}\" portless_sweep_finish\n.end\n", deck_path(&model))).unwrap();
    let operating_point = Engine::default()
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_dc_op_with_abort(&netlist, signal)
        })
        .unwrap();
    assert!(
        matches!(operating_point, SimulationOutcome::Finished { result: Some(_), finish } if finish.point == ModelFinishPoint::OperatingPoint)
    );
    let outcome = Engine::default()
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_dc_sweep_with_abort(&netlist, "GAIN", 0.0, 4.0, 1.0, signal)
        })
        .unwrap();
    let SimulationOutcome::Finished {
        result: Some(points),
        finish,
    } = outcome
    else {
        panic!("a portless ordinary analog body must execute at the public sweep point");
    };
    assert_eq!(points.len(), 1);
    assert_eq!(finish.point, ModelFinishPoint::DcSweep { value: 0.0 });
    assert_eq!(finish.diagnostic_level, 0);
    let _ = std::fs::remove_file(model);
}

#[test]
fn rebuilt_sweep_points_refresh_static_guards_from_the_continued_state() {
    let model = write_model(
        "continued_static_guard",
        r#"module continued_static_guard(p,n);
inout p,n; electrical p,n;
real initial_voltage;
analog initial initial_voltage=2.0;
analog if ($temperature<301.0) V(p,n)<+initial_voltage;
endmodule"#,
    );
    let netlist = Netlist::parse(&format!("* reconstructed static branch activation\nX1 out 0 continued_static_guard\nR1 out 0 1k\n.va \"{}\" continued_static_guard\n.end\n", deck_path(&model))).unwrap();
    let points = Engine::default()
        .run_dc_sweep(&netlist, "TEMP", 27.0, 29.0, 1.0)
        .expect("continued static guards must reflect the resolved temperature");
    assert_eq!(points.len(), 3);
    for ((temperature, point), expected) in points.into_iter().zip([2.0, 0.0, 0.0]) {
        assert!(
            (node_voltage(&point, "out") - expected).abs() < 1e-10,
            "temperature {temperature}: expected {expected}, got {}",
            node_voltage(&point, "out")
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn rebuilding_a_sweep_point_does_not_execute_an_initializer_again() {
    let model = write_model(
        "initializer_failure_rebuild",
        r#"module initializer_failure_rebuild(p,n);
inout p,n; electrical p,n;
real initial_voltage;
analog initial initial_voltage=sqrt(301.0-$temperature);
analog V(p,n)<+initial_voltage;
endmodule"#,
    );
    let netlist = Netlist::parse(&format!("* initialization executes once for the analysis\nX1 out 0 initializer_failure_rebuild\n.va \"{}\" initializer_failure_rebuild\n.end\n", deck_path(&model))).unwrap();
    let points = Engine::default()
        .run_dc_sweep(&netlist, "TEMP", 27.0, 29.0, 1.0)
        .expect("later sweep points must not execute the now-invalid initializer");
    assert_eq!(points.len(), 3);
    for (_, point) in points {
        assert!((node_voltage(&point, "out") - 0.85f64.sqrt()).abs() < 1e-10);
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn rebuilding_a_sweep_point_does_not_replay_analog_initial_control() {
    use rspice_core::SimulationOutcome;
    let source = EARLY_SWEEP_FINISH_MODEL
        .replace("V(sense)>=threshold", "0")
        .replace(
            "analog begin",
            "analog initial if ($temperature>301.0) $finish(2);\nanalog begin",
        );
    let model = write_model("initial_control_rebuild", &source);
    let netlist = Netlist::parse(&format!("* one initialization for a rebuilt sweep\nVSW sense 0 0\nX1 sense out early_sweep_finish\n.va \"{}\" early_sweep_finish\n.end\n", deck_path(&model))).unwrap();
    let outcome = Engine::default()
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_dc_sweep_with_abort(&netlist, "TEMP", 27.0, 29.0, 1.0, signal)
        })
        .unwrap();
    let SimulationOutcome::Completed(points) = outcome else {
        panic!("reconstruction must not deliver an analog initializer again: {outcome:?}");
    };
    assert_eq!(points.len(), 3);
    assert_eq!(node_voltage(&points[2].1, "out"), 11.0);
    let _ = std::fs::remove_file(model);
}

#[test]
fn a_failed_early_sweep_final_solution_is_not_reported_as_normal_completion() {
    let source = EARLY_SWEEP_FINISH_MODEL.replace("V(out)<+count", "V(out)<+1.0/(11.0-count)");
    let model = write_model("finish_final_failure", &source);
    let netlist = Netlist::parse(&format!("* invalid final solution\nVSW sense 0 0\nX1 sense out early_sweep_finish\n.va \"{}\" early_sweep_finish\n.end\n", deck_path(&model))).unwrap();
    let error = Engine::default()
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_dc_sweep_with_abort(&netlist, "VSW", 0.0, 4.0, 1.0, signal)
        })
        .unwrap_err();
    assert!(
        !matches!(error, rspice_core::SimulationError::ModelFinished(_)),
        "{error}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn analog_initial_is_not_replayed_by_dc_newton_or_final_step_evaluations() {
    let model = write_model(
        "analog_initial",
        r#"module va_initial_once(p,n);
inout p,n; electrical p,n;
integer launches;
analog initial launches=launches+1;
analog V(p,n)<+launches;
endmodule"#,
    );
    let deck = format!(
        "* pre-simulation lifecycle\nX1 out 0 va_initial_once\n.va \"{}\" va_initial_once\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::default();
    for _ in 0..2 {
        let result = engine
            .run_dc_op(&netlist)
            .expect("initialized DC source converges");
        assert_eq!(node_voltage(&result, "out"), 1.0);
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn initialization_finish_returns_no_solution_and_does_not_cancel_or_poison_the_engine() {
    use rspice_core::{AbortSignal, AtomicAbort, ModelFinishPoint, SimulationOutcome};
    let model = write_model(
        "finish_initialization",
        r#"
module finish_initialization(p,n);
inout p,n; electrical p,n;
analog initial $finish(0);
analog I(p,n)<+V(p,n);
endmodule"#,
    );
    let deck = format!(
        "* initialization finish\nV1 out 0 2\nX1 out 0 finish_initialization\n.va \"{}\" finish_initialization\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::default();
    let abort = AtomicAbort::new();
    for _ in 0..2 {
        let outcome = engine
            .run_with_outcome(&abort, |engine, signal| {
                engine.run_dc_op_with_abort(&netlist, signal)
            })
            .unwrap();
        let SimulationOutcome::Finished {
            result: None,
            finish,
        } = outcome
        else {
            panic!("initialization must not manufacture an operating point: {outcome:?}");
        };
        assert_eq!(finish.model, "finish_initialization");
        assert_eq!(finish.instance, "X1");
        assert_eq!(finish.point, ModelFinishPoint::Initialization);
        assert_eq!(finish.diagnostic_level, 0);
        assert!(!abort.is_aborted());
    }
    assert!(matches!(
        engine
            .run_with_outcome(&abort, |engine, signal| engine
                .run_tran_with_abort(&netlist, 1e-6, 1e-7, signal))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    assert!(matches!(
        engine
            .run_with_outcome(&abort, |engine, signal| engine.run_ac_with_abort(
                &netlist,
                &[1e3, 1e4],
                signal
            ))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    assert!(matches!(
        engine
            .run_with_outcome(&abort, |engine, signal| engine.run_noise_with_abort(
                &netlist,
                1,
                &[1e3, 1e4],
                300.15,
                signal
            ))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    assert!(matches!(
        engine
            .run_with_outcome(&abort, |engine, signal| engine
                .run_dc_sweep_with_report_and_abort(&netlist, "V1", 0.0, 2.0, 1.0, signal))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    assert!(!abort.is_aborted());
    let plain = Netlist::parse("* independent run\nV1 out 0 3\nR1 out 0 1k\n.end\n").unwrap();
    let SimulationOutcome::Completed(result) = engine
        .run_with_outcome(&abort, |engine, signal| {
            engine.run_dc_op_with_abort(&plain, signal)
        })
        .unwrap()
    else {
        panic!("a later run inherited another run's finish state");
    };
    assert_eq!(node_voltage(&result, "out"), 3.0);
    let _ = std::fs::remove_file(model);
}

#[test]
fn accepted_operating_point_finish_keeps_its_solution_and_final_step() {
    use rspice_core::{ModelFinishPoint, SimulationOutcome};
    let model = write_model(
        "finish_dc",
        r#"
module finish_dc(p,n);
inout p,n; electrical p,n;
integer final_count;
analog begin
  @(final_step("dc")) begin final_count=final_count+1; $finish(1); end
  V(p,n)<+final_count;
end
endmodule"#,
    );
    let deck = format!(
        "* accepted finish\nX1 out 0 finish_dc\n.va \"{}\" finish_dc\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let outcome = Engine::default()
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_dc_op_with_abort(&netlist, signal)
        })
        .unwrap();
    let SimulationOutcome::Finished {
        result: Some(result),
        finish,
    } = outcome
    else {
        panic!("an accepted finish must retain its operating point: {outcome:?}");
    };
    assert_eq!(finish.point, ModelFinishPoint::OperatingPoint);
    assert_eq!(finish.diagnostic_level, 1);
    assert_eq!(node_voltage(&result, "out"), 1.0);
    let _ = std::fs::remove_file(model);
}

#[test]
fn a_portless_model_can_finish_before_empty_analysis_shortcuts() {
    use rspice_core::SimulationOutcome;
    let model = write_model(
        "finish_empty",
        "module finish_empty; analog initial $finish(0); endmodule",
    );
    let deck = format!(
        "* empty analog finish\nX1 finish_empty\n.va \"{}\" finish_empty\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::default();
    assert!(matches!(
        engine
            .run_with_outcome(&NoAbort, |engine, signal| engine
                .run_dc_op_with_abort(&netlist, signal))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    assert!(matches!(
        engine
            .run_with_outcome(&NoAbort, |engine, signal| engine
                .run_tran_with_abort(&netlist, 1e-6, 1e-7, signal))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    assert!(matches!(
        engine
            .run_with_outcome(&NoAbort, |engine, signal| engine.run_ac_with_abort(
                &netlist,
                &[1e3],
                signal
            ))
            .unwrap(),
        SimulationOutcome::Finished { result: None, .. }
    ));
    let _ = std::fs::remove_file(model);
}

fn assert_rebuilt_lifecycle_values(
    points: &[(f64, rspice_core::solver::SimulationResult)],
    expected: &[f64],
) {
    assert_eq!(points.len(), expected.len());
    for (index, ((coordinate, result), expected)) in points.iter().zip(expected).enumerate() {
        let actual = node_voltage(result, "out");
        assert!(
            (actual - expected).abs() < 1.0e-12,
            "unexpected rebuilt lifecycle value at point {index} ({coordinate}): actual={actual}, expected={expected}"
        );
    }
}

#[test]
fn forced_initial_conditions_expose_ic_identity_and_boundaries() {
    let model = write_model(
        "forced_ic_identity",
        r#"
`include "disciplines.vams"
module va_forced_ic_identity(anchor, out);
    inout anchor, out;
    electrical anchor, out;
    real level;
    analog begin
        level = 0.0;
        if (analysis("ic")) level = level + 1.0;
        if (analysis("dc")) level = level + 100.0;
        @(initial_step("ic")) level = level + 2.0;
        @(final_step("ic")) level = level + 4.0;
        V(out) <+ level;
    end
endmodule
"#,
    );
    let deck = format!(
        "* forced-IC physical analysis identity\n\
         R1 anchor 0 1g\n\
         X1 anchor out va_forced_ic_identity\n\
         .ic V(anchor)=1\n\
         .va \"{}\" va_forced_ic_identity\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse forced-IC lifecycle deck");
    let ordinary = Engine::default()
        .run_dc_op(&netlist)
        .expect("ordinary DC operating point runs");
    assert!((node_voltage(&ordinary, "out") - 100.0).abs() < 1.0e-12);

    let (forced, _) = Engine::default()
        .run_dc_op_forced_ic_with_report_and_abort(&netlist, &NoAbort)
        .expect("forced-IC operating point runs");
    assert!((node_voltage(&forced, "anchor") - 1.0).abs() < 1.0e-12);
    assert!((node_voltage(&forced, "out") - 7.0).abs() < 1.0e-12);

    let _ = std::fs::remove_file(model);
}

#[test]
fn an_operating_point_that_holds_its_ic_nodes_stays_a_dc_analysis() {
    // QSPICE and LTspice hold each .IC node through an operating point: this
    // divider prints V(m) = 0.3000014 in QSPICE and 0.3000028 in LTspice.
    // Neither runs Verilog-A, so the model's view follows Spectre: holding a
    // node is a constraint, not another analysis. The model reads "dc" and
    // "static", never "ic", and the "ic" initial and final steps stay
    // silent: 1 + 10 = 11. ngspice reads .IC only for a transient.
    use rspice_core::engine::{SimulationConfig, SpiceDialect};
    let model = write_model(
        "held_ic_identity",
        r#"
`include "disciplines.vams"
module va_held_ic_identity(sense, out);
    inout sense, out;
    electrical sense, out;
    real level;
    analog begin
        level = 0.0;
        if (analysis("dc")) level = level + 1.0;
        if (analysis("static")) level = level + 10.0;
        if (analysis("ic")) level = level + 100.0;
        @(initial_step("ic")) level = level + 1000.0;
        @(final_step("ic")) level = level + 10000.0;
        V(out) <+ level;
    end
endmodule
"#,
    );
    let netlist = Netlist::parse(&format!(
        "* held .IC operating point identity
         V1 a 0 2
         R1 a m 1k
         R2 m 0 1k
         X1 m out va_held_ic_identity
         .ic v(m)=0.3
         .va \"{}\" va_held_ic_identity
         .end
",
        deck_path(&model)
    ))
    .expect("parse held .IC deck");
    // The default dialect ties V(m) through QSPICE's 1 mOhm to 0.3 V behind
    // the divider's 500 Ohm; Xyce pins it.
    for (dialect, held) in [
        (
            SpiceDialect::BestAvailable,
            (2.0e-3 * 1.0 + 1.0e3 * 0.3) / (2.0e-3 + 1.0e3),
        ),
        (SpiceDialect::Xyce, 0.3),
        (SpiceDialect::Ngspice, 1.0),
    ] {
        let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{dialect:?}: {error}"));
        assert!(
            (node_voltage(&result, "m") - held).abs() < 1.0e-9,
            "{dialect:?}: {:?}",
            result.node_voltages
        );
        assert!(
            (node_voltage(&result, "out") - 11.0).abs() < 1.0e-12,
            "{dialect:?}: the operating point is not a DC analysis to the model: {:?}",
            result.node_voltages
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn dc_operating_point_exposes_initial_and_final_step_together() {
    let model = write_model(
        "single_point",
        r#"
`include "disciplines.vams"
module va_dc_single_point(p, n);
    inout p, n;
    electrical p, n;
    real level;
    analog begin
        level = 0.0;
        @(initial_step("dc")) level = level + 1.0;
        @(final_step("dc")) level = level + 2.0;
        V(p, n) <+ level;
    end
endmodule
"#,
    );
    let deck = format!(
        "* one-point DC lifecycle\n\
         X1 out 0 va_dc_single_point\n\
         .va \"{}\" va_dc_single_point\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse lifecycle deck");
    let result = Engine::default().run_dc_op(&netlist).expect("DC OP runs");
    assert!((node_voltage(&result, "out") - 3.0).abs() < 1.0e-12);

    let _ = std::fs::remove_file(model);
}

#[test]
fn initial_and_final_step_state_is_committed_at_the_public_sweep_endpoints() {
    let model = write_model(
        "sweep_initial",
        r#"
`include "disciplines.vams"
module va_dc_sweep_initial(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(initial_step("dc")) count = count + 1.0;
        @(final_step("dc")) count = count + 10.0;
        V(p, n) <+ count;
    end
endmodule
"#,
    );
    let deck = format!(
        "* persistent DC sweep lifecycle\n\
         VSW sense 0 0\n\
         X1 out 0 va_dc_sweep_initial\n\
         .va \"{}\" va_dc_sweep_initial\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse lifecycle deck");
    let points = Engine::default()
        .run_dc_sweep(&netlist, "VSW", -1.0, 2.0, 1.0)
        .expect("DC source sweep runs");
    assert_eq!(points.len(), 4);
    for (point_index, (coordinate, result)) in points.into_iter().enumerate() {
        let expected = if point_index == 3 { 11.0 } else { 1.0 };
        assert!(
            (node_voltage(&result, "out") - expected).abs() < 1.0e-12,
            "unexpected lifecycle value at sweep coordinate {coordinate}: expected {expected}"
        );
    }

    let _ = std::fs::remove_file(model);
}

#[test]
fn above_crossing_state_is_committed_between_source_sweep_points() {
    let model = write_model(
        "sweep_above",
        r#"
`include "disciplines.vams"
module va_dc_sweep_above(sense, out);
    input sense;
    output out;
    electrical sense, out;
    real latched;
    analog begin
        @(above(V(sense))) latched = 1.0;
        V(out) <+ latched;
    end
endmodule
"#,
    );
    let deck = format!(
        "* same-time DC above lifecycle\n\
         VSW sense 0 0\n\
         X1 sense out va_dc_sweep_above\n\
         .va \"{}\" va_dc_sweep_above\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse lifecycle deck");
    let points = Engine::default()
        .run_dc_sweep(&netlist, "VSW", -1.0, 3.0, 2.0)
        .expect("DC source sweep runs");
    let observed = points
        .iter()
        .map(|(_, result)| node_voltage(result, "out"))
        .collect::<Vec<_>>();
    assert_eq!(observed.len(), 3);
    assert!(observed[0].abs() < 1.0e-12, "{observed:?}");
    assert!((observed[1] - 1.0).abs() < 1.0e-12, "{observed:?}");
    assert!((observed[2] - 1.0).abs() < 1.0e-12, "{observed:?}");

    let _ = std::fs::remove_file(model);
}

#[test]
fn two_rebuilt_temperature_circuits_continue_one_accepted_lifecycle() {
    let model = write_model("rebuilt_temp", REBUILT_LIFECYCLE_MODEL);
    let deck = format!(
        "* rebuilt TEMP sweep lifecycle\n\
         X1 out 0 va_dc_rebuild_lifecycle\n\
         .va \"{}\" va_dc_rebuild_lifecycle\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse rebuilt TEMP lifecycle deck");
    let points = Engine::default()
        .run_dc_sweep(&netlist, "TEMP", 25.0, 26.0, 1.0)
        .expect("rebuilt TEMP sweep runs");
    assert_rebuilt_lifecycle_values(&points, &[1.0, 11.0]);
    let _ = std::fs::remove_file(model);
}

#[test]
fn rebuilt_global_parameter_sweep_continues_accepted_veriloga_state() {
    let model = write_model("rebuilt_global_param", REBUILT_LIFECYCLE_MODEL);
    let deck = format!(
        "* rebuilt global parameter lifecycle\n\
         .param GAIN=1\n\
         X1 out 0 va_dc_rebuild_lifecycle gain={{GAIN}}\n\
         .va \"{}\" va_dc_rebuild_lifecycle\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse rebuilt parameter lifecycle deck");
    let points = Engine::default()
        .run_dc_sweep(&netlist, "gain", 1.0, 3.0, 1.0)
        .expect("rebuilt global parameter sweep runs");
    assert_rebuilt_lifecycle_values(&points, &[1.0, 1.0, 11.0]);
    let _ = std::fs::remove_file(model);
}

#[test]
fn rebuilt_device_parameter_sweep_continues_accepted_veriloga_state() {
    let model = write_model("rebuilt_device_param", REBUILT_LIFECYCLE_MODEL);
    let deck = format!(
        "* rebuilt device parameter lifecycle\n\
         RLOAD sense 0 1k\n\
         X1 out 0 va_dc_rebuild_lifecycle\n\
         .va \"{}\" va_dc_rebuild_lifecycle\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse rebuilt device lifecycle deck");
    let points = Engine::default()
        .run_dc_sweep(&netlist, "rload:r", 1.0e3, 3.0e3, 1.0e3)
        .expect("rebuilt device parameter sweep runs");
    assert_rebuilt_lifecycle_values(&points, &[1.0, 1.0, 11.0]);
    let _ = std::fs::remove_file(model);
}

#[test]
fn nested_rebuilt_sweep_uses_flattened_public_point_boundaries() {
    let model = write_model("rebuilt_nested", REBUILT_LIFECYCLE_MODEL);
    let deck = format!(
        "* nested rebuilt lifecycle\n\
         VSW sense 0 0\n\
         X1 out 0 va_dc_rebuild_lifecycle\n\
         .va \"{}\" va_dc_rebuild_lifecycle\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse nested rebuilt lifecycle deck");
    let outer = rspice_core::netlist::DcSecondSweep::linear("TEMP".to_string(), 25.0, 26.0, 1.0);
    let points = Engine::default()
        .run_dc_sweep2_with_abort(
            &netlist,
            "VSW",
            DcSweepRange {
                start: 0.0,
                stop: 1.0,
                step: 1.0,
            },
            Some(&outer),
            &NoAbort,
        )
        .expect("nested rebuilt sweep runs");
    assert_rebuilt_lifecycle_values(&points, &[1.0, 1.0, 1.0, 11.0]);
    let _ = std::fs::remove_file(model);
}

/// A hoisted inner-`if` snapshot does not leak across Newton evaluations.
///
/// The frontend snapshots every non-trivial `if` condition into a `__guardN`
/// assignment, which inside a block is evaluated only under that block's
/// guard. Before that gate an untaken block's snapshot read whatever the block
/// did not write: on the bytecode route the previous evaluation's value of `t`
/// (3.0, so `t > 0.1` read true from the second evaluation on), on the JIT
/// route zero. Its only consumer is ANDed with the block's own condition, so
/// `g` stays 1.0 on both routes and the operating point is the same whichever
/// route this build selects:
/// `--features veriloga` evaluates the bytecode, `--features veriloga-native`
/// the x64 JIT. The finite oracle in `rspice-veriloga` pins the snapshot
/// itself; this pins that the engine never sees it.
#[test]
fn a_hoisted_condition_snapshot_does_not_leak_across_evaluations() {
    let model = write_model(
        "condition_snapshot",
        r#"
`include "disciplines.vams"
module va_condition_snapshot(p, n);
    inout p, n;
    electrical p, n;
    parameter real vth = 0.5;
    real g, t;
    analog begin
        g = 1.0;
        if (V(p, n) > vth) begin
            t = V(p, n) - vth;
            if (t > 0.1) g = 2.0;
        end
        t = 3.0;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );
    // V(in) = 0.3 keeps V(p, n) below vth on every iteration, so the block is
    // never taken and the device is a 1 S conductance: V(out) = 0.3 / (1 + 1e-3).
    let deck = format!(
        "* hoisted condition snapshot across evaluations\n\
         V1 in 0 0.3\n\
         X1 in out va_condition_snapshot\n\
         R1 out 0 1k\n\
         .va \"{}\" va_condition_snapshot\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse snapshot deck");
    let result = Engine::default().run_dc_op(&netlist).expect("DC OP runs");
    let expected = 0.3 / (1.0 + 1.0e-3);
    let actual = node_voltage(&result, "out");
    assert!(
        (actual - expected).abs() < 1.0e-9,
        "V(out) = {actual}, expected {expected}: g must stay 1.0 on the second evaluation on"
    );

    let _ = std::fs::remove_file(model);
}

/// Plain Newton from the zero guess overshoots `ln()`'s domain on its second
/// iterate here. That is a rejected iterate, not a refused circuit: source
/// stepping walks in from a reachable bias and the operating point exists.
#[test]
fn a_nonfinite_verilog_a_dc_trial_is_rejected_and_source_stepped() {
    let model = write_model(
        "nonfinite_dc_trial",
        "module nonfinite_dc_trial(p,n); inout p,n; electrical p,n;\n\
             analog I(p,n) <+ 1.0e-3*ln(V(p,n) + 0.1);\n\
         endmodule\n",
    );
    let netlist = Netlist::parse_validated(&format!(
        "* plain Newton overshoots a log singularity from the zero guess\n\
         V1 in 0 DC -5\n\
         R1 in p 1k\n\
         X1 p 0 nonfinite_dc_trial\n\
         .va \"{}\" nonfinite_dc_trial\n\
         .end\n",
        deck_path(&model)
    ))
    .unwrap();
    let dc = Engine::default()
        .run_dc_op(&netlist)
        .expect("a non-finite trial iterate must reject the iterate, not the run");
    let voltage = node_voltage(&dc, "p");
    assert!(
        voltage > -0.1,
        "V(p) = {voltage} is outside the model's domain"
    );
    let residual = (voltage + 5.0) * 1.0e-3 + 1.0e-3 * (voltage + 0.1).ln();
    assert!(
        residual.abs() < 1.0e-6,
        "V(p) = {voltage} leaves KCL residual {residual}"
    );

    let _ = std::fs::remove_file(model);
}

/// The same overshoot, met inside `ddx()`: the current is `1e-3 *
/// ddx(F(V), V(p))` with `F(V) = (V + 0.1) ln(V + 0.1) - V`, so `ddx()`'s
/// operand is the one non-finite value at that iterate. Its non-finite
/// operand belongs to the iterate as any other does, on the interpreter and
/// on the native JIT alike: the trial is rejected and the operating point is
/// the one above.
#[test]
fn a_nonfinite_ddx_operand_is_a_rejected_dc_trial() {
    let model = write_model(
        "nonfinite_ddx_trial",
        "module nonfinite_ddx_trial(p,n); inout p,n; electrical p,n;\n\
             analog I(p,n) <+ 1.0e-3*ddx((V(p,n) + 0.1)*ln(V(p,n) + 0.1) - V(p,n), V(p));\n\
         endmodule\n",
    );
    let netlist = Netlist::parse_validated(&format!(
        "* plain Newton overshoots the domain of a ddx operand from the zero guess\n\
         V1 in 0 DC -5\n\
         R1 in p 1k\n\
         X1 p 0 nonfinite_ddx_trial\n\
         .va \"{}\" nonfinite_ddx_trial\n\
         .end\n",
        deck_path(&model)
    ))
    .unwrap();
    let dc = Engine::default()
        .run_dc_op(&netlist)
        .expect("a non-finite ddx operand must reject the iterate, not the run");
    let voltage = node_voltage(&dc, "p");
    let residual = (voltage + 5.0) * 1.0e-3 + 1.0e-3 * (voltage + 0.1).ln();
    assert!(
        voltage > -0.1 && residual.abs() < 1.0e-6,
        "V(p) = {voltage} leaves KCL residual {residual}"
    );

    let _ = std::fs::remove_file(model);
}

/// When no retry can produce a finite evaluation the run still fails - and the
/// failure has to name the instance, the failing contribution and the iterate
/// the device was handed, not just an iteration count.
#[test]
fn an_unreachable_verilog_a_domain_names_the_instance_and_its_iterate() {
    let model = write_model(
        "always_nonfinite",
        "module always_nonfinite(p,n); inout p,n; electrical p,n;\n\
             analog I(p,n) <+ 1.0e-3*ln(-1.0 - V(p,n)*V(p,n));\n\
         endmodule\n",
    );
    let netlist = Netlist::parse_validated(&format!(
        "* the module's argument is negative at every real bias\n\
         V1 in 0 DC 1\n\
         R1 in p 1k\n\
         X1 p 0 always_nonfinite\n\
         .va \"{}\" always_nonfinite\n\
         .end\n",
        deck_path(&model)
    ))
    .unwrap();
    let error = Engine::default()
        .run_dc_op(&netlist)
        .expect_err("no retry can make this module evaluate finitely");
    let message = error.to_string();
    let lowered = message.to_lowercase();
    assert!(lowered.contains("x1"), "{message}");
    assert!(
        message.contains("non-finite value at a trial iterate"),
        "{message}"
    );
    assert!(message.contains("contribution"), "{message}");
    assert!(message.contains("p="), "{message}");

    let _ = std::fs::remove_file(model);
}

/// A runtime refusal that does not depend on the iterate is structural, and
/// spending the convergence ladder on it only delays the same message.
///
/// `tap[1e30 + V(p,n)]` rounds outside the representable index range at every
/// real bias. Before R1.14 the compiler reported it as `InvalidNumericResult`,
/// which the marker classified as a rejectable trial, so the solve walked the
/// whole ladder — source stepping, pseudo-transient, gmin — before reporting
/// an index that was never going to come into range. It now carries
/// `InvalidRuntimeOperation` and ends the solve at the first stamp, with the
/// index and the instance still named.
#[test]
fn a_structural_runtime_refusal_fails_without_walking_the_convergence_ladder() {
    let structural = write_model(
        "structural_array_index",
        "module structural_array_index(p,n); inout p,n; electrical p,n;\n\
             real tap[0:1];\n\
             analog begin\n\
                 tap[0] = 1.0;\n\
                 tap[1] = 2.0;\n\
                 I(p,n) <+ 1.0e-3*tap[1.0e30 + V(p,n)];\n\
             end\n\
         endmodule\n",
    );
    let structural_netlist = Netlist::parse_validated(&format!(
        "* the index is outside the representable range at every bias\n\
         V1 in 0 DC 1\n\
         R1 in p 1k\n\
         X1 p 0 structural_array_index\n\
         .va \"{}\" structural_array_index\n\
         .end\n",
        deck_path(&structural)
    ))
    .unwrap();

    let rejectable = write_model(
        "rejectable_domain_edge",
        "module rejectable_domain_edge(p,n); inout p,n; electrical p,n;\n\
             analog I(p,n) <+ 1.0e-3*ln(-1.0 - V(p,n)*V(p,n));\n\
         endmodule\n",
    );
    let rejectable_netlist = Netlist::parse_validated(&format!(
        "* the module's argument is negative at every real bias\n\
         V1 in 0 DC 1\n\
         R1 in p 1k\n\
         X1 p 0 rejectable_domain_edge\n\
         .va \"{}\" rejectable_domain_edge\n\
         .end\n",
        deck_path(&rejectable)
    ))
    .unwrap();

    let engine = Engine::default();
    let error = engine
        .run_dc_op(&structural_netlist)
        .expect_err("an index outside the representable range has no reachable bias");
    let message = error.to_string();
    assert!(message.to_lowercase().contains("x1"), "{message}");
    assert!(message.contains("stamping failed"), "{message}");
    assert!(message.contains("runtime array index"), "{message}");
    assert!(
        !message.contains("non-finite value at a trial iterate"),
        "a structural refusal must not be reported as a rejectable trial: {message}"
    );

    // The ladder is what the classification buys back. Warm both module caches
    // first: the first run of a deck reads its source through the abort-polling
    // reader, so an unwarmed run counts polls this comparison is not about.
    engine.run_dc_op(&structural_netlist).expect_err("warm");
    engine.run_dc_op(&rejectable_netlist).expect_err("warm");

    let structural_polls = CountingAbort::new(usize::MAX);
    engine
        .run_dc_op_with_abort(&structural_netlist, &structural_polls)
        .expect_err("structural refusal");
    let rejectable_polls = CountingAbort::new(usize::MAX);
    engine
        .run_dc_op_with_abort(&rejectable_netlist, &rejectable_polls)
        .expect_err("every retry is still non-finite");
    assert!(
        structural_polls.count() < rejectable_polls.count(),
        "a structural refusal must end the solve before the aids the rejectable \
         trial walks: structural polled {}, rejectable polled {}",
        structural_polls.count(),
        rejectable_polls.count()
    );

    let _ = std::fs::remove_file(structural);
    let _ = std::fs::remove_file(rejectable);
}

/// Cancelling a run inside the last enabled convergence aid stops the run; it
/// does not convict the device of the failure that put the solve on the
/// ladder.
///
/// Every aid deforms the same equations the direct Newton could not evaluate
/// finitely, so the solve prefers the device's own diagnostic to whichever
/// exhausted budget an aid reports. A cancellation is not an exhausted budget.
/// Reporting the device's message for one makes `is_stopped()` false, and then
/// a cancelled sweep takes its next point and the materializer files a stopped
/// run as a broken deck.
#[test]
fn a_cancelled_convergence_aid_reports_the_stop_not_the_device() {
    let model = write_model(
        "always_nonfinite_cancelled",
        "module always_nonfinite_cancelled(p,n); inout p,n; electrical p,n;\n\
             analog I(p,n) <+ 1.0e-3*ln(-1.0 - V(p,n)*V(p,n));\n\
         endmodule\n",
    );
    let netlist = Netlist::parse_validated(&format!(
        "* the module's argument is negative at every real bias\n\
         V1 in 0 DC 1\n\
         R1 in p 1k\n\
         X1 p 0 always_nonfinite_cancelled\n\
         .va \"{}\" always_nonfinite_cancelled\n\
         .end\n",
        deck_path(&model)
    ))
    .unwrap();

    // Compiling the module reads its source through the abort-polling reader,
    // so the first run of a deck polls more often than every later one. Warm
    // the module cache before measuring, or the measurement counts polls the
    // cancelled run never makes.
    let engine = Engine::default();
    engine
        .run_dc_op(&netlist)
        .expect_err("no retry can make this module evaluate finitely");

    // The ladder is deterministic, so the uncancelled failure measures where
    // its polls are. The last one is inside the last enabled aid: under the
    // default convergence config source stepping and pseudo-transient
    // continuation have already escalated, GMIN stepping is running, and
    // arc-length continuation is off. That is exactly the aid whose `Aborted`
    // the preference rule used to swallow.
    let counter = CountingAbort::new(usize::MAX);
    let uncancelled = engine
        .run_dc_op_with_abort(&netlist, &counter)
        .expect_err("no retry can make this module evaluate finitely");
    assert!(
        uncancelled
            .to_string()
            .contains("non-finite value at a trial iterate"),
        "{uncancelled}"
    );
    let polls = counter.count();
    assert!(
        polls > 1,
        "the DC ladder polled its abort source {polls} time(s), so it has no interior poll to cancel at"
    );

    let abort = CountingAbort::new(polls - 1);
    let error = engine
        .run_dc_op_with_abort(&netlist, &abort)
        .expect_err("a cancelled operating point produces no solution");
    assert_eq!(
        abort.observed_at(),
        Some(polls),
        "the cancelled run never reached the poll that cancels it"
    );
    assert!(
        matches!(error, rspice_core::SimulationError::Aborted),
        "a cancelled DC solve reported the device's failure instead of the stop: {error:?}"
    );

    let _ = std::fs::remove_file(model);
}

/// One internal node and one named branch, wired as a series pair so both
/// unknowns carry a value worth naming.
const NAMED_UNKNOWNS: &str = "module named_unknowns(p,n); inout p,n; electrical p,n;
    electrical inner;
    branch (p,inner) bwire;
    parameter real r1=1000.0;
    parameter real r2=3000.0;
    analog begin
        V(bwire) <+ r1*I(bwire);
        I(inner,n) <+ V(inner,n)/r2;
    end endmodule";

fn named_unknowns_op() -> rspice_core::solver::SimulationResult {
    let model = write_model("named_unknowns", NAMED_UNKNOWNS);
    let netlist = Netlist::parse_validated(&format!(
        "* runtime verilog-a observable names\nV1 p 0 1\nX1 p 0 named_unknowns\n.va \"{}\" named_unknowns\n.op\n.end\n",
        deck_path(&model)
    ))
    .expect("deck parses");
    let result = Engine::default().run_dc_op(&netlist).expect("op solves");
    let _ = std::fs::remove_file(model);
    result
}

/// Spectre names an instance's internal net `X1.inner` and its branch current
/// `X1:bwire`, and a workbench probes them by those names. A positional
/// `__int1` is not a name anyone can type, and it moves the moment the module
/// declares another net above it.
#[test]
fn runtime_solver_unknowns_take_the_modules_own_names() {
    let result = named_unknowns_op();

    assert!(
        result
            .node_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("x1.inner")),
        "the internal node is absent from {:?}",
        result.node_names
    );
    assert!(
        result
            .node_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("x1:bwire")),
        "the branch unknown is absent from {:?}",
        result.node_names
    );
    assert!(
        !result
            .node_names
            .iter()
            .any(|name| name.contains("__int") || name.contains("__br")),
        "a positional unknown name survived: {:?}",
        result.node_names
    );

    // 1 V across a 1k series branch into a 3k shunt: the internal node sits at
    // three quarters of the supply and the branch carries a quarter milliamp.
    let inner = node_voltage(&result, "x1.inner");
    assert!((inner - 0.75).abs() < 1e-9, "internal node reads {inner}");
    let branch = node_voltage(&result, "x1:bwire");
    assert!(
        (branch.abs() - 0.25e-3).abs() < 1e-12,
        "branch current reads {branch}"
    );
}

/// The observable spelling belongs to the route's output layer, not to the
/// module: a probe written against a generated built-in keeps working when the
/// same module is compiled at runtime instead.
#[test]
fn the_operating_point_publishes_runtime_unknowns_like_the_generated_route() {
    let result = named_unknowns_op();

    let inner = result
        .try_dc_observable_named("N(X1_inner)")
        .expect("the operating point publishes the internal node");
    assert!((inner - 0.75).abs() < 1e-9, "N(X1_inner) reads {inner}");
    let branch = result
        .try_dc_observable_named("N(X1_bwire_BRANCH)")
        .expect("the operating point publishes the branch current");
    assert!(
        (branch.abs() - 0.25e-3).abs() < 1e-12,
        "N(X1_bwire_BRANCH) reads {branch}"
    );
}

/// An unnamed potential source has no declaration to name, so it keeps a
/// positional spelling rather than borrowing its endpoint names — those belong
/// to nets that already exist.
#[test]
fn an_unnamed_branch_unknown_keeps_a_positional_name() {
    let model = write_model(
        "unnamed_branch",
        "module unnamed_branch(p,n); inout p,n; electrical p,n;
            parameter real r1=1000.0;
            analog V(p,n) <+ r1*I(p,n);
        endmodule",
    );
    let netlist = Netlist::parse_validated(&format!(
        "* unnamed branch\nV1 p 0 1\nX1 p 0 unnamed_branch\n.va \"{}\" unnamed_branch\n.op\n.end\n",
        deck_path(&model)
    ))
    .expect("deck parses");
    let result = Engine::default().run_dc_op(&netlist).expect("op solves");
    let _ = std::fs::remove_file(model);

    assert!(
        result
            .node_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("x1:__br1")),
        "the unnamed branch lost its positional fallback: {:?}",
        result.node_names
    );
    assert!(
        result
            .dc_observables
            .iter()
            .all(|(name, _)| !name.contains("__br")),
        "an unnamed branch has no name to publish an observable under: {:?}",
        result.dc_observables
    );
}

#[test]
fn an_internal_node_no_contribution_reaches_is_tied_to_ground() {
    // HiSIM-SOI's body network exists only under COBCNODE=1. With it off, `x`
    // takes no contribution and `unused` never does, and either one left
    // floating made the device's stamp singular.
    let model = write_model(
        "unreached_internal_node",
        "module unreached(p,n); inout p,n; electrical p,n,x,unused;
        parameter integer body=0;
        analog begin
            I(p,n)<+V(p,n);
            if(body==1) begin I(p,x)<+V(p,x); I(x,n)<+V(x,n); end
        end endmodule",
    );
    for (body, conductance) in [(0, 1.0), (1, 1.5)] {
        let netlist = Netlist::parse_validated(&format!(
            "* conditional internal node\nV1 in 0 DC 1 AC 1\nR1 in p 1\nX1 p 0 unreached body={body}\n.va \"{}\" unreached\n.end\n",
            deck_path(&model)
        ))
        .unwrap();
        let engine = Engine::default();
        let expected = 1.0 / (1.0 + conductance);
        let dc = engine.run_dc_op(&netlist).unwrap();
        assert!(
            (node_voltage(&dc, "p") - expected).abs() < 1e-9,
            "body={body}: {}",
            node_voltage(&dc, "p")
        );
        for point in engine.run_ac(&netlist, &[1.0, 1e6]).unwrap() {
            let p = point
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("p"))
                .unwrap();
            let value = point.voltages[p];
            assert!(
                (value.re - expected).abs() < 1e-9 && value.im.abs() < 1e-12,
                "body={body}: {value}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn limexp_dc_value_and_ac_gain_follow_the_deck_even_on_a_warm_cache() {
    // At x=81, V(a)=2 and the normalized output is 1 or 2/e.
    for x in [79.0_f64, 80.0, 81.0, 90.0] {
        let model = write_model(
            "limexp_gain",
            &format!(
                "module gain(a,y); inout a,y; electrical a,y; \
             analog I(y)<+-limexp(40.5*V(a))/exp({x:.1}); endmodule"
            ),
        );
        for mode in ["legacy", "default", "strict", "legacy"] {
            let option = if mode == "default" {
                String::new()
            } else {
                format!(".options limexp={mode}\n")
            };
            let deck = format!(
                "* normalized exponential\n{option}.hdl \"{}\"\n\
                 Va a 0 DC {} AC 1\nRy y 0 1\nX1 a y gain\n.end\n",
                deck_path(&model),
                x / 40.5
            );
            let netlist = Netlist::parse(&deck).unwrap();
            let engine = Engine::default();
            let op = engine.run_dc_op(&netlist).unwrap();
            let ac = engine.run_ac(&netlist, &[1e3]).unwrap();
            let y = ac[0]
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("y"))
                .unwrap();
            let factor = if mode == "legacy" && x > 80.0 {
                (80.0 - x).exp()
            } else {
                1.0
            };
            let expected = if mode == "legacy" && x > 80.0 {
                factor * (x - 79.0)
            } else {
                1.0
            };
            let actual = node_voltage(&op, "y");
            assert!(
                (actual - expected).abs() < 1e-9 * expected,
                "{mode} x={x} DC {actual}"
            );
            let gain = ac[0].voltages[y];
            assert!(
                (gain - 40.5 * factor).norm() < 1e-9 * 40.5 * factor,
                "{mode} x={x} gain {gain}"
            );
        }
        let _ = std::fs::remove_file(model);
    }
    assert!(Netlist::parse("* bad mode\n.options limexp=unknown\n.end\n").is_err());
}

/// A junction driven by 1 mA through `limexp`, with and without `pnjlim`,
/// settles where its current balances the source, Vt ln(1 + 1 mA / Is), even
/// though the linear presolve parks its node at a megavolt, far past the
/// knee. Beyond its threshold `limexp` is a straight line, and a Jacobian that
/// kept growing there walked Newton down one thermal voltage per step from
/// that megavolt and called the result converged.
#[test]
fn a_limexp_junction_driven_far_past_its_knee_settles_on_its_current() {
    let vt = 1.380649e-23 * 300.15 / 1.602176634e-19;
    let expected = vt * (1.0e-3_f64 / 1.0e-14 + 1.0).ln();
    for limited in [false, true] {
        let voltage = if limited {
            "vd = $limit(V(a, c), \"pnjlim\", $vt, vcrit);"
        } else {
            "vd = V(a, c);"
        };
        let model = write_model(
            "limexp_junction",
            &format!(
                "`include \"constants.vams\"\n`include \"disciplines.vams\"\n\
module junction(a, c); inout a, c; electrical a, c; real vd, vcrit;\n\
analog begin\n\
  vcrit = $vt * ln($vt / (`M_SQRT2 * 1.0e-14));\n\
  {voltage}\n\
  I(a, c) <+ 1.0e-14 * (limexp(vd / $vt) - 1.0);\n\
end\nendmodule\n"
            ),
        );
        let deck = format!(
            "* limexp junction\n.hdl \"{}\"\nI1 0 a DC 1m\nX1 a 0 junction\n.op\n.end\n",
            deck_path(&model)
        );
        for mode in ["legacy", "strict"] {
            let deck = deck.replace(".op\n", &format!(".options limexp={mode}\n.op\n"));
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let result = Engine::default()
                .run_dc_op(&netlist)
                .unwrap_or_else(|error| panic!("{mode} limited={limited}: {error}"));
            let actual = node_voltage(&result, "a");
            assert!(
                (actual - expected).abs() <= 1.0e-6 * expected,
                "{mode} limited={limited}: V(a) = {actual} V, expected {expected} V"
            );
        }
        let _ = std::fs::remove_file(&model);
    }
}

/// A `pnjlim` junction behind 1 k from 5 V, and one fed 1 mA, both found by
/// the direct Newton alone. The linear presolve parks each junction near a
/// rail; the initial-junction load starts the limiter from the junction's
/// critical voltage instead, as ngspice-46's OSDI `init_lim` does, so no
/// convergence aid is needed.
#[test]
fn a_pnjlim_junction_starts_from_its_critical_voltage_without_an_aid() {
    let vt = 1.380649e-23 * 300.15 / 1.602176634e-19;
    let is = 1.0e-14_f64;
    // 5 = 1 k * is * (exp(v / vt) - 1) + v, by Newton on the diode equation.
    let mut behind_resistor = 0.7_f64;
    for _ in 0..100 {
        let current = is * ((behind_resistor / vt).exp() - 1.0);
        let residual = 1.0e3 * current + behind_resistor - 5.0;
        let slope = 1.0e3 * is * (behind_resistor / vt).exp() / vt + 1.0;
        behind_resistor -= residual / slope;
    }
    let fed_current = vt * (1.0e-3 / is + 1.0).ln();
    let model = write_model(
        "pnjlim_start",
        "`include \"constants.vams\"\n`include \"disciplines.vams\"\n\
module junction(a, c); inout a, c; electrical a, c; real vd, vcrit;\n\
analog begin\n\
  vcrit = $vt * ln($vt / (`M_SQRT2 * 1.0e-14));\n\
  vd = $limit(V(a, c), \"pnjlim\", $vt, vcrit);\n\
  I(a, c) <+ 1.0e-14 * (exp(vd / $vt) - 1.0);\n\
end\nendmodule\n",
    );
    for (drive, expected) in [
        (
            "V1 in 0 DC 5
R1 in a 1k",
            behind_resistor,
        ),
        ("I1 0 a DC 1m", fed_current),
    ] {
        let deck = format!(
            "* pnjlim start
.hdl \"{}\"
{drive}
X1 a 0 junction
.op
.end
",
            deck_path(&model)
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let collector = NoticeCollector::new();
        let _installed = collector.install();
        let result = Engine::default()
            .run_dc_op_with_abort(&netlist, &NoAbort)
            .unwrap_or_else(|error| panic!("{drive}: {error}"));
        let aids: Vec<_> = collector
            .take()
            .into_iter()
            .filter(|recorded| matches!(recorded.notice, EngineNotice::ConvergenceAid(_)))
            .collect();
        assert!(
            aids.is_empty(),
            "{drive}: the direct Newton answers: {aids:?}"
        );
        let actual = node_voltage(&result, "a");
        assert!(
            (actual - expected).abs() <= 1.0e-6 * expected,
            "{drive}: V(a) = {actual} V, expected {expected} V"
        );
    }
    let _ = std::fs::remove_file(model);
}

fn write_hdl(name: &str, source: &str) -> PathBuf {
    let path = write_model(name, source);
    let verilog = path.with_extension("v");
    std::fs::rename(&path, &verilog).expect("name the Verilog source");
    verilog
}

fn tran_waveform(result: &rspice_core::engine::TransientResult, name: &str) -> Vec<f64> {
    result
        .node_index_named(name)
        .and_then(|index| result.try_voltage_waveform(index))
        .unwrap_or_else(|| panic!("node {name} is in the transient result"))
        .to_vec()
}

const TERAOHM_DIVIDER: &str = "vd ind 0 dc 1\nrd1 ind mid 1e12\nrd2 mid 0 1e12\n";

/// The operating point and every transient point of `deck` read the
/// 1e12/1e12 Ohm divider at 0.5 V, the value ngspice-46 prints for it at
/// every point of a transient: the node beside it that has no DC path takes
/// GMIN alone, and every other node no floor. With the floor on every node
/// the divider read 0.49975012493753124 V.
fn assert_divider_carries_no_floor(deck: &str) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    let mid = node_voltage(&op, "mid");
    assert!((mid - 0.5).abs() <= 1.0e-12, "op v(mid) = {mid:e}");
    let tran = Engine::default()
        .run_tran(&netlist, 1e-6, 2e-8)
        .expect("the transient solves");
    for (time, value) in tran.time.iter().zip(tran_waveform(&tran, "mid")) {
        assert!(
            (value - 0.5).abs() <= 1.0e-12,
            "v(mid) = {value:e} at t = {time:e}"
        );
    }
}

/// Only the module's `ddt()` contributions reach `b`, so its DC equations
/// leave `b` without a DC path; the walk reads that from the compiled
/// module's stamps, as it reads a capacitor card's.
#[test]
fn a_node_only_a_modules_capacitor_reaches_is_held_alone() {
    let model = write_model(
        "va_c",
        "`include \"disciplines.vams\"\nmodule va_c(p, n);\n  inout p, n;\n  electrical p, n;\n  \
         parameter real c = 1p;\n  analog I(p, n) <+ ddt(c * V(p, n));\nendmodule\n",
    );
    assert_divider_carries_no_floor(&format!(
        "* module capacitors\n.va \"{}\" va_c\nv2 in2 0 dc 1\nr3 in2 a 1k\nxc1 a b va_c\n\
         xc2 b 0 va_c\n{TERAOHM_DIVIDER}.end\n",
        deck_path(&model)
    ));
    let _ = std::fs::remove_file(model);
}

/// The module's current into `u` reads `V(a, b)` and not `V(u)`: a
/// controlled current, open at `u` as a VCCS's output is, so `u` has no DC
/// path and its row is empty at zero gain.
#[test]
fn a_controlled_current_modules_output_is_held_alone() {
    let model = write_model(
        "va_g",
        "`include \"disciplines.vams\"\nmodule va_g(u, a, b);\n  inout u, a, b;\n  \
         electrical u, a, b;\n  parameter real m = 0;\n  analog I(u) <+ m * V(a, b);\nendmodule\n",
    );
    assert_divider_carries_no_floor(&format!(
        "* module VCCS\n.va \"{}\" va_g\nv1x inx 0 dc 1\nr1x inx 0 1k\nxg u inx 0 va_g\n\
         {TERAOHM_DIVIDER}.end\n",
        deck_path(&model)
    ));
    let _ = std::fs::remove_file(model);
}

/// A digital output held at Z drives nothing through its converter, so the
/// switch control it feeds has no DC path. Its module has no analog
/// equations, so the walk proves that, and only `o` is held; the divider
/// beside it keeps no floor.
#[test]
fn a_converter_held_at_z_holds_only_its_node() {
    let module = write_hdl(
        "level_z",
        "`timescale 1ns/1ps\nmodule level(o);\n  output o;\n  reg o;\n  initial o = 1'bz;\n\
         endmodule\n",
    );
    let deck = format!(
        "* Z-held converter beside a divider\n.hdl \"{}\"\nxm o level\ns1 in a o 0 swc\n\
         c1 a 0 1p\nvin in 0 dc 0.5\n{TERAOHM_DIVIDER}\
         .model swc sw vt=1.5 vh=0.1 ron=1k roff=1e12\n.end\n",
        deck_path(&module)
    );
    assert_divider_carries_no_floor(&deck);
    let op = Engine::default()
        .run_dc_op(&Netlist::parse(&deck).expect("deck parses"))
        .expect("the operating point solves");
    assert_eq!(node_voltage(&op, "o"), 0.0);
    let _ = std::fs::remove_file(module);
}

/// The switched-capacitor filter's `out` and `a` reach the input only
/// through switches open at 1e12 Ohm, so the 1e-15 S floor on every node
/// pulled its transient's operating point to v(out) = 0.498504; the
/// transient's operating point is now solved without the floor first, as
/// the DC operating point is, and starts at 0.5 V, the value the analog twin
/// of this deck reads at t = 0 under ngspice-46.
#[test]
fn a_switched_capacitor_transient_starts_without_the_nodal_floor() {
    let clock = write_hdl(
        "nonov_clk",
        "`timescale 1ns/1ps\nmodule nonov_clk(ph1, ph2);\n  output ph1, ph2;\n  reg ph1, ph2;\n  \
         initial begin\n    ph1 = 1'b0;\n    ph2 = 1'b0;\n  end\n  always begin\n    \
         #20 ph1 = 1'b1;\n    #460 ph1 = 1'b0;\n    #40 ph2 = 1'b1;\n    #460 ph2 = 1'b0;\n    \
         #20;\n  end\nendmodule\n",
    );
    let deck = format!(
        "* switched-capacitor low-pass\n.hdl \"{}\"\n.param vcc=1.8\nxclk ph1 ph2 nonov_clk\n\
         s1 in a ph1 0 swc\nc1 a 0 1p\ns2 a out ph2 0 swc\nc2 out 0 9p\n\
         .model swc sw vt=0.9 vh=0.1 ron=1k roff=1e12\nvin in 0 dc 0.5 sin(0.5 0.2 10k)\n.end\n",
        deck_path(&clock)
    );
    let result = Engine::default()
        .run_tran(&Netlist::parse(&deck).expect("deck parses"), 1e-6, 2e-9)
        .expect("the transient solves");
    for node in ["out", "a"] {
        let start = tran_waveform(&result, node)[0];
        assert!(
            (start - 0.5).abs() <= 1.0e-12,
            "v({node}) = {start:e} at t = 0, ngspice-46 0.5"
        );
    }
    let _ = std::fs::remove_file(clock);
}
