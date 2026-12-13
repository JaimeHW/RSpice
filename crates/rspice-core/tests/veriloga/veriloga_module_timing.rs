use rspice_core::{
    Engine, Netlist, ProjectVerilogARuntimeRegistration, ProjectVerilogASourceRegistration,
    ResourceLimits, hold_project_veriloga_sources_for_session,
};
use rspice_veriloga::{CompilerOptions, VerilogACompiler};
use std::path::PathBuf;

const SOURCE: &str = r#"
`timescale 10ns/100ps
module coarse(q);
    output q; reg q;
    initial begin q=0; #0.125 q=1; end
endmodule
`timescale 1ns/1ps
module timed(p,n);
    inout p,n; electrical p,n;
    reg selected; wire late;
    coarse child(late);
    parameter real D=0.4505;
    initial begin selected=1; #D selected=0; end
    analog I(p,n) <+ (1 + selected + late) * V(p,n) / 1000;
endmodule
"#;

#[test]
fn module_time_queries_feed_digital_defaults_delays_and_analog_equations() {
    let source = r#"
`timescale 10ns/100ps
module coarse_query(q);
    output q; reg q;
    initial q=($simparam("timeUnit")==1e-8 && $simparam("timePrecision")==1e-10);
endmodule
`timescale 1ns/1ps
module queries(p,n);
    inout p,n; electrical p,n;
    reg selected; wire child_ok;
    coarse_query child(child_ok);
    parameter real D=$simparam("timeUnit")/2;
    initial begin
        selected=($simparam("timeUnit",99.0)==1e-9 && $simparam("timePrecision")==1e-12);
        #(D/1e-9) selected=0;
    end
    analog I(p,n)<+(1+selected+child_ok)*V(p,n)/1000;
endmodule
"#;
    let runtime = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(source, Some("queries"))
    .unwrap();
    let key = PathBuf::from(format!(
        "__rspice_project__/module-time-queries-{}/queries.va",
        std::process::id()
    ));
    let _installed = hold_project_veriloga_sources_for_session(
        [ProjectVerilogASourceRegistration::Runtime(
            ProjectVerilogARuntimeRegistration {
                source_key: key.clone(),
                aliases: vec!["timing_queries".into()],
                model: runtime.model,
                canonical_ir: runtime.canonical_ir,
                external_cells: None,
                delay_select: Default::default(),
            },
        )],
        ResourceLimits::default(),
    )
    .unwrap();
    let deck = Netlist::parse(&format!("* declaration-owned digital queries\nV1 in 0 1\nR1 in p 1000\nX1 p 0 timing_queries\n.va \"{}\" timing_queries\n.end\n", key.display())).unwrap();
    let result = Engine::default().run_tran(&deck, 1e-9, 0.2e-9).unwrap();
    let p = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case("p"))
        .unwrap();
    // `selected` steps at 0.5 ns and acts from the first instant after it:
    // the breakpoint itself solves the conductance that held up to it.
    let mut phases = [0; 2];
    for (&time, &voltage) in result.time.iter().zip(&result.voltages[p]) {
        let phase = usize::from(time > 0.5e-9 + 1e-20);
        phases[phase] += 1;
        let expected = if phase == 0 { 0.25 } else { 1.0 / 3.0 };
        assert!(
            (voltage - expected).abs() < 1e-9,
            "t={time:e}: {voltage}, expected {expected}"
        );
    }
    assert!(phases.into_iter().all(|count| count > 0));
    assert!(result.time.iter().any(|time| (time - 0.5e-9).abs() < 1e-20));
}

#[test]
fn module_timescales_drive_exact_mixed_breakpoints_from_file_and_sealed_sources() {
    let path = std::env::temp_dir().join(format!("rspice-module-timing-{}.va", std::process::id()));
    std::fs::write(&path, SOURCE).unwrap();
    struct SourceFile(PathBuf);
    impl Drop for SourceFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _file = SourceFile(path.clone());
    let runtime = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(SOURCE, Some("timed"))
    .unwrap();
    let key = PathBuf::from(format!(
        "__rspice_project__/module-timing-{}/timed.va",
        std::process::id()
    ));
    let _installed = hold_project_veriloga_sources_for_session(
        [ProjectVerilogASourceRegistration::Runtime(
            ProjectVerilogARuntimeRegistration {
                source_key: key.clone(),
                aliases: vec!["timed".into()],
                model: runtime.model,
                canonical_ir: serde_json::from_slice(
                    &serde_json::to_vec(&runtime.canonical_ir).unwrap(),
                )
                .unwrap(),
                external_cells: None,
                delay_select: Default::default(),
            },
        )],
        ResourceLimits::default(),
    )
    .unwrap();

    for (source, selection) in [(path, " module=timed"), (key, "")] {
        let deck = Netlist::parse(&format!("* two module time scales\nV1 in 0 1\nR1 in p 1000\nX1 p 0 timed\n.va \"{}\" timed{selection}\n.end\n", source.display().to_string().replace('\\', "/"))).unwrap();
        let result = Engine::default().run_tran(&deck, 2e-9, 0.2e-9).unwrap();
        let p = result
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case("p"))
            .unwrap_or_else(|| panic!("missing p in {:?}", result.node_names));
        // Each step acts from the first instant after its breakpoint, which
        // solves the conductance that held up to it.
        let mut phases = [0; 3];
        for (&time, &voltage) in result.time.iter().zip(&result.voltages[p]) {
            let phase = if time <= 0.451e-9 + 1e-20 {
                0
            } else if time <= 1.3e-9 + 1e-20 {
                1
            } else {
                2
            };
            phases[phase] += 1;
            let expected = if phase == 1 { 0.5 } else { 1.0 / 3.0 };
            assert!(
                (voltage - expected).abs() < 1e-9,
                "{} at {time:e}: {voltage}, expected {expected}",
                source.display()
            );
        }
        assert!(phases.into_iter().all(|count| count > 0));
        for event in [0.451e-9, 1.3e-9] {
            assert!(
                result.time.iter().any(|time| (time - event).abs() < 1e-20),
                "{}: missing breakpoint {event:e}",
                source.display()
            );
        }
    }
}

/// IEEE 1364-2005 sections 6.1.3 and 7.14: a delayed drive that reaches the
/// analog block is an exact breakpoint of the analog solution, and one the
/// inertial rule cancels is not: the stepper lands on the first activation the
/// analog side can see, and a cancelled update stops being one, so no analog
/// step is forced onto it. Nor is a drive that changes nothing the analog
/// block reads: `y` leaving `x` for 0 at 0.254 ns leaves `s` at 0.
#[test]
fn a_delayed_drive_is_a_breakpoint_and_a_cancelled_one_is_not() {
    let source = r#"
`timescale 1ns/1ps
module delayed(p,n);
    inout p,n; electrical p,n;
    reg a, s; wire y;
    assign #0.2537 y = a;
    initial begin s=0; a=0; #0.4 a=1; #0.1 a=0; #0.5 a=1; end
    always @(y) s = (y === 1'b1);
    analog I(p,n) <+ (1 + s) * V(p,n) / 1000;
endmodule
"#;
    let runtime = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(source, Some("delayed"))
    .unwrap();
    let key = PathBuf::from(format!(
        "__rspice_project__/module-delayed-drive-{}/delayed.va",
        std::process::id()
    ));
    let _installed = hold_project_veriloga_sources_for_session(
        [ProjectVerilogASourceRegistration::Runtime(
            ProjectVerilogARuntimeRegistration {
                source_key: key.clone(),
                aliases: vec!["delayed_drive".into()],
                model: runtime.model,
                canonical_ir: runtime.canonical_ir,
                external_cells: None,
                delay_select: Default::default(),
            },
        )],
        ResourceLimits::default(),
    )
    .unwrap();
    let deck = Netlist::parse(&format!("* a delayed drive\nV1 in 0 1\nR1 in p 1000\nX1 p 0 delayed_drive\n.va \"{}\" delayed_drive\n.end\n", key.display())).unwrap();
    let result = Engine::default().run_tran(&deck, 2e-9, 0.2e-9).unwrap();
    let p = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case("p"))
        .unwrap();
    // The delay rounds to 0.254 ns at the 1 ps precision. The pulse of `a`
    // from 0.4 ns to 0.5 ns is shorter than that, so `y` first rises at
    // 1.0 + 0.254 ns, and `s` with it.
    let rise = 1.254e-9;
    let mut phases = [0; 2];
    for (&time, &voltage) in result.time.iter().zip(&result.voltages[p]) {
        let phase = usize::from(time > rise + 1e-18);
        phases[phase] += 1;
        let expected = if phase == 0 { 0.5 } else { 1.0 / 3.0 };
        assert!(
            (voltage - expected).abs() < 1e-9,
            "t={time:e}: {voltage}, expected {expected}"
        );
    }
    assert!(phases.into_iter().all(|count| count > 0));
    assert!(
        result.time.iter().any(|time| (time - rise).abs() < 1e-18),
        "missing breakpoint {rise:e}"
    );
    // The update the pulse scheduled, due at 0.654 ns, was cancelled; the one
    // due at 0.254 ns moved nothing the analog block reads.
    for (event, what) in [
        (0.654e-9, "a cancelled update"),
        (0.254e-9, "an update the analog block cannot see"),
    ] {
        assert!(
            !result.time.iter().any(|time| (time - event).abs() < 1e-18),
            "{what} forced a step at {event:e}"
        );
    }
}
