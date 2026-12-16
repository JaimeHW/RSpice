//! SDF timings in integer picoseconds. The VCD and the Verilog observer
//! independently see the delayed output rather than its local driver.

use super::files::{bench_in, run_directory, written};
use super::*;
use std::fs;

const BUF: &str = r#"`timescale 1ns/1ps
module cellbuf(output y, input a);
  assign y=a;
  specify (a => y)=1; endspecify
endmodule
"#;
const ABS: &str = r#"(DELAYFILE (SDFVERSION "3.0") (TIMESCALE 1 ns)
 (CELL (CELLTYPE "cellbuf") (INSTANCE) (DELAY (ABSOLUTE (IOPATH a y (1:2:4))))))"#;

#[test]
fn port_and_interconnect_isolate_receivers_on_the_same_wire() {
    let dir = run_directory("sdf-pins");
    let source = format!(
        r#"{BUF}
module tb;
  reg drive; wire bus,one,two,plain;
  cellbuf origin(bus,drive);
  cellbuf a0(plain,bus);
  cellbuf a1(one,bus);
  cellbuf a2(two,bus);
  initial begin
    $sdf_annotate("wires.sdf");
    $timeformat(-12,0,"",0);
    drive=0; #10 drive=1; #10 $finish;
  end
  always @(posedge plain) $display("plain %0t",$realtime);
  always @(posedge one) $display("one %0t",$realtime);
  always @(posedge two) $display("two %0t",$realtime);
endmodule"#
    );
    let sdf = r#"(DELAYFILE (SDFVERSION "3.0") (DIVIDER /) (TIMESCALE 1 ns)
 (CELL (CELLTYPE "tb") (INSTANCE)
    (DELAY (ABSOLUTE (INTERCONNECT origin/y a1/a (0.75)))))
 (CELL (CELLTYPE "cellbuf") (INSTANCE a2)
    (DELAY (ABSOLUTE (PORT a (1.25)) (IOPATH a y (2))))))"#;
    fs::write(dir.join("wires.sdf"), sdf).unwrap();
    let report = bench_in(&dir, &source, false);
    // The origin takes 1 ns. The sinks take (wire + path) of
    // (0 + 1), (0.75 + 1) and (1.25 + 2) ns.
    assert_eq!(stdout(&report), "plain 12000\none 12750\ntwo 14250\n");
    fs::write(dir.join("wires.sdf"), sdf.replace("origin/y", "a2/y")).unwrap();
    let error = run_digital_testbench(
        &[("tb.v".into(), source)],
        &HdlTestbenchOptions {
            run_directory: Some(dir.clone()),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("unmatched SDF record"), "{error}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn absolute_and_incremental_paths_retain_already_scheduled_edges_in_vcd() {
    let dir = run_directory("sdf-paths");
    fs::write(dir.join("base.sdf"), ABS).unwrap();
    fs::write(
        dir.join("add.sdf"),
        r#"(DELAYFILE (SDFVERSION "2.1") (TIMESCALE 100ps)
 (CELL (CELLTYPE "cellbuf") (INSTANCE) (DELAY (INCREMENT (IOPATH a y (5))))))"#,
    )
    .unwrap();
    let src = format!(
        r#"{BUF}
module tb;
  reg d;
  wire control, first, second;
  cellbuf u0(control,d);
  cellbuf u1(first,d);
  cellbuf u2(second,d);
  initial begin
    $dumpfile("trace.vcd"); $dumpvars(0, control, first, second);
    $sdf_annotate("base.sdf",u1,,"binding.log");
    $sdf_annotate("base.sdf",tb.u2);
    $sdf_annotate("add.sdf",u2);
    $timeformat(-12,0,"",0);
    d=0; #10 d=1;
    #1 $sdf_annotate("add.sdf",u2);
    #9 d=0; #5 $finish;
  end
  always @(posedge second) $display("rise %0t",$realtime);
  always @(negedge second) if ($time>5) $display("fall %0t",$realtime);
endmodule"#
    );
    let report = bench_in(&dir, &src, false);
    assert_eq!(stdout(&report), "rise 12500\nfall 23000\n");
    let log = written(&report, "binding.log");
    assert!(log.contains("line 2: tb.u1 matched 1"), "{log}");
    let text = written(&report, "trace.vcd");
    let trace = crate::io::vcd::parse_vcd_bytes_with_limits(
        text.as_bytes(),
        crate::resource::ResourceLimits::default(),
    )
    .unwrap();
    assert_eq!(trace.timescale.seconds(), 1e-12);
    for (name, rise, fall) in [
        ("control", 11000, 21000),
        ("first", 12000, 22000),
        ("second", 12500, 23000),
    ] {
        let signal = trace
            .signals
            .iter()
            .find(|s| s.variables.iter().any(|v| v.name == name))
            .unwrap();
        let changes: Vec<_> = signal
            .changes
            .iter()
            .filter(|c| c.tick >= 10000)
            .map(|c| c.tick)
            .collect();
        assert_eq!(changes, [rise, fall], "{name}: {text}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pathpulse_and_scale_type_use_the_selected_ticks_and_leave_the_control_inertial() {
    let dir = run_directory("sdf-pulse");
    fs::write(dir.join("inertial.sdf"), ABS).unwrap();
    fs::write(
        dir.join("transport.sdf"),
        ABS.replace("(DELAY (ABSOLUTE", "(DELAY (PATHPULSE a y (0)) (ABSOLUTE"),
    )
    .unwrap();
    let source = format!(
        r#"{BUF}
module tb;
  reg drive;
  wire filtered, passed;
  cellbuf u0(filtered,drive);
  cellbuf u1(passed,drive);
  initial begin
    $sdf_annotate("inertial.sdf",u0);
    $sdf_annotate("transport.sdf",u1,,,"TYPICAL","1:1:1","FROM_MAXIMUM");
    $timeformat(-12,0,"",0);
    drive=0; #10 drive=1; #1 drive=0; #9 drive=1; #5 $finish;
  end
  always @(filtered) if ($time>5) $display("control %b %0t",filtered,$realtime);
  always @(passed) if ($time>5) $display("pass %b %0t",passed,$realtime);
endmodule"#
    );
    let report = run_digital_testbench(
        &[("tb.v".into(), source)],
        &HdlTestbenchOptions {
            run_directory: Some(dir.clone()),
            delay_select: crate::config::HdlDelaySelect::Typ,
            ..Default::default()
        },
    )
    .unwrap();
    // The 1 ns pulse is shorter than both path delays. Only u1 passes
    // it, using the 4 ns maximum value with the typical scaling factor.
    assert_eq!(
        stdout(&report),
        "pass 1 14000\npass 0 15000\ncontrol 1 22000\npass 1 24000\n"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn conditional_edge_and_corner_selection_use_declaring_pins() {
    let dir = run_directory("sdf-guard");
    fs::write(
        dir.join("cells.sdf"),
        r#"(DELAYFILE (SDFVERSION "4.0") (TIMESCALE 1ns)
 (CELL (CELLTYPE "gate") (INSTANCE u)
  (DELAY (ABSOLUTE (COND EN == 1'b1 (IOPATH a y (1:2:4)))
                   (CONDELSE (IOPATH a y (1) (2:3:5))))))
 (CELL (CELLTYPE "flop") (INSTANCE ff)
  (DELAY (ABSOLUTE (IOPATH (posedge c) q (1:2:3))))))"#,
    )
    .unwrap();
    fs::write(
        dir.join("corner.cfg"),
        "MTM_SPEC = MINIMUM;\nSCALE_FACTORS = 1:1:0.5;",
    )
    .unwrap();
    let report = bench_in(
        &dir,
        r#"`timescale 1ns/1ps
module gate(output y,input a,input EN);
  assign y=a;
  specify if (EN) (a => y)=1; ifnone (a => y)=1; endspecify
endmodule
module flop(output reg q,input c,input d);
  always @(posedge c) q<=d;
  specify (posedge c => (q +: d))=1; endspecify
endmodule
module tb;
  reg drive, enable; wire out, sampled;
  gate u(out,drive,enable);
  flop ff(sampled,drive,enable);
  initial begin
    $sdf_annotate("cells.sdf",,"corner.cfg",,"MAXIMUM");
    $timeformat(-12,0,"",0);
    enable=1; drive=0; #10 drive=1; #5 enable=0; #5 drive=0; #5 $finish;
  end
  always @(out) if ($time>5) $display("out %0t",$realtime);
  always @(posedge sampled) $display("sampled %0t",$realtime);
endmodule"#,
        false,
    );
    assert_eq!(stdout(&report), "sampled 11500\nout 12000\nout 22500\n");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn setuphold_notifier_tracks_only_the_annotated_cell() {
    let dir = run_directory("sdf-timing");
    fs::write(
        dir.join("check.sdf"),
        r#"(DELAYFILE (SDFVERSION "3.0")
 (CELL (CELLTYPE "timing") (INSTANCE u)
  (TIMINGCHECK (SETUPHOLD d (posedge c) (2) (2)))))"#,
    )
    .unwrap();
    let report = bench_in(
        &dir,
        r#"`timescale 1ns/1ns
module timing(input d,input c,output reg flag);
  initial flag=0;
  specify $setuphold(posedge c,d,0,0,flag); endspecify
endmodule
module tb;
  reg a,clk; wire flag,other;
  timing u(a,clk,flag);
  timing control(a,clk,other);
  initial begin
    $sdf_annotate("check.sdf");
    a=0; clk=0; #9 a=1; #1 clk=1; #1 a=0; #5 $finish;
  end
  always @(flag or other) if ($time>0) $display("%0d %b %b",$time,flag,other);
endmodule"#,
        false,
    );
    let warnings: Vec<_> = report
        .records
        .iter()
        .filter(|r| {
            r.stream
                == HdlStream::Diagnostic {
                    severity: HdlSeverity::Warning,
                }
        })
        .map(|r| r.tick)
        .collect();
    assert_eq!(warnings, [10, 11]);
    assert_eq!(stdout(&report), "10 1 0\n11 0 0\n");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_file_bad_binding_and_invalid_scale_are_distinct_failures() {
    let dir = run_directory("sdf-errors");
    let src = format!(
        r#"{BUF}
module tb;
  reg d; wire out;
  cellbuf u(out,d);
  initial $sdf_annotate("broken.sdf",u);
endmodule"#
    );
    for (contents, expected) in [
        (None, "not found"),
        (Some(ABS.replace("1 ns", "3 ns")), "invalid SDF TIMESCALE"),
        (
            Some(ABS.replace("INSTANCE", "INSTANCE wrong")),
            "unmatched SDF INSTANCE",
        ),
        (Some(ABS.replace("cellbuf", "other")), "CELLTYPE"),
        (Some(ABS.replace("a y", "a Y")), "unmatched SDF record"),
        (
            Some(ABS.replace("IOPATH", "UNKNOWN")),
            "unsupported or malformed SDF",
        ),
    ] {
        if let Some(contents) = contents {
            fs::write(dir.join("broken.sdf"), contents).unwrap();
        }
        let error = run_digital_testbench(
            &[("tb.v".into(), src.clone())],
            &HdlTestbenchOptions {
                run_directory: Some(dir.clone()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("broken.sdf") && error.contains(expected),
            "{error}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restart_checks_input_identity_and_recovers_timing_without_an_extra_report() {
    let dir = run_directory("sdf-restart");
    let path = dir.join("timing.sdf");
    fs::write(&path, ABS).unwrap();
    let src = format!(
        r#"{BUF}
module tb;
  reg d; wire q; cellbuf u(q,d);
  initial begin $sdf_annotate("{}",u); d=0; #10 d=1; #10 d=0; end
endmodule"#,
        path.to_string_lossy().replace('\\', "/")
    );
    let plan = rspice_veriloga::VerilogACompiler::default()
        .compile_canonical_ir_module(&src, Some("tb"))
        .unwrap()
        .digital;
    let mut host = DigitalHost::new(
        &plan,
        TimeResolution::new(-12).unwrap(),
        SchedulerLimits::default(),
    );
    host.start().unwrap();
    host.advance_to(11000).unwrap();
    assert_eq!(host.drain_hdl_output().len(), 1);
    let saved = host.checkpoint(Default::default()).unwrap();
    for changed in [false, true] {
        let mut image = serde_json::to_value(&saved).unwrap();
        if changed {
            image["sdf"]["version"] = serde_json::json!(99);
        } else {
            image.as_object_mut().unwrap().remove("sdf");
        }
        let image = serde_json::from_value(image).unwrap();
        let error = host
            .restore_checkpoint(&image, Default::default())
            .unwrap_err();
        assert!(error.contains("SDF section"), "{error}");
    }
    let saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    let mut resumed = host
        .fresh()
        .restored_checkpoint(&saved, Default::default())
        .unwrap();
    assert_eq!(resumed.next_tick(), Some(12000));
    resumed.advance_to(21000).unwrap();
    assert_eq!(resumed.next_tick(), Some(22000));
    assert!(resumed.drain_hdl_output().is_empty());
    fs::write(&path, ABS.replace("1:2:4", "1:3:4")).unwrap();
    let error = host
        .restore_checkpoint(&saved, Default::default())
        .unwrap_err();
    assert!(error.contains("SDF checkpoint identity differs"), "{error}");
    assert_eq!(host.next_tick(), Some(12000));
    fs::remove_dir_all(dir).unwrap();
}
