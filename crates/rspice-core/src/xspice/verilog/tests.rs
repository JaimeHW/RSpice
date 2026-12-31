//! Executing digital Verilog, end to end.
//!
//! Every fixture here is compiled by the real front end and run by the real
//! host on the real event kernel. Nothing builds a plan by hand: a hand-built
//! plan would test the host against whatever shape the test author imagined,
//! and the shapes that matter are the ones the lowering emits.
//!
//! Each test names the clause of IEEE 1364-2005 it pins, and the expected
//! values are worked out from that clause rather than read off a run.

use super::*;
use crate::xspice::event_scheduler::{Instant, OscillationCause, SchedulerError, SchedulerLimits};
use rspice_veriloga::canonical_ir::digital_eval::DigitalEvalError;
use rspice_veriloga::canonical_ir::digital_value::FourStateValue;

fn port(name: &str, width: u32) -> DigitalPort {
    DigitalPort {
        name: name.to_string(),
        width,
    }
}

#[test]
fn invalid_language_inputs_are_distinct_from_unsupported_features() {
    let compile = |source: &str, icarus_extensions| {
        compile_digital_testbench(
            &[("test.v".into(), source.into())],
            &HdlTestbenchOptions {
                verilog_mode: true,
                icarus_extensions,
                ..Default::default()
            },
            Default::default(),
        )
        .map_err(|e| e.to_string())
    };
    for (input, reason, control) in [
        (
            "module t; reg a; always a=1; endmodule",
            "no timing control",
            "module t; reg a; always #1 a=1; endmodule",
        ),
        (
            "module t; reg [7:0] a = $signed(1.0); endmodule",
            "takes one integral argument",
            "module t; reg [7:0] a = $signed(8'h80); endmodule",
        ),
        (
            "module t; wire y; buf b(y); endmodule",
            "terminals on a `buf` gate",
            "module t; wire y; buf b(y,1'b0); endmodule",
        ),
        (
            "module t; wire y; not b(y); endmodule",
            "terminals on a `not` gate",
            "module t; wire y; not b(y,1'b0); endmodule",
        ),
        (
            "module child(input wire a,b); endmodule module t; child c(.a(0),1); endmodule",
            "mixed named and ordered module port connections",
            "module child(input wire a,b); endmodule module t; child c(.a(0),.b(1)); endmodule",
        ),
        (
            "module child #(parameter A=0,B=0)(); wire n; endmodule module t; child #(.A(0),1)c(); endmodule",
            "mixed named and ordered module parameter overrides",
            "module child #(parameter A=0,B=0)(); wire n; endmodule module t; child #(.A(0),.B(1))c(); endmodule",
        ),
        (
            "module t; generate generate wire a; endgenerate endgenerate endmodule",
            "nested generate region",
            "module t; generate wire a; endgenerate endmodule",
        ),
        (
            "module t; integer i; for(i=0;i<2;i=i+1) begin:g wire x; end endmodule",
            "not declared `genvar`",
            "module t; genvar i; for(i=0;i<2;i=i+1) begin:g wire x; end endmodule",
        ),
        (
            "module t; genvar j; for(genvar i=0;i<2;j=j+1) begin:g wire x; end endmodule",
            "an update of `j`",
            "module t; for(genvar i=0;i<2;i=i+1) begin:g wire x; end endmodule",
        ),
        (
            "module t; wire g; if(1) begin:g wire x; end endmodule",
            "block name 'g' conflicts",
            "module t; wire h; if(1) begin:g wire x; end endmodule",
        ),
        (
            "module t; wire a,y; u #(1,2,3) q(y,a); endmodule primitive u(y,a); output y; input a; table 0:0; 1:1; endtable endprimitive",
            "3 delay values",
            "module t; wire a,y; u #(1,2) q(y,a); endmodule primitive u(y,a); output y; input a; table 0:0; 1:1; endtable endprimitive",
        ),
        (
            "`default_nettype none\nmodule t; assign a=1; endmodule",
            "requires a net declaration",
            "`default_nettype none\nmodule t; wire a; assign a=1; endmodule",
        ),
    ] {
        let error = compile(input, true).unwrap_err();
        assert!(
            error.contains("test.v:") && error.contains(reason) && !error.contains("UNSUPPORTED"),
            "{error}"
        );
        compile(control, true).unwrap_or_else(|error| panic!("{control}: {error}"));
    }
    let standard = compile("module t; reg a; always a=1; endmodule", false).unwrap_err();
    assert!(
        standard.contains("UNSUPPORTED") && standard.contains("no timing control"),
        "{standard}"
    );
}

fn vectors(rows: &[&[&str]]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| row.iter().map(|value| (*value).to_string()).collect())
        .collect()
}

/// Every observation's values, flattened to `name=value` strings so an
/// expectation reads like a trace row.
fn rows(report: &DigitalRunReport) -> Vec<String> {
    report
        .observations
        .iter()
        .map(|observation| {
            observation
                .values
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

#[test]
fn digital_clock_queries_use_each_hierarchical_module_unit() {
    let source = "`timescale 10ns/1ps
        module child(q); output q; reg q; initial begin q=0; #0.15
            q=($realtime==0.15 && $time==0 && $stime==0 && $abstime>1.49999999999e-9 && $abstime<1.50000000001e-9);
        end endmodule
        `timescale 1ns/1ps
        module top(q,c); output q,c; reg q; wire c; child u(c);
        initial begin q=0; #1.5
            q=($realtime==1.5 && $time==2 && $stime==2 && $abstime>1.49999999999e-9 && $abstime<1.50000000001e-9);
        end endmodule";
    let design = CompiledDigitalDesign::compile(source, Some("top")).unwrap();
    let report = design
        .run(&DigitalStimulus {
            module: None,
            inputs: vec![],
            outputs: vec![port("q", 1), port("c", 1)],
            clock: None,
            step: 1500,
            settle: 0,
            vectors: vec![vec![], vec![]],
        })
        .unwrap();
    assert_eq!(rows(&report), ["q=0 c=0", "q=1 c=1"]);
}

// ===========================================================================
// Continuous assignment: section 6.1
// ===========================================================================

const COMBINATIONAL: &str = "\
module comb(a, b, y, n);
  input a, b;
  output y, n;
  wire a, b;
  wire y, n;
  assign y = a & b;
  assign n = ~a;
endmodule
";

/// A continuous assignment is a driver that is active from the start of the
/// simulation (section 6.1), so `y` is right at the first sample rather than
/// after the first input change.
#[test]
fn a_continuous_assignment_drives_from_time_zero() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("a", 1), port("b", 1)],
        outputs: vec![port("y", 1), port("n", 1)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["0", "0"], &["0", "1"], &["1", "0"], &["1", "1"]]),
    };
    let report = run_digital_verilog(COMBINATIONAL, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec!["y=0 n=1", "y=0 n=1", "y=0 n=0", "y=1 n=0"]
    );
}

#[test]
fn portless_generated_processes_resume_on_the_event_kernel() {
    let source = "module self_contained;
        reg [3:0] q; wire [3:0] w; genvar i;
        generate for (i=0; i<4; i=i+1) begin : gen
            initial begin q[i]=i%2; #2 q[i]=~q[i]; end
        end endgenerate
        assign w=q;
        endmodule";
    let design = CompiledDigitalDesign::compile(source, None).expect("portless design compiles");
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![],
        outputs: vec![port("w", 4)],
        clock: None,
        step: 2,
        settle: 1,
        vectors: vec![vec![], vec![], vec![]],
    };
    for _ in 0..2 {
        let report = design
            .run(&stimulus)
            .expect("generated processes execute and resume");
        assert_eq!(rows(&report), ["w=1010", "w=0101", "w=0101"]);
    }
}

// ===========================================================================
// Four-state resolution: sections 4.1 and 7.9
// ===========================================================================

const TRISTATE: &str = "\
module tri_bus(hi, lo, a, bus, and_x, or_x);
  input hi, lo, a;
  output bus, and_x, or_x;
  wire hi, lo, a;
  wire bus;
  wire and_x, or_x;
  wire unknown;
  assign unknown = 1'bx;
  assign bus = hi ? 1'b1 : 1'bz;
  assign bus = lo ? 1'b0 : 1'bz;
  assign and_x = a & unknown;
  assign or_x = a | unknown;
endmodule
";

/// Table 4-1 through all four driver states of a two-driver net, and the
/// controlling-value rule of table 4-2 beside it: `0 & x` is 0 while `1 & x` is
/// x, so a front end that propagates X unconditionally fails the first and one
/// that ignores X fails the second.
#[test]
fn two_drivers_and_a_controlling_value_follow_the_four_state_tables() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("hi", 1), port("lo", 1), port("a", 1)],
        outputs: vec![port("bus", 1), port("and_x", 1), port("or_x", 1)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[
            &["0", "0", "0"],
            &["1", "0", "0"],
            &["0", "1", "0"],
            &["1", "1", "0"],
            &["0", "0", "1"],
        ]),
    };
    let report = run_digital_verilog(TRISTATE, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec![
            // Neither driver on: the net is z, and 0 is controlling for AND
            // while 1 is not for OR.
            "bus=z and_x=0 or_x=x",
            "bus=1 and_x=0 or_x=x",
            "bus=0 and_x=0 or_x=x",
            // Both drivers on with opposite values: contention, which is x and
            // not either driver's value.
            "bus=x and_x=0 or_x=x",
            // a is 1, so AND is no longer controlled and OR is.
            "bus=z and_x=x or_x=1",
        ]
    );
}

// ===========================================================================
// Nonblocking assignment: section 11
// ===========================================================================

const SWAP: &str = "\
module swap(clk, rst, x, y);
  input clk, rst;
  output [3:0] x, y;
  wire clk, rst;
  reg [3:0] x, y;
  always @(posedge clk) begin
    if (rst) begin
      x <= 4'b0101;
      y <= 4'b1010;
    end else begin
      x <= y;
      y <= x;
    end
  end
endmodule
";

/// Both right-hand sides read the pre-edge values, so the pair alternates. A
/// scheduler that applied nonblocking updates eagerly would assign both the
/// same value on the first exchange and they would never diverge again.
#[test]
fn nonblocking_assignments_exchange_rather_than_collapse() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("rst", 1)],
        outputs: vec![port("x", 4), port("y", 4)],
        clock: Some(DigitalClock {
            port: "clk".to_string(),
            half_period: 5,
        }),
        step: 10,
        settle: 8,
        vectors: vectors(&[&["1"], &["0"], &["0"], &["0"]]),
    };
    let report = run_digital_verilog(SWAP, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec![
            // First edge seeds the pair.
            "x=0101 y=1010",
            "x=1010 y=0101",
            "x=0101 y=1010",
            "x=1010 y=0101",
        ]
    );
}

const PIPELINES: &str = "\
module pipelines(clk, rst, din, nb2, bl2);
  input clk, rst;
  input [3:0] din;
  output [3:0] nb2, bl2;
  wire clk, rst;
  wire [3:0] din;
  reg [3:0] nb0, nb1;
  reg [3:0] nb2;
  reg [3:0] bl0, bl1;
  reg [3:0] bl2;
  always @(posedge clk) begin
    if (rst) begin
      nb0 <= 4'b0;
      nb1 <= 4'b0;
      nb2 <= 4'b0;
    end else begin
      nb0 <= din;
      nb1 <= nb0;
      nb2 <= nb1;
    end
  end
  always @(posedge clk) begin
    if (rst) begin
      bl0 = 4'b0;
      bl1 = 4'b0;
      bl2 = 4'b0;
    end else begin
      bl0 = din;
      bl1 = bl0;
      bl2 = bl1;
    end
  end
endmodule
";

/// The whole contrast of section 11 in one design: three nonblocking
/// assignments in one block are a three-deep shift register because every
/// right-hand side reads the pre-edge state, while the same three written
/// blocking execute in source order inside the edge and carry `din` all the way
/// through in one clock.
#[test]
fn blocking_and_nonblocking_pipelines_have_different_depths() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("rst", 1), port("din", 4)],
        outputs: vec![port("nb2", 4), port("bl2", 4)],
        clock: Some(DigitalClock {
            port: "clk".to_string(),
            half_period: 5,
        }),
        step: 10,
        settle: 8,
        vectors: vectors(&[
            &["1", "0000"],
            &["0", "0001"],
            &["0", "0010"],
            &["0", "0100"],
            &["0", "0100"],
            &["0", "0100"],
        ]),
    };
    let report = run_digital_verilog(PIPELINES, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec![
            // Reset.
            "nb2=0000 bl2=0000",
            // `din` reaches bl2 on the very edge it is applied; the
            // nonblocking chain is still shifting zeros through.
            "nb2=0000 bl2=0001",
            "nb2=0000 bl2=0010",
            "nb2=0001 bl2=0100",
            "nb2=0010 bl2=0100",
            "nb2=0100 bl2=0100",
        ]
    );
}

// ===========================================================================
// Edge detection and asynchronous reset: sections 9.7.2 and table 5-2
// ===========================================================================

const REGISTER: &str = "\
module reg4(clk, rst, en, d, q, qd);
  input clk, rst, en;
  input [3:0] d;
  output [3:0] q, qd;
  wire clk, rst, en;
  wire [3:0] d;
  reg [3:0] q;
  reg [3:0] qd;
  always @(posedge clk or posedge rst) begin
    if (rst) begin
      q <= 4'b0;
      qd <= 4'b0;
    end else begin
      qd <= q;
      if (en) begin
        q <= d;
      end
    end
  end
endmodule
";

/// A sensitivity list with two edge terms runs on either of them and the body
/// decides which fired, and `qd` trails `q` by exactly one clock because both
/// are written nonblocking from the same edge.
#[test]
fn an_edge_triggered_register_loads_holds_and_resets() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("rst", 1), port("en", 1), port("d", 4)],
        outputs: vec![port("q", 4), port("qd", 4)],
        clock: Some(DigitalClock {
            port: "clk".to_string(),
            half_period: 5,
        }),
        step: 10,
        settle: 8,
        vectors: vectors(&[
            &["1", "0", "0000"],
            &["0", "1", "0001"],
            &["0", "1", "0010"],
            &["0", "0", "0100"],
            &["0", "1", "1000"],
        ]),
    };
    let report = run_digital_verilog(REGISTER, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec![
            // Reset is asynchronous and fires on its own rising edge, before
            // the first clock edge is even reached.
            "q=0000 qd=0000",
            "q=0001 qd=0000",
            "q=0010 qd=0001",
            // Enable low: `q` holds while `d` changes underneath, and `qd`
            // still samples the pre-edge `q`.
            "q=0010 qd=0010",
            "q=1000 qd=0010",
        ]
    );
}

// ===========================================================================
// Delay control: section 9.7.1
// ===========================================================================

const DELAYED: &str = "\
module delayed(go, out);
  input go;
  output out;
  wire go;
  reg out;
  always @(posedge go) begin
    out <= 1'b1;
    #7 out <= 1'b0;
  end
endmodule
";

/// A `#delay` suspends the process and resumes it that many time units later,
/// measured from the suspension. Sampled at 5, 15 and 25 time units, the
/// second observation is after the delay has expired and the third is not
/// disturbed by it.
#[test]
fn a_delay_resumes_the_process_that_many_time_units_later() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("go", 1)],
        outputs: vec![port("out", 1)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["0"], &["1"], &["1"]]),
    };
    let report = run_digital_verilog(DELAYED, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec![
            // No edge yet.
            "out=x",
            // The edge at t=10 set `out`; the delay expires at t=17, after
            // this sample at t=15.
            "out=1", // t=25, past the delay.
            "out=0",
        ]
    );
}

#[test]
fn delayed_nonblocking_updates_preserve_capture_order_and_nba_regions() {
    let source = "module timed(q,held,seen,inactive,done);
        output [7:0] q,held,seen,inactive; output done;
        reg [7:0] q,held,seen,inactive,data,duration; reg done;
        initial begin
          q=0; held=0; seen=0; inactive=0; done=0; data=1; duration=5;
          q <= #duration data;
          q <= #2 2;
          held[3:0] <= #3 data[3:0]; held[7:4] <= #3 4'ha;
          data=9; duration=9; done=1;
          #5 seen=q;
          q <= #0 3;
          #0 inactive=q;
        end endmodule";
    let report = run_digital_verilog(
        source,
        &DigitalStimulus {
            module: None,
            inputs: vec![],
            outputs: vec![
                port("q", 8),
                port("held", 8),
                port("seen", 8),
                port("inactive", 8),
                port("done", 1),
            ],
            clock: None,
            step: 1,
            settle: 0,
            vectors: vec![vec![]; 7],
        },
    )
    .unwrap();
    let values: Vec<Vec<String>> = report
        .observations
        .iter()
        .map(|row| row.values.iter().map(|(_, value)| value.clone()).collect())
        .collect();
    assert_eq!(values.len(), 7);
    for (tick, row) in values.iter().enumerate() {
        let q = if tick < 2 {
            0
        } else if tick < 5 {
            2
        } else {
            3
        };
        let held = if tick < 3 { 0 } else { 0xa1 };
        let before_nba = if tick < 5 { 0 } else { 2 };
        assert_eq!(
            *row,
            [
                format!("{q:08b}"),
                format!("{held:08b}"),
                format!("{before_nba:08b}"),
                format!("{before_nba:08b}"),
                "1".to_string()
            ],
            "tick {tick}"
        );
    }
    // A completed process's only future work can be an NBA wakeup. One due
    // past the last tick the host can represent lands after any run ends, so
    // the run goes on without it, as it does past a process delayed that far.
    let report = run_digital_verilog(
        "module overflow(q, r); output q, r; reg q, r;
         initial begin r = 0; q <= #2251799813685248 1; end
         initial begin #2251799813685248 r = 1; end
         endmodule",
        &DigitalStimulus {
            module: None,
            inputs: vec![],
            outputs: vec![port("q", 1), port("r", 1)],
            clock: None,
            step: 1,
            settle: 0,
            vectors: vec![vec![], vec![]],
        },
    )
    .expect("a delay past the representable range ends after the run");
    assert_eq!(rows(&report), ["q=x r=0", "q=x r=0"]);
}

#[test]
fn event_nonblocking_captures_observe_registration_order_and_deliver_once() {
    let source = "module events(q,late,captured,done,seen,real_ok,ordered);
        output [7:0] q,late,captured,seen,ordered; output done,real_ok;
        reg [7:0] q,late,captured,seen,data,ordered; reg done,real_ok,clk,a,b;
        real changed,held;
        initial begin
          q=0; late=0; captured=0; done=0; seen=0; real_ok=0; ordered=0;
          clk=0; a=0; b=0; changed=0.0; held=0.0; data=8'h41;
          captured <= @(negedge clk) data;
          q <= @(posedge clk) 8'h11; q <= @(posedge clk) 8'h22;
          held <= @(changed) 1.25;
          ordered <= @(posedge a) 1; ordered <= @(posedge b) 2;
          b=1; a=1;
          data=8'h99; clk=1; changed=2.0;
          late <= @(posedge clk) 8'h33;
          #0 seen=q;
          #1 real_ok=(held==1.25); clk=0;
          #1 clk=1;
          @(posedge clk) begin done=1; q=0; late=0; end
        end
        initial begin #3 clk=0; #1 clk=1; #1 clk=0; #1 clk=1; end
        endmodule";
    let report = run_digital_verilog(
        source,
        &DigitalStimulus {
            module: None,
            inputs: vec![],
            outputs: vec![
                port("q", 8),
                port("late", 8),
                port("captured", 8),
                port("done", 1),
                port("seen", 8),
                port("real_ok", 1),
                port("ordered", 8),
            ],
            clock: None,
            step: 1,
            settle: 0,
            vectors: vec![vec![]; 7],
        },
    )
    .unwrap();
    for (tick, row) in report.observations.iter().enumerate() {
        let q = if tick < 4 { 0x22 } else { 0 };
        let late = if (2..4).contains(&tick) { 0x33 } else { 0 };
        let captured = if tick == 0 { 0 } else { 0x41 };
        let actual: Vec<_> = row.values.iter().map(|(_, value)| value.clone()).collect();
        assert_eq!(
            actual,
            [
                format!("{q:08b}"),
                format!("{late:08b}"),
                format!("{captured:08b}"),
                u8::from(tick >= 4).to_string(),
                "00000000".to_string(),
                u8::from(tick >= 1).to_string(),
                "00000010".to_string()
            ],
            "tick {tick}"
        );
    }
}

// ===========================================================================
// Refusals
// ===========================================================================

#[test]
fn an_active_timescale_directive_executes() {
    let source = format!("`timescale 1ns/1ps\n{COMBINATIONAL}");
    let compiled = CompiledDigitalDesign::compile(&source, None).unwrap();
    assert_eq!(compiled.time_resolution().seconds_per_tick(), 1e-12);
    let result = compiled
        .run(&DigitalStimulus {
            module: None,
            inputs: vec![port("a", 1), port("b", 1)],
            outputs: vec![port("y", 1)],
            clock: None,
            step: 10,
            settle: 5,
            vectors: vectors(&[&["0", "0"]]),
        })
        .expect("declared timing executes");
    assert_eq!(result.observations.len(), 1);
}

/// A commented-out directive must not alter the compiled timing.
#[test]
fn a_commented_timescale_is_not_a_directive() {
    let source = format!("// `timescale 1ns/1ns\n{COMBINATIONAL}");
    run_digital_verilog(
        &source,
        &DigitalStimulus {
            module: None,
            inputs: vec![port("a", 1), port("b", 1)],
            outputs: vec![port("y", 1)],
            clock: None,
            step: 10,
            settle: 5,
            vectors: vectors(&[&["1", "1"]]),
        },
    )
    .expect("a comment is not a directive");
}

#[test]
fn the_digital_only_convenience_api_routes_mixed_modules_to_the_transient_host() {
    const MIXED: &str = "\
module mixed(p, n, a, y);
  inout p, n;
  electrical p, n;
  input a;
  output y;
  wire a, y;
  assign y = ~a;
  analog I(p, n) <+ V(p, n);
endmodule
";
    let error = run_digital_verilog(
        MIXED,
        &DigitalStimulus {
            module: None,
            inputs: vec![port("a", 1)],
            outputs: vec![port("y", 1)],
            clock: None,
            step: 10,
            settle: 5,
            vectors: vectors(&[&["0"]]),
        },
    )
    .expect_err("the vector-only API has no analog Newton contract");
    assert!(
        matches!(error, DigitalRunError::MixedSignalModule { .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("MixedSignalHost"), "{error}");
}

#[test]
fn a_stimulus_driving_a_net_the_design_drives_is_refused() {
    let error = run_digital_verilog(
        COMBINATIONAL,
        &DigitalStimulus {
            module: None,
            // `y` is an output the design drives; driving it from outside would
            // need resolution against a driver the stimulus does not have.
            inputs: vec![port("y", 1)],
            outputs: vec![port("n", 1)],
            clock: None,
            step: 10,
            settle: 5,
            vectors: vectors(&[&["1"]]),
        },
    )
    .expect_err("the design drives `y`");
    assert!(
        matches!(
            error,
            DigitalRunError::StimulusOnDrivenNet { drivers: 1, .. }
        ),
        "{error:?}"
    );
}

#[test]
fn a_stimulus_naming_a_port_the_design_lacks_is_refused() {
    let error = run_digital_verilog(
        COMBINATIONAL,
        &DigitalStimulus {
            module: None,
            inputs: vec![port("nope", 1)],
            outputs: vec![port("y", 1)],
            clock: None,
            step: 10,
            settle: 5,
            vectors: vectors(&[&["1"]]),
        },
    )
    .expect_err("there is no port called `nope`");
    assert!(
        matches!(error, DigitalRunError::UnknownSignal { .. }),
        "{error:?}"
    );
}

#[test]
fn a_vector_column_of_the_wrong_width_is_refused() {
    let error = run_digital_verilog(
        COMBINATIONAL,
        &DigitalStimulus {
            module: None,
            inputs: vec![port("a", 1), port("b", 1)],
            outputs: vec![port("y", 1)],
            clock: None,
            step: 10,
            settle: 5,
            vectors: vectors(&[&["01", "0"]]),
        },
    )
    .expect_err("`a` is one bit wide");
    assert!(
        matches!(error, DigitalRunError::VectorWidth { .. }),
        "{error:?}"
    );
}

// ===========================================================================
// Oscillation
// ===========================================================================

/// An NBA feedback loop with no delay, which IEEE 1364-2005 leaves as a
/// hang. The update occurs after the process re-arms its event control. `~x` is `x`, so an inverter feeding itself settles in four-state
/// logic; a `case` that maps every ambiguous value to a defined one does not,
/// and is the smallest thing that really oscillates.
const OSCILLATOR: &str = "\
module osc(seed, y);
  input seed;
  output y;
  wire seed;
  reg y;
  always @(y or seed) begin
    case (y)
      1'b1: y <= 1'b0;
      default: y <= 1'b1;
    endcase
  end
endmodule
";

/// The loop must reach the kernel's ceiling and report which process kept
/// firing, rather than running forever.
///
/// Driven through [`DigitalHost`] directly so the ceiling can be small: at the
/// production ceiling of ten thousand the test would still pass and would take
/// ten thousand times as long to say so.
#[test]
fn a_combinational_loop_reports_the_kernels_oscillation_diagnostic() {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let artifact = compiler
        .compile_canonical_ir_module(OSCILLATOR, None)
        .expect("the oscillator compiles");
    let plan = &artifact.digital;

    let limits = SchedulerLimits {
        max_delta_cycles_per_tick: 64,
        ..SchedulerLimits::default()
    };
    let mut host = DigitalHost::new(
        plan,
        TimeResolution::new(TIME_UNIT_EXPONENT).expect("1 ns is a legal resolution"),
        limits,
    );
    host.start().expect("nothing has woken the loop yet");

    let seed = host.signal("seed").expect("`seed` is declared");
    let error = host
        .force(seed, FourStateValue::splat(1, FourStateBit::Zero), 0)
        .expect_err("the loop cannot settle");

    let DigitalRunError::Scheduler(SchedulerError::Oscillation(diagnostic)) = &error else {
        panic!("expected the kernel's typed oscillation diagnostic, got {error:?}");
    };
    assert_eq!(diagnostic.cause, OscillationCause::DeltaCycleLimit);
    assert_eq!(diagnostic.delta_cycle_limit, 64);
    // The kernel reports the instant; the host names the tick of it on the
    // design's own grid, which is what the sentence prints.
    assert_eq!(diagnostic.at, Instant::ZERO);
    assert_eq!(diagnostic.tick, Some(0));
    // The report names the process that kept firing, which is the evidence
    // needed to find the loop.
    let (busiest, count) = diagnostic
        .entities
        .first()
        .expect("the diagnostic must name a driver");
    assert!(busiest.instance.starts_with("always#"), "{busiest:?}");
    assert!(*count > 1, "the busiest driver fired {count} time(s)");
    assert!(error.to_string().contains("did not settle"), "{error}");
}

/// A design that does settle must not trip the same ceiling, or the guard would
/// be reporting the size of the design rather than the depth of its settling.
#[test]
fn a_settling_design_stays_far_below_the_delta_ceiling() {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let artifact = compiler
        .compile_canonical_ir_module(COMBINATIONAL, None)
        .expect("the design compiles");
    let plan = &artifact.digital;

    let limits = SchedulerLimits {
        max_delta_cycles_per_tick: 8,
        ..SchedulerLimits::default()
    };
    let mut host = DigitalHost::new(
        plan,
        TimeResolution::new(TIME_UNIT_EXPONENT).expect("1 ns is a legal resolution"),
        limits,
    );
    host.start().expect("startup settles");
    let a = host.signal("a").expect("`a` is declared");
    let b = host.signal("b").expect("`b` is declared");
    host.force(a, FourStateValue::splat(1, FourStateBit::One), 0)
        .expect("settles");
    host.force(b, FourStateValue::splat(1, FourStateBit::One), 0)
        .expect("settles");
    let y = host.signal("y").expect("`y` is declared");
    assert_eq!(host.read(y).expect("declared").spelling(), "1");
}

/// Start `source` under ceilings far above what the runaway checks below need,
/// so a refusal that arrives is theirs and not the ceiling's.
fn start_runaway(source: &str) -> Result<(), DigitalRunError> {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let artifact = compiler
        .compile_canonical_ir_module(source, None)
        .expect("the design compiles");
    let limits = SchedulerLimits {
        max_delta_cycles_per_tick: 400_000,
        max_events_per_tick: 4_000_000,
        ..SchedulerLimits::default()
    };
    let mut host = DigitalHost::new(
        &artifact.digital,
        TimeResolution::new(TIME_UNIT_EXPONENT).expect("1 ns is a legal resolution"),
        limits,
    );
    host.start()
}

/// `always #0 x = ~x;` can only ever wait on `#0`, which resumes in the same
/// time step: time can never advance. The graph says so, so the host refuses
/// at its first check, naming the process by its line.
#[test]
fn a_loop_of_zero_delays_is_refused_by_its_line() {
    let error =
        start_runaway("module spin;\n  reg x;\n  initial x = 0;\n  always #0 x = ~x;\nendmodule\n")
            .expect_err("time can never advance");
    let DigitalRunError::ZeroDelayForever {
        process,
        tick,
        resumptions,
    } = &error
    else {
        panic!("expected the zero-delay refusal, got {error:?}: {error}");
    };
    assert_eq!(process, "always#1 (always, <input>:4)");
    assert_eq!(*tick, 0);
    assert!((1..=1 << 16).contains(resumptions), "{resumptions}");
    assert!(
        error.to_string().contains("never advance past tick 0"),
        "{error}"
    );
}

/// The same number of `#0` waits in a loop that ends is a legal program
/// (ivtest `pow_ca_signed` steps through millions), and runs to its end.
#[test]
fn a_finite_run_of_zero_delays_is_not_refused() {
    start_runaway(
        "module steps;\n  integer i;\n  reg done;\n  initial begin\n    \
         for (i = 0; i < 70000; i = i + 1) #0;\n    done = 1;\n  end\nendmodule\n",
    )
    .expect("a loop that ends is legal however many `#0` it waits on");
}

/// `forever n = n + 1;` never suspends. The interpreter refuses it once it
/// stands where no path reaches a timing control, naming the process by its
/// line, rather than running until the run is stopped.
#[test]
fn a_loop_with_no_timing_control_is_refused_by_its_line() {
    let error = start_runaway(
        "module spin;\n  integer n;\n  initial begin\n    n = 0;\n    forever n = n + 1;\n  \
         end\nendmodule\n",
    )
    .expect_err("the loop never waits");
    let DigitalRunError::Evaluation {
        process,
        error: cause,
    } = &error
    else {
        panic!("expected an evaluation refusal, got {error:?}: {error}");
    };
    assert_eq!(process, "initial#0 (initial, <input>:3)");
    assert_eq!(*cause, DigitalEvalError::LoopNeverWaits, "{error}");
    let text = error.to_string();
    assert!(
        text.starts_with("process initial#0 (initial, <input>:3) could not run: it is in a loop"),
        "{text}"
    );

    // `while (1)` too: its condition is a constant, so the exit edge is one
    // the branch can never take.
    let error = start_runaway(
        "module spin;\n  integer n;\n  initial begin\n    n = 0;\n    while (1) n = n + 1;\n  \
         end\nendmodule\n",
    )
    .expect_err("the loop never waits");
    assert!(
        matches!(
            &error,
            DigitalRunError::Evaluation {
                error: DigitalEvalError::LoopNeverWaits,
                ..
            }
        ),
        "{error}"
    );
}

/// A long loop that ends is not a runaway, however many blocks it enters
/// between suspensions.
#[test]
fn a_long_loop_that_ends_is_not_refused() {
    start_runaway(
        "module count;\n  integer i;\n  integer n;\n  initial begin\n    n = 0;\n    \
         for (i = 0; i < 400000; i = i + 1) n = n + 1;\n  end\nendmodule\n",
    )
    .expect("a loop that ends is legal however long it runs");
}

/// `while (x != 3) x = x + 2;` over an 8-bit `x` that starts even has a way
/// out it never takes, so the graph cannot call it endless and no count may.
/// It runs inside one activation until the run is stopped, and ends as the
/// run's abort.
#[test]
fn a_process_that_never_suspends_ends_at_the_runs_stop() {
    let polls = std::sync::atomic::AtomicU32::new(0);
    let stop = || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 3;
    let error = rspice_veriloga_runtime::loop_abort::with_hook(&stop, || {
        run_digital_testbench(
            &[(
                "tb.v".into(),
                "module tb;
  reg [7:0] x;
  initial begin
    x = 0;
    while (x != 3) x = x + 2;
  end
endmodule
"
                .into(),
            )],
            &HdlTestbenchOptions::default(),
        )
    })
    .expect_err("the loop never ends");
    assert!(
        matches!(
            &error,
            DigitalRunError::Evaluation {
                error: DigitalEvalError::Aborted,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(polls.load(std::sync::atomic::Ordering::Relaxed), 4);
    assert!(
        matches!(MixedSignalError::from(error), MixedSignalError::Aborted),
        "inside a circuit it is the run's abort"
    );
}

// ===========================================================================
// Real nets: Verilog-AMS LRM 2.4 section 3.7
// ===========================================================================

/// A real-valued port. Width zero is how the front end spells "no bits", and
/// the stimulus says the same so the two are checked against each other.
fn real_port(name: &str) -> DigitalPort {
    port(name, 0)
}

const RNM_GAIN: &str = "\
module rnm_gain(vin, vout, over);
  input wreal vin;
  output wreal vout;
  output over;
  reg over;
  assign vout = vin * 0.5 + 0.25;
  always @(vout) if (vout > 1.0) over = 1'b1; else over = 1'b0;
endmodule
";

/// A real in, an algebraic mapping, a real out — and a four-state flag driven
/// from a comparison on the way. The whole route in one run: a `wreal` port, a
/// continuous assignment in the real domain, and a process woken by section
/// 3.7's value-change event.
#[test]
fn a_real_valued_block_maps_its_input_and_flags_it() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![real_port("vin")],
        outputs: vec![real_port("vout"), port("over", 1)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["0.0"], &["1.0"], &["2.0"], &["-3.0"], &["4.0"]]),
    };
    let report = run_digital_verilog(RNM_GAIN, &stimulus).expect("the design must run");
    // vin/2 + 1/4, exactly representable at every one of these points, so the
    // expectation is the arithmetic and not a rounding of it.
    assert_eq!(
        rows(&report),
        vec![
            "vout=0.25 over=0",
            "vout=0.75 over=0",
            "vout=1.25 over=1",
            "vout=-1.25 over=0",
            "vout=2.25 over=1",
        ]
    );
}

const RNM_UNDRIVEN: &str = "\
module rnm_undriven(seen, level);
  input seen;
  output wreal level;
  wire seen;
endmodule
";

/// "If no driver is connected to a wreal net, its value shall be zero (0.0).
/// Unlike other digital nets which have an initial value of `z`, wreal nets
/// shall have an initial value of zero." — section 3.7, end to end.
#[test]
fn an_undriven_real_net_reads_zero_rather_than_high_impedance() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("seen", 1)],
        outputs: vec![real_port("level")],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["0"], &["1"]]),
    };
    let report = run_digital_verilog(RNM_UNDRIVEN, &stimulus).expect("the design must run");
    assert_eq!(rows(&report), vec!["level=0.0", "level=0.0"]);
}

const RNM_DAC: &str = "\
module rnm_dac(code, out);
  input [3:0] code;
  output wreal out;
  wire [3:0] code;
  wreal step3, step2, step1, step0;
  assign step3 = code[3] ? 8.0 : 0.0;
  assign step2 = code[2] ? 4.0 : 0.0;
  assign step1 = code[1] ? 2.0 : 0.0;
  assign step0 = code[0] ? 1.0 : 0.0;
  assign out = (step3 + step2) + (step1 + step0);
endmodule
";

/// A four-state bus in, a real out: the ladder weights each bit and sums them.
///
/// The bits never become a real. Each rung is a four-state *condition* choosing
/// between two real constants, which is the only bridge section 3.7 leaves open
/// without `$bitstoreal` — and is how a real-number DAC is actually written.
#[test]
fn a_real_valued_dac_ladder_weights_each_bit() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("code", 4)],
        outputs: vec![real_port("out")],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["0000"], &["0001"], &["0101"], &["1010"], &["1111"]]),
    };
    let report = run_digital_verilog(RNM_DAC, &stimulus).expect("the design must run");
    assert_eq!(
        rows(&report),
        vec!["out=0.0", "out=1.0", "out=5.0", "out=10.0", "out=15.0"]
    );
}

/// One source for the four resolved spellings, each pinned against the
/// arithmetic its keyword names. Two drivers, on the three combinations of
/// 2.0/3.0 and -3.0/-1.0 the selector reaches.
#[test]
fn each_wreal_resolution_combines_its_drivers_end_to_end() {
    for (keyword, expected) in [
        ("wrealsum", ["1.0", "2.0", "0.0"]),
        ("wrealavg", ["0.5", "1.0", "0.0"]),
        ("wrealmin", ["-1.0", "-1.0", "-3.0"]),
        ("wrealmax", ["2.0", "3.0", "3.0"]),
    ] {
        let source = format!(
            "module bus_case(sel, out);\n\
             \x20 input [1:0] sel;\n\
             \x20 output {keyword} out;\n\
             \x20 wire [1:0] sel;\n\
             \x20 assign out = sel[1] ? 3.0 : 2.0;\n\
             \x20 assign out = sel[0] ? -1.0 : -3.0;\n\
             endmodule\n"
        );
        let stimulus = DigitalStimulus {
            module: None,
            inputs: vec![port("sel", 2)],
            outputs: vec![real_port("out")],
            clock: None,
            step: 10,
            settle: 5,
            // 01: 2.0 and -1.0. 11: 3.0 and -1.0. 10: 3.0 and -3.0.
            vectors: vectors(&[&["01"], &["11"], &["10"]]),
        };
        let report = run_digital_verilog(&source, &stimulus)
            .unwrap_or_else(|error| panic!("`{keyword}` must run: {error}"));
        assert_eq!(
            rows(&report),
            expected
                .iter()
                .map(|value| format!("out={value}"))
                .collect::<Vec<_>>(),
            "{keyword}"
        );
    }
}

const RNM_WAKE: &str = "\
module rnm_wake(vin, ticks);
  input wreal vin;
  output [3:0] ticks;
  reg [3:0] ticks;
  initial ticks = 4'b0000;
  always @(vin) ticks = ticks + 4'b0001;
endmodule
";

/// `@(wreal)` wakes on a value change and on nothing else. The count rises once
/// per distinct value and stays put when the stimulus repeats one — including
/// across a change of one unit in the last place, because section 3.7's event
/// is a change of value and this host applies no tolerance to it.
#[test]
fn a_value_change_on_a_real_net_wakes_a_waiting_process() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![real_port("vin")],
        outputs: vec![port("ticks", 4)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[
            &["1.0"],
            &["1.0"],
            &["2.0"],
            &["2.0"],
            &["2.0000000000000004"],
            &["2.0000000000000004"],
        ]),
    };
    let report = run_digital_verilog(RNM_WAKE, &stimulus).expect("the design must run");
    // Three distinct values, so three wakeups: the repeats move nothing and
    // wake nothing, and the last pair differs from `2.0` by one unit in the
    // last place and does.
    assert_eq!(
        rows(&report),
        vec![
            "ticks=0001",
            "ticks=0001",
            "ticks=0010",
            "ticks=0010",
            "ticks=0011",
            "ticks=0011",
        ]
    );
}

/// A stimulus and a design that disagree about a port's domain are refused
/// rather than converted for. The design is the authority either way.
#[test]
fn a_stimulus_in_the_wrong_value_domain_is_refused() {
    let bits_for_a_real = DigitalStimulus {
        module: None,
        inputs: vec![port("vin", 1)],
        outputs: vec![real_port("vout"), port("over", 1)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["1"]]),
    };
    match run_digital_verilog(RNM_GAIN, &bits_for_a_real) {
        Err(DigitalRunError::StimulusValueDomain { name, port_is_real }) => {
            assert_eq!(name, "vin");
            assert!(port_is_real);
        }
        other => panic!("expected a domain refusal, got {other:?}"),
    }

    let a_real_for_bits = DigitalStimulus {
        module: None,
        inputs: vec![real_port("vin")],
        outputs: vec![real_port("vout"), real_port("over")],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["1.0"]]),
    };
    match run_digital_verilog(RNM_GAIN, &a_real_for_bits) {
        Err(DigitalRunError::StimulusValueDomain { name, port_is_real }) => {
            assert_eq!(name, "over");
            assert!(!port_is_real);
        }
        other => panic!("expected a domain refusal, got {other:?}"),
    }
}

/// A column that is not a number, for a port that carries one.
#[test]
fn a_real_column_that_is_not_a_number_is_refused() {
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![real_port("vin")],
        outputs: vec![real_port("vout"), port("over", 1)],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["1z0"]]),
    };
    match run_digital_verilog(RNM_GAIN, &stimulus) {
        Err(DigitalRunError::RealSpelling { port, spelling }) => {
            assert_eq!(port, "vin");
            assert_eq!(spelling, "1z0");
        }
        other => panic!("expected a spelling refusal, got {other:?}"),
    }
}

// ===========================================================================
// Compile once, run many: what a compiled design carries between runs
// ===========================================================================

/// Two modules with identical port lists that differ only in what `qd` loads.
///
/// Identical ports on purpose: every name a stimulus for one uses resolves in
/// the other, so nothing about *resolution* can catch a run against the wrong
/// design. That is what makes the module check worth having and what makes the
/// interleaving pin below mean something.
const TWO_REGISTERS: &str = "\
module reg_direct(clk, rst, en, d, q, qd);
  input clk, rst, en;
  input [3:0] d;
  output [3:0] q, qd;
  wire clk, rst, en;
  wire [3:0] d;
  reg [3:0] q;
  reg [3:0] qd;
  always @(posedge clk or posedge rst) begin
    if (rst) begin
      q <= 4'b0;
      qd <= 4'b0;
    end else begin
      qd <= q;
      if (en) begin
        q <= d;
      end
    end
  end
endmodule

module reg_inverted(clk, rst, en, d, q, qd);
  input clk, rst, en;
  input [3:0] d;
  output [3:0] q, qd;
  wire clk, rst, en;
  wire [3:0] d;
  reg [3:0] q;
  reg [3:0] qd;
  always @(posedge clk or posedge rst) begin
    if (rst) begin
      q <= 4'b0;
      qd <= 4'b0;
    end else begin
      qd <= ~q;
      if (en) begin
        q <= d;
      end
    end
  end
endmodule
";

/// The stimulus [`an_edge_triggered_register_loads_holds_and_resets`] uses,
/// as a function so the compile-once pins can drive several designs with it.
///
/// A design with state is what these pins need: a run that left anything
/// behind would show as a `q` that started where the last one stopped.
fn register_stimulus(module: Option<&str>) -> DigitalStimulus {
    DigitalStimulus {
        module: module.map(str::to_string),
        inputs: vec![port("rst", 1), port("en", 1), port("d", 4)],
        outputs: vec![port("q", 4), port("qd", 4)],
        clock: Some(DigitalClock {
            port: "clk".to_string(),
            half_period: 5,
        }),
        step: 10,
        settle: 8,
        vectors: vectors(&[
            &["1", "0", "0000"],
            &["0", "1", "0001"],
            &["0", "1", "0010"],
            &["0", "0", "0100"],
            &["0", "1", "1000"],
        ]),
    }
}

/// The trace [`an_edge_triggered_register_loads_holds_and_resets`] derives from
/// sections 9.7.2 and 5.2, restated here as the value a compiled design has to
/// keep producing.
const REGISTER_TRACE: [&str; 5] = [
    "q=0000 qd=0000",
    "q=0001 qd=0000",
    "q=0010 qd=0001",
    "q=0010 qd=0010",
    "q=1000 qd=0010",
];

/// The one-call route is the composition of the two halves and nothing else.
#[test]
fn the_one_call_route_is_the_compiled_route_composed() {
    let stimulus = register_stimulus(None);
    let one_call = run_digital_verilog(REGISTER, &stimulus).expect("the design must run");
    let compiled = CompiledDigitalDesign::compile(REGISTER, None).expect("the design must compile");
    let two_calls = compiled.run(&stimulus).expect("the design must run");
    assert_eq!(one_call, two_calls);
    assert_eq!(rows(&one_call), REGISTER_TRACE);
    assert!(format!("{compiled:?}").contains("reg4"), "{compiled:?}");
}

/// Two runs of one compiled design are identical, field for field.
///
/// The property the split rests on. Every kind of state this host keeps is
/// loaded by the first run — a `reg`, the nonblocking queue that carries
/// `qd <= q`, a process suspended on an edge, the clock level the harness
/// drives — and if any of it survived into the second run, the second's `q`
/// would start at `1000` rather than at the reset the first vector asserts.
#[test]
fn two_runs_of_one_compiled_design_produce_identical_reports() {
    let compiled = CompiledDigitalDesign::compile(REGISTER, None).expect("the design must compile");
    let stimulus = register_stimulus(None);
    let first = compiled.run(&stimulus).expect("the first run must run");
    for _ in 0..3 {
        assert_eq!(
            compiled.run(&stimulus).expect("a later run must run"),
            first
        );
    }
    assert_eq!(rows(&first), REGISTER_TRACE);
}

/// Runs of two compiled designs, interleaved, do not reach each other.
///
/// Both designs are stateful, carry the same port names, and are compiled from
/// the same source, so a plan shared where it should not be or a host reused
/// across designs would be visible in the trace rather than only in the timing.
#[test]
fn interleaved_runs_of_two_compiled_designs_do_not_reach_each_other() {
    let direct = CompiledDigitalDesign::compile(TWO_REGISTERS, Some("reg_direct"))
        .expect("`reg_direct` must compile");
    let inverted = CompiledDigitalDesign::compile(TWO_REGISTERS, Some("reg_inverted"))
        .expect("`reg_inverted` must compile");
    let direct_stimulus = register_stimulus(Some("reg_direct"));
    let inverted_stimulus = register_stimulus(Some("reg_inverted"));

    let direct_alone = direct.run(&direct_stimulus).expect("`reg_direct` must run");
    let inverted_alone = inverted
        .run(&inverted_stimulus)
        .expect("`reg_inverted` must run");

    // The two do differ, and where they must: the first clock edge after the
    // reset loads `qd` with `q` in one design and with `~q` in the other, and
    // `q` is `0000` there because the first vector asserted the asynchronous
    // reset.
    assert_eq!(rows(&direct_alone), REGISTER_TRACE);
    assert_eq!(rows(&inverted_alone)[1], "q=0001 qd=1111");

    for _ in 0..3 {
        assert_eq!(
            direct.run(&direct_stimulus).expect("`reg_direct` must run"),
            direct_alone
        );
        assert_eq!(
            inverted
                .run(&inverted_stimulus)
                .expect("`reg_inverted` must run"),
            inverted_alone
        );
    }
}

/// A stimulus naming another module is refused rather than run against this
/// one.
#[test]
fn a_stimulus_naming_another_module_is_refused_by_a_compiled_design() {
    let direct = CompiledDigitalDesign::compile(TWO_REGISTERS, Some("reg_direct"))
        .expect("`reg_direct` must compile");
    match direct.run(&register_stimulus(Some("reg_inverted"))) {
        Err(DigitalRunError::StimulusModule {
            compiled,
            requested,
        }) => {
            assert_eq!(compiled, "reg_direct");
            assert_eq!(requested, "reg_inverted");
        }
        other => panic!("expected a module refusal, got {other:?}"),
    }
    // A stimulus that names nothing is a stimulus that names this design.
    direct
        .run(&register_stimulus(None))
        .expect("an unnamed stimulus runs against whatever was compiled");
}

/// Every refusal the one-call route makes before running, the compile half
/// makes at compile time — which is the point of having a compile half.
#[test]
fn the_compile_half_makes_every_pre_run_refusal() {
    const TIMESCALED: &str = "`timescale 1ns/1us\nmodule t(a, y);\n  input a;\n  output y;\n  \
                              wire a;\n  assign y = ~a;\nendmodule\n";
    match CompiledDigitalDesign::compile(TIMESCALED, None) {
        Err(DigitalRunError::Compile { detail }) => {
            assert!(detail.contains("precision"), "{detail}")
        }
        other => panic!("expected a timescale refusal, got {other:?}"),
    }

    const MIXED: &str = "\
module mixed_pre(p, n, a, y);
  inout p, n;
  electrical p, n;
  input a;
  output y;
  wire a, y;
  assign y = ~a;
  analog I(p, n) <+ V(p, n);
endmodule
";
    match CompiledDigitalDesign::compile(MIXED, None) {
        Err(DigitalRunError::MixedSignalModule { module, .. }) => assert_eq!(module, "mixed_pre"),
        other => panic!("expected a mixed-module refusal, got {other:?}"),
    }

    match CompiledDigitalDesign::compile("module m(a); input a; endmodule\n", None) {
        Err(DigitalRunError::Compile { .. } | DigitalRunError::NoDigitalContent { .. }) => {}
        other => panic!("expected a refusal for a module with nothing to run, got {other:?}"),
    }
}

#[test]
fn computed_event_expressions_preserve_pulses_captures_and_current_clocks() {
    let source = "module computed(q,late,selected,guarded,real_ok,done);
      output [7:0] q; output late,selected,guarded,real_ok,done;
      reg [7:0] q; reg late,selected,guarded,real_ok,done,clk,enable;
      reg [3:0] bus; reg [1:0] index; real a,b,held;
      initial begin
        q=0; late=0; selected=0; guarded=0; real_ok=0; done=0;
        clk=0; enable=0; bus=0; index=0; a=0.0; b=0.0; held=0.0;
        q <= @(posedge (clk & enable)) 7; clk=1;
        q <= @(posedge (clk & enable)) 9; enable=1; enable=0;
        late <= @(posedge (clk & enable)) 1;
        selected <= @(bus[index]) 1; bus=4'b1000; index=1;
        guarded <= @(posedge (bus==4'b1010)) 1; bus=4'b1010;
        held <= @(a+b) 1.25; a=1.0; b=-1.0;
        #1 real_ok=(held==1.25); clk=0; enable=1;
        #1 clk=1; @(posedge (clk & enable)) done=1;
      end
      initial begin #3 clk=0; #1 clk=1; end
      endmodule";
    let report = run_digital_verilog(
        source,
        &DigitalStimulus {
            module: None,
            inputs: vec![],
            outputs: vec![
                port("q", 8),
                port("late", 1),
                port("selected", 1),
                port("guarded", 1),
                port("real_ok", 1),
                port("done", 1),
            ],
            clock: None,
            step: 1,
            settle: 0,
            vectors: vec![vec![]; 5],
        },
    )
    .unwrap();
    for (tick, row) in report.observations.iter().enumerate() {
        let actual: Vec<_> = row.values.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(
            actual,
            [
                "00001001",
                if tick >= 2 { "1" } else { "0" },
                "1",
                "1",
                if tick >= 1 { "1" } else { "0" },
                if tick >= 4 { "1" } else { "0" }
            ],
            "tick {tick}"
        );
    }
    let report = run_digital_verilog(
        "module timed(drive,q); input drive; output q; wire drive; reg q; initial q=0; always @(posedge (drive & ($time>=2))) q=1; endmodule",
        &DigitalStimulus { module:None, inputs:vec![port("drive",1)], outputs:vec![port("q",1)], clock:None, step:1, settle:0, vectors:vectors(&[&["1"],&["0"],&["1"]]) }
    ).unwrap();
    assert_eq!(
        report
            .observations
            .iter()
            .map(|row| row.values[0].1.as_str())
            .collect::<Vec<_>>(),
        ["0", "0", "1"]
    );
}

#[test]
fn repeat_controls_count_each_transition_and_retain_all_expression_baselines() {
    let source = "module repeated(q,blocked,done,computed,real_ok);
      output [7:0] q,blocked; output done,computed,real_ok;
      reg [7:0] q,blocked,data,n; reg done,computed,real_ok,a,b,arm; real r,held;
      initial begin
        q=0; blocked=0; done=0; computed=0; real_ok=0;
        a=0; b=0; arm=0; data=8'h42; n=3; r=0.0; held=0.0;
        q <= repeat (n) @(posedge a or posedge b) data;
        computed <= repeat (3) @(posedge (a & 1'b1) or negedge (a & 1'b1)) 1;
        held <= repeat (2.5) @(r+r) 1.25;
        #1 arm=1; #1 n=1; data=8'h99;
        a=1; b=1; a=0; r=1.0; r=2.0;
        #1 a=1; r=3.0;
        #1 real_ok=(held==1.25);
      end
      initial begin @(posedge arm) blocked = repeat (n) @(posedge a or posedge b) data; done=1; end
      endmodule";
    let report = run_digital_verilog(
        source,
        &DigitalStimulus {
            module: None,
            inputs: vec![],
            outputs: vec![
                port("q", 8),
                port("blocked", 8),
                port("done", 1),
                port("computed", 1),
                port("real_ok", 1),
            ],
            clock: None,
            step: 1,
            settle: 0,
            vectors: vec![vec![]; 5],
        },
    )
    .unwrap();
    for (tick, row) in report.observations.iter().enumerate() {
        let actual: Vec<_> = row.values.iter().map(|(_, value)| value.as_str()).collect();
        let delivered = if tick >= 3 { "01000010" } else { "00000000" };
        assert_eq!(
            actual,
            [
                delivered,
                delivered,
                if tick >= 3 { "1" } else { "0" },
                if tick >= 3 { "1" } else { "0" },
                if tick >= 4 { "1" } else { "0" }
            ],
            "tick {tick}"
        );
    }
}

// ===========================================================================
// Self-checking testbenches: system tasks end to end
//
// Expected text is what Icarus Verilog 13.0 printed for the same source
// (`iverilog -g2005`, `vvp -n`), less its own `$finish called at` line, which
// RSpice reports as a finish record instead.
// ===========================================================================

use crate::config::{HdlSeverity, HdlStream};

mod assertions;
mod bind;
mod checks;
mod clocking;
mod defparam;
mod delays;
mod expression_oracle;
mod files;
mod finals;
mod hierarchical;
mod overrides;
mod packages;
mod ports;
mod properties;
mod qualified;
mod sdf;
mod specify;
mod strengths;
mod threads;
mod time_zero;
mod trireg;
mod two_state;
mod udps;
mod values;
mod wreal4state;

fn testbench(files: &[(&str, &str)], options: &HdlTestbenchOptions) -> HdlTestbenchReport {
    let sources: Vec<_> = files
        .iter()
        .map(|(path, text)| (std::path::PathBuf::from(path), (*text).to_owned()))
        .collect();
    run_digital_testbench(&sources, options).expect("the testbench runs")
}

fn bench(source: &str, plusargs: &[&str]) -> HdlTestbenchReport {
    testbench(
        &[("tb.v", source)],
        &HdlTestbenchOptions {
            plusargs: plusargs
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect(),
            ..HdlTestbenchOptions::default()
        },
    )
}

/// Section 11. A #0 sees the old values before both nonblocking swaps.
/// The delayed enable samples the old a and wakes the expression once.
/// Icarus 13 and Verilator 5.048 (--timing) agree on this event order.
#[test]
fn inactive_swaps_and_delayed_enables_preserve_expression_edges() {
    let trace = both_orders(
        r#"module top;
  reg a, b, clk, en;
  reg [7:0] state;
  always @(posedge clk) begin
    a <= b;
    b <= a;
    state <= {state[6:0], a ^ b};
    en <= #2 a;
    $display("sample %b%b%b %b", a, b, en, state);
  end
  always @(posedge (en && b)) $display("gate %b%b%b %b", a, b, en, state);
  initial begin
    a = 0; b = 1; clk = 0; en = 0; state = 8'h55;
    repeat (3) begin
      #5 clk = 1;
      #0 $display("inactive %b%b%b %b", a, b, en, state);
      #1 $display("commit %b%b%b %b", a, b, en, state);
      #2 $display("delay %b%b%b %b", a, b, en, state);
      #2 clk = 0;
    end
    $finish;
  end
endmodule
"#,
    );
    assert_eq!(
        trace,
        "sample 010 01010101\n\
         inactive 010 01010101\n\
         commit 100 10101011\n\
         delay 100 10101011\n\
         sample 100 10101011\n\
         inactive 100 10101011\n\
         commit 010 01010111\n\
         gate 011 01010111\n\
         delay 011 01010111\n\
         sample 011 01010111\n\
         inactive 011 01010111\n\
         commit 101 10101111\n\
         delay 100 10101111\n"
    );
}

/// What one testbench prints under the source start order, after checking
/// that the reverse start order prints the same.
fn both_orders(source: &str) -> String {
    both_orders_in("tb.v", source)
}

fn both_sv_orders(source: &str) -> String {
    both_orders_in("tb.sv", source)
}

fn both_orders_in(name: &str, source: &str) -> String {
    let run = |schedule| {
        stdout(&testbench(
            &[(name, source)],
            &HdlTestbenchOptions {
                schedule,
                ..HdlTestbenchOptions::default()
            },
        ))
    };
    let source_order = run(HdlSchedule::Source);
    assert_eq!(
        run(HdlSchedule::ReverseActive),
        source_order,
        "the reverse start order printed something else"
    );
    source_order
}

fn diagnostics(
    report: &HdlTestbenchReport,
) -> impl Iterator<Item = &crate::config::HdlOutputRecord> {
    report
        .records
        .iter()
        .filter(|r| matches!(r.stream, HdlStream::Diagnostic { .. }))
}

fn stdout(report: &HdlTestbenchReport) -> String {
    report
        .records
        .iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| record.text.as_str())
        .collect()
}

/// `$display`/`$write`/`$strobe`/`$monitor`, `%t` under the design precision
/// and under `$timeformat`, `$random(seed)`, both plusarg functions and `%m`.
#[test]
fn standalone_verilog_uses_plain_keywords_and_restores_after_directives() {
    let source = r#"
        `begin_keywords "1800-2017"
        module first; endmodule
        `end_keywords
        `begin_keywords "1364-2005"
        module connect(output wire q); assign q=1; endmodule
        `end_keywords
        module top;
          wire timer;
          real inf;
          connect c(timer);
          initial begin inf=3.0; #1 $display("%b %0.1f",timer,inf); end
        endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    let report = testbench(&[("unit.v", source)], &options);
    assert_eq!(stdout(&report), "1 3.0\n");
    let sources = vec![(std::path::PathBuf::from("unit.vams"), source.to_owned())];
    assert!(matches!(
        run_digital_testbench(&sources, &HdlTestbenchOptions::default()),
        Err(DigitalRunError::Compile { .. })
    ));
    let ams_math = "module top; real x; initial x=abs(-2.0); endmodule";
    testbench(&[("math.vams", ams_math)], &HdlTestbenchOptions::default());
    assert!(matches!(
        run_digital_testbench(
            &[(std::path::PathBuf::from("math.v"), ams_math.to_owned())],
            &options
        ),
        Err(DigitalRunError::Compile { .. })
    ));
    let reserved = vec![(
        std::path::PathBuf::from("bad.v"),
        "module top; reg always; endmodule".to_owned(),
    )];
    assert!(matches!(
        run_digital_testbench(&reserved, &options),
        Err(DigitalRunError::Compile { .. })
    ));
}

#[test]
fn a_testbench_prints_what_icarus_prints() {
    let report = bench(
        "`timescale 1ns/100ps\n\
         module tb;\n\
         \x20 reg [7:0] a;\n\
         \x20 integer seed, r, n;\n\
         \x20 initial begin\n\
         \x20   a = 8'd5; seed = 7;\n\
         \x20   $display(\"start a=%d %h %b %o\", a, a, a, a);\n\
         \x20   $write(\"w%0d;\", a);\n\
         \x20   $display;\n\
         \x20   $strobe(\"strobe a=%0d at %t\", a, $time);\n\
         \x20   a = 8'd6;\n\
         \x20   #3 a = 8'd7;\n\
         \x20   $monitor(\"mon a=%0d t=%0t\", a, $time);\n\
         \x20   #2 a = 8'd8;\n\
         \x20   #1 a = 8'd8;\n\
         \x20   $timeformat(-9, 2, \" ns\", 10);\n\
         \x20   #1 $display(\"tf %t|\", $realtime);\n\
         \x20   r = $random(seed);\n\
         \x20   $display(\"r=%0d seed=%0d\", r, seed);\n\
         \x20   if ($test$plusargs(\"VERBOSE\")) $display(\"verbose\");\n\
         \x20   if ($value$plusargs(\"N=%d\", n)) $display(\"n=%0d\", n);\n\
         \x20   $display(\"%m %0s|%s|\", \"ab\", \"cd\");\n\
         \x20   $finish(0);\n\
         \x20 end\n\
         endmodule\n",
        &["+VERBOSE", "+N=42"],
    );
    assert_eq!(
        stdout(&report),
        "start a=  5 05 00000101 005\n\
         w5;\n\
         strobe a=6 at                    0\n\
         mon a=7 t=30\n\
         mon a=8 t=50\n\
         tf    7.00 ns|\n\
         r=-2146999808 seed=483484\n\
         verbose\n\
         n=42\n\
         tb ab|cd|\n"
    );
    assert_eq!(report.end, HdlTestbenchEnd::Finished);
    assert_eq!(report.finish_level, Some(0));
    assert_eq!(report.end_tick, 70);
    assert!((report.end_seconds - 7e-9).abs() < 1e-21);
    let finish = report.records.last().expect("a finish record");
    assert_eq!(
        finish.stream,
        HdlStream::Finish {
            stop: false,
            level: 0
        }
    );
    assert_eq!(
        (finish.origin.file.as_str(), finish.origin.line),
        ("tb.v", 23)
    );
    assert_eq!(finish.origin.scope, "tb");
}

/// Verilog time is a 64-bit count of the design's precision (IEEE 1364-2005
/// section 17.7.1), so a 1 fs design 18 s in still steps one femtosecond at
/// a time. From 8 s on, consecutive femtoseconds share one double of seconds
/// — here 2^54 to 2^54 + 3 fs are a single double — and each is still its
/// own time step: its delta cycles finish before the next tick starts. The
/// expected lines are Icarus Verilog 13's for this module.
#[test]
fn femtosecond_ticks_that_share_their_seconds_are_still_separate_time_steps() {
    const FAR: u64 = 1 << 54;
    let femtoseconds = TimeResolution::new(-15).expect("1 fs");
    let seconds = |tick: u64| Instant::from_tick(tick, femtoseconds).seconds();
    assert!(
        seconds(FAR) == seconds(FAR + 1) && seconds(FAR + 1) == seconds(FAR + 2),
        "the three ticks share one double"
    );
    let report = bench(
        "`timescale 1fs/1fs\n\
         module tb;\n\
         \x20 reg a, b;\n\
         \x20 initial begin\n\
         \x20   a = 0; b = 0;\n\
         \x20   #(64'd18014398509481984);\n\
         \x20   a = 1;\n\
         \x20   #1 a = 0;\n\
         \x20   #1 a = 1;\n\
         \x20   #1 $finish;\n\
         \x20 end\n\
         \x20 always @(a) b = a;\n\
         \x20 always @(b) $display(\"b=%b a=%b at %0t\", b, a, $time);\n\
         endmodule\n",
        &[],
    );
    assert_eq!(
        stdout(&report),
        "b=0 a=0 at 0\n\
         b=1 a=1 at 18014398509481984\n\
         b=0 a=0 at 18014398509481985\n\
         b=1 a=1 at 18014398509481986\n"
    );
    assert_eq!(report.end, HdlTestbenchEnd::Finished);
    assert_eq!(report.end_tick, FAR + 3);
}

#[test]
fn waits_drivers_and_nonblocking_writes_share_the_full_unsigned_clock() {
    let report = bench(
        r#"`timescale 1fs/1fs
module buf_p(input a, output y);
  assign y = a;
  specify (a => y) = 64'h8000000000000003; endspecify
endmodule
module tb;
  reg q, a;
  reg [63:0] delay = 64'h8000000000000001;
  wire d, path;
  assign #(delay) d = 1'b1;
  buf_p u(a, path);
  initial begin
    a = 1;
    q <= #(64'h8000000000000002) 1;
    #(64'h8000000000000000) $display("wait %0d", $time);
  end
  always @(posedge d) $display("driver %0d", $time);
  always @(posedge q) $display("nba %0d", $time);
  always @(posedge path) $display("path %0d", $time);
  initial #(-1) begin $display("last %0d", $time); $finish; end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "wait 9223372036854775808\ndriver 9223372036854775809\n\
         nba 9223372036854775810\npath 9223372036854775811\nlast 18446744073709551615\n"
    );
    assert_eq!(report.end_tick, u64::MAX);
}

/// A delay that ends past the last tick of 64-bit time has no time to fire
/// at. Icarus Verilog wraps it and fires it in the past; this is refused,
/// naming the process, the tick and the delay.
#[test]
fn a_delay_past_the_end_of_64_bit_time_is_refused_with_its_time() {
    let sources = [(
        std::path::PathBuf::from("tb.v"),
        "`timescale 1ns/1ns\n\
         module tb;\n\
         \x20 initial begin\n\
         \x20   #10;\n\
         \x20   #(64'h7FFFFFFFFFFFFFFF);\n\
         \x20   #(64'h7FFFFFFFFFFFFFFF) $display(\"wrapped\");\n\
         \x20 end\n\
         endmodule\n"
            .to_owned(),
    )];
    let error = run_digital_testbench(&sources, &HdlTestbenchOptions::default())
        .expect_err("the delay has no time to end at")
        .to_string();
    assert!(
        error
            .contains("asked at tick 9223372036854775817 for a delay of 9223372036854775807 ticks")
            && error.contains("past tick 18446744073709551615, the last of 64-bit simulation time")
            && error.contains("initial"),
        "{error}"
    );
}

/// IEEE 1364-2005 sections 12.4 and 17.1.1.6: a generate block is a scope,
/// so `%m` in a process written inside one names it. An unnamed block is
/// `genblk<n>`, `<n>` numbering the generate constructs of its scope from 1
/// in source order (section 12.4.3).
#[test]
fn hierarchical_name_format_names_generate_blocks() {
    let report = bench(
        "module main;\n\
         \x20 parameter foo = 2;\n\
         \x20 genvar i;\n\
         \x20 generate\n\
         \x20   for (i = 0; i < 2; i = i + 1) begin : L\n\
         \x20     if (1) begin\n\
         \x20       initial #(20 + i) $display(\"%m\");\n\
         \x20     end\n\
         \x20     initial #(10 + i) $display(\"%m\");\n\
         \x20   end\n\
         \x20   if (foo == 2) begin\n\
         \x20     initial #30 $display(\"%m\");\n\
         \x20   end\n\
         \x20   case (foo)\n\
         \x20     2: begin : X initial #40 $display(\"%m\"); end\n\
         \x20   endcase\n\
         \x20 endgenerate\n\
         \x20 initial begin : B $display(\"%m\"); end\n\
         endmodule\n",
        &[],
    );
    assert_eq!(
        stdout(&report),
        "main.B\nmain.L[0]\nmain.L[1]\nmain.L[0].genblk1\nmain.L[1].genblk1\nmain.genblk2\nmain.X\n"
    );
}

/// IEEE 1364-2005 section 17.1.3: `$monitor` prints at the end of a step in
/// which one of its arguments changed value, `$time` excepted. A change of
/// `bs` that leaves `bs[1]` as it was prints nothing.
#[test]
fn a_monitor_prints_when_an_argument_changes_value() {
    let report = bench(
        "module tb;\n\
         \x20 reg [7:0] bs;\n\
         \x20 initial begin\n\
         \x20   bs = 0;\n\
         \x20   $monitor(\"%0t %b\", $time, bs[1]);\n\
         \x20   #1 bs[0] = 1'b1;\n\
         \x20   #1 bs[1] = 1'b1;\n\
         \x20   #1 bs[3:2] = 2'b11;\n\
         \x20   #1 bs[1] = 1'b0;\n\
         \x20 end\n\
         endmodule\n",
        &[],
    );
    assert_eq!(stdout(&report), "0 0\n2 1\n4 0\n");
}

/// IEEE 1364-2005 section 17.1.3: `$monitoroff` stops the watching, and
/// `$monitoron` prints at once whether or not anything changed. A change made
/// before `$monitoroff` in the same step still prints at the step's end:
/// the section does not withdraw a display already due.
#[test]
fn monitoroff_stops_the_watching_and_monitoron_prints() {
    let report = bench(
        "module tb;\n\
         \x20 integer b;\n\
         \x20 initial begin\n\
         \x20   b = 0;\n\
         \x20   $monitor(\"%0t %0d\", $time, b);\n\
         \x20   #1 b = 1;\n\
         \x20   #1 b = 2; $monitoroff;\n\
         \x20   #1 b = 3;\n\
         \x20   #1 $monitoron;\n\
         \x20   #1 b = 5;\n\
         \x20 end\n\
         endmodule\n",
        &[],
    );
    assert_eq!(stdout(&report), "0 0\n1 1\n2 2\n4 3\n5 5\n");
}

/// Without plusargs neither function matches, and `$value$plusargs` leaves
/// its variable alone.
#[test]
fn unmatched_plusargs_leave_the_variable_unchanged() {
    let report = bench(
        "module tb; integer n; initial begin n = 9;\n\
         if (!$value$plusargs(\"N=%d\", n)) $display(\"no N, n=%0d\", n);\n\
         if (!$test$plusargs(\"V\")) $display(\"no V\"); end endmodule\n",
        &[],
    );
    assert_eq!(stdout(&report), "no N, n=9\nno V\n");
    assert_eq!(report.end, HdlTestbenchEnd::Quiescent);
}

/// IEEE 1364-2005 sections 17.1.1 and 17.9, against Icarus: field widths and
/// flags, unknown digits, the empty argument, the distribution functions and
/// the global `$random` stream; then the severity tasks.
#[test]
fn formats_distributions_and_severities_match_icarus() {
    let report = bench(
        "module sev;\n\
         \x20 integer seed, i;\n\
         \x20 initial begin\n\
         \x20   seed = 1;\n\
         \x20   $display(\"%0d %0d %0d\", $dist_uniform(seed, 0, 99), $dist_uniform(seed, 0, 99), seed);\n\
         \x20   seed = 3;\n\
         \x20   $display(\"%0d %0d\", $dist_normal(seed, 10, 4), $dist_poisson(seed, 5));\n\
         \x20   i = $random;\n\
         \x20   $display(\"%0d\", i);\n\
         \x20   $display(\"[%5d] [%-5d] [%05d] [%h] [%0h] [%e] [%0.3f] [%g] [%c] [%s]\", -3, 7, 42, 12'habc, 12'habc, 1.5, 3.14159, 0.0001, 65, \"hi\");\n\
         \x20   $display(\"[%t] [%0t] [%b] [%d] [%o]\", 1, 2, 4'bx01z, 8'bxxxxxxxx, 6'o7z);\n\
         \x20   $display(1.5, , 3);\n\
         \x20   $warning(\"careful %0d\", 1);\n\
         \x20   $error(\"bad %0d\", 2);\n\
         \x20   $fatal(0, \"boom\");\n\
         \x20   $display(\"never\");\n\
         \x20 end\n\
         endmodule\n",
        &[],
    );
    assert_eq!(
        stdout(&report),
        "0 11 475628535\n\
         9 8\n\
         303379748\n\
         [   -3] [7    ] [00042] [abc] [abc] [1.500000e+00] [3.142] [0.0001] [A] [hi]\n\
         [                   1] [2] [x01z] [  x] [7z]\n\
         1.50000           3\n"
    );
    let diagnostics: Vec<_> = report
        .records
        .iter()
        .filter_map(|record| match record.stream {
            HdlStream::Diagnostic { severity } => {
                Some((severity, record.text.as_str(), record.origin.line))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        diagnostics,
        [
            (HdlSeverity::Warning, "careful 1", 13),
            (HdlSeverity::Error, "bad 2", 14),
            (HdlSeverity::Fatal, "boom", 15),
        ]
    );
    assert_eq!(report.end, HdlTestbenchEnd::Fatal);
    assert_eq!(report.finish_level, Some(0));
    assert_eq!((report.warnings, report.errors, report.fatals), (1, 1, 1));
}

/// `$finish` ends the thread at once, the rest of its
/// tick still runs — other same-tick processes, the nonblocking update it
/// scheduled, the event that update wakes, and the strobe region — and no
/// later tick runs. Icarus prints the same four lines.
#[test]
fn finish_completes_its_tick_and_runs_no_later_one() {
    let report = bench(
        "`timescale 1ns/1ns\n\
         module fin;\n\
         \x20 reg a;\n\
         \x20 initial begin a = 0; #5 a <= 1; $display(\"finish at %0t\", $time); $finish(1); $display(\"never\"); end\n\
         \x20 always @(posedge a) $display(\"posedge a at %0t\", $time);\n\
         \x20 initial #5 $display(\"same tick\");\n\
         \x20 initial #5 $strobe(\"strobe at %0t\", $time);\n\
         \x20 initial #6 $display(\"next tick never\");\n\
         endmodule\n",
        &[],
    );
    assert_eq!(
        stdout(&report),
        "finish at 5\nsame tick\nposedge a at 5\nstrobe at 5\n"
    );
    assert_eq!(report.end, HdlTestbenchEnd::Finished);
    assert_eq!(report.finish_level, Some(1));
    assert_eq!(report.end_tick, 5);
}

/// `$stop` ends a batch run the way `$finish` does, and says it stopped.
#[test]
fn stop_ends_a_batch_run() {
    let report = bench(
        "module s; initial begin #2 $stop; $display(\"never\"); end endmodule\n",
        &[],
    );
    assert_eq!(report.end, HdlTestbenchEnd::Stopped);
    assert_eq!(report.finish_level, Some(1));
    assert!(matches!(
        report.records.last().map(|record| &record.stream),
        Some(HdlStream::Finish {
            stop: true,
            level: 1
        })
    ));
    assert_eq!(stdout(&report), "");
}

/// Every source is one compilation unit, every module
/// nothing instantiates is a root, and the roots are linked into one design;
/// `%m` of a root is its module name and each record keeps its own file line.
#[test]
fn every_uninstantiated_module_is_a_linked_root() {
    let report = testbench(
        &[
            (
                "zeta.v",
                "`timescale 1ns/1ns\nmodule zeta;\n  initial #1 $display(\"%m z\");\nendmodule\n",
            ),
            (
                "alpha.v",
                "module alpha;\n  initial $display(\"%m a\");\n  initial #2 $finish;\nendmodule\n",
            ),
        ],
        &HdlTestbenchOptions::default(),
    );
    assert_eq!(stdout(&report), "alpha a\nzeta z\n");
    let origins: Vec<_> = report
        .records
        .iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| (record.origin.file.as_str(), record.origin.line))
        .collect();
    assert_eq!(origins, [("alpha.v", 2), ("zeta.v", 3)]);
    assert_eq!(report.end, HdlTestbenchEnd::Finished);
    assert_eq!(report.end_tick, 2, "the timescale carried into alpha.v");
}

#[test]
fn a_digital_clocked_process_reads_data_before_the_nba_in_either_schedule() {
    let source = r#"module tb;
        reg clk, d, q;
        initial begin clk=0; d=0; #1 clk=1; d<=1; #1 $display("q=%b d=%b",q,d); end
        always @(posedge clk) q=d;
    endmodule"#;
    assert_eq!(both_orders(source), "q=0 d=1\n");
}

#[test]
fn root_discovery_distinguishes_event_controls_from_instantiations() {
    for (name, event) in [
        ("victim", "@victim"),
        ("victim", "@(victim)"),
        ("victim", "@victim #1"),
        (r"\edge.name ", r"@\edge.name "),
    ] {
        let source = format!(
            r#"module {name}; initial $display("alive"); endmodule
               module top;
                 reg {name}, seen;
                 always {event} seen = {name};
                 initial begin #1 {name}=1; #2 $display("seen=%b",seen); end
               endmodule"#
        );
        assert_eq!(both_orders(&source), "alive\nseen=1\n", "{source}");
        let selected = testbench(
            &[("roots.v", &source)],
            &HdlTestbenchOptions {
                top_module: Some("top".into()),
                ..Default::default()
            },
        );
        assert_eq!(stdout(&selected), "seen=1\n");
    }
}

#[test]
fn root_discovery_counts_wrappers_and_unselected_generate_instances() {
    let source = r#"module leaf; initial $display("%m"); endmodule
        module \empty.box ; leaf child(); endmodule
        module absent; initial $display("not a root"); endmodule
        module top;
          \empty.box \in.st ();
          generate if (0) begin : off
            if (1) begin : nested absent #() hidden(); end
          end endgenerate
        endmodule"#;
    let printed = both_orders(source);
    assert_eq!(printed.lines().count(), 1);
    assert!(
        printed.starts_with("top.") && printed.ends_with(".child\n"),
        "{printed}"
    );
}

/// The reverse schedule starts same-tick activations
/// in the reverse of source order, which is what exposes a racy test.
#[test]
fn the_reverse_schedule_reverses_same_tick_starts() {
    let source = "module r; initial $display(\"one\"); initial $display(\"two\"); endmodule\n";
    assert_eq!(stdout(&bench(source, &[])), "one\ntwo\n");
    let reversed = testbench(
        &[("r.v", source)],
        &HdlTestbenchOptions {
            schedule: HdlSchedule::ReverseActive,
            ..HdlTestbenchOptions::default()
        },
    );
    assert_eq!(stdout(&reversed), "two\none\n");
}

/// A free-running clock ends at the tick ceiling rather than running on.
#[test]
fn a_free_running_testbench_ends_at_the_tick_ceiling() {
    let report = testbench(
        &[("c.v", "module c; reg k = 0; always #1 k = ~k; endmodule\n")],
        &HdlTestbenchOptions {
            tick_ceiling: Some(10),
            ..HdlTestbenchOptions::default()
        },
    );
    assert_eq!(report.end, HdlTestbenchEnd::TickCeiling);
    assert_eq!(report.end_tick, 10);
}

/// An unpacked real array read through an invalid index, out of bounds or
/// with an `x` bit, is 0.0, and a blocking or nonblocking write through one
/// changes nothing; an integral array's element reads `x` (IEEE 1364-2005
/// section 5.2.2). Expected text is what Icarus Verilog 13.0 printed for the
/// same source.
#[test]
fn a_real_array_reads_zero_through_an_invalid_index() {
    let report = testbench(
        &[(
            "tb.v",
            r#"module tb;
  real r [1:3];
  reg [7:0] v [1:3];
  integer i, k;
  reg [3:0] xi;
  real q;
  initial begin
    for (i = 1; i <= 3; i = i + 1) begin
      r[i] = i + 0.5;
      v[i] = i;
    end
    xi = 4'bx01x;
    k = 7;
    q = r[0];      $display("r[0] = %f", q);
    q = r[4];      $display("r[4] = %f", q);
    q = r[k];      $display("r[k] = %f", q);
    q = r[xi];     $display("r[xi] = %f", q);
    q = r[-1];     $display("r[-1] = %f", q);
    $display("v[0] = %b v[k] = %b v[xi] = %b", v[0], v[k], v[xi]);
    $display("sum = %f", r[k] + 1.0);
    r[0] = 9.0;
    r[k] = 9.0;
    r[xi] = 9.0;
    r[4] <= 9.0;
    v[xi] = 8'hff;
    #1;
    $display("r = %f %f %f", r[1], r[2], r[3]);
    $display("v = %h %h %h", v[1], v[2], v[3]);
  end
endmodule
"#,
        )],
        &HdlTestbenchOptions::default(),
    );
    assert_eq!(
        stdout(&report),
        "r[0] = 0.000000\n\
         r[4] = 0.000000\n\
         r[k] = 0.000000\n\
         r[xi] = 0.000000\n\
         r[-1] = 0.000000\n\
         v[0] = xxxxxxxx v[k] = xxxxxxxx v[xi] = xxxxxxxx\n\
         sum = 1.000000\n\
         r = 1.500000 2.500000 3.500000\n\
         v = 01 02 03\n"
    );
}

/// Indexed part-selects (IEEE 1364-2005 section 5.2.1) read and write at a
/// run-time base on descending, ascending and offset vectors, array elements
/// and a function result, with out-of-range bits reading `x` and left
/// unwritten, an `x` base reading all `x` and writing nothing, and
/// nonblocking writes capturing the base when scheduled. A string operand is
/// eight bits per character (section 3.6), and a conversion to real treats `x`
/// and `z` bits as 0 (section 4.8.2).
#[test]
fn indexed_part_selects_strings_and_real_conversion_run_as_icarus_runs_them() {
    let report = bench(
        r#"module tb;
  reg [7:0] d;
  reg [0:7] a;
  reg [11:4] o;
  reg [7:0] m [0:3];
  reg [15:0] s;
  reg signed [95:0] u;
  integer i;
  reg [3:0] ix;
  real r;
  function [15:0] f;
    input integer k;
    begin
      f = 16'h0000;
      f[k +: 4] = 4'hf;
      f[k + 8 -: 2] = 2'b10;
    end
  endfunction
  initial begin
    d = 8'b1010_0110; a = 8'b1010_0110; o = 8'b1100_0011;
    i = 2;
    $display("r1 %b %b %b %b", d[i +: 4], d[i+3 -: 4], a[i +: 4], a[i+3 -: 4]);
    $display("r2 %b %b %b", o[i+4 +: 4], o[9 -: 3], o[i +: 4]);
    i = 6;  $display("r3 %b %b", d[i +: 4], a[i +: 4]);
    i = -2; $display("r4 %b %b", d[i +: 4], a[i +: 4]);
    i = 20; $display("r5 %b", d[i +: 4]);
    ix = 4'bx01x; $display("r6 %b", d[ix +: 2]);
    i = 1;
    d[i +: 3] = 3'b000; $display("w1 %b", d);
    a[i +: 3] = 3'b111; $display("w2 %b", a);
    i = 6; d[i +: 4] = 4'b0101; $display("w3 %b", d);
    i = -1; d[i -: 2] = 2'b11; $display("w4 %b", d);
    d[ix +: 2] = 2'b00; $display("w5 %b", d);
    o[i+8 +: 2] = 2'b01; $display("w6 %b", o);
    m[1] = 8'h00; i = 3; m[1][i +: 2] = 2'b11; $display("w7 %b %b", m[1], m[1][i-1 +: 4]);
    $display("f %h %h", f(0), f(13));
    i = 0; d = 0;
    d[i +: 2] <= 2'b11;
    i = 4;
    d[i +: 2] <= 2'b10;
    m[2] = 0;
    m[2][i -: 3] <= 3'b101;
    $display("n0 %b %b", d, m[2]);
    #1 $display("n1 %b %b", d, m[2]);
    s = i ? "1" : "0"; $display("s1 %h", s);
    s = "ab"; $display("s2 %h %s", s, s);
    u = {1'bx, 93'b0, 1'bz, 1'b1}; r = u + 0.5; $display("x1 %f", r);
  end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "r1 1001 1001 1001 1001\n\
         r2 0000 000 11xx\n\
         r3 xx10 10xx\n\
         r4 10xx xx10\n\
         r5 xxxx\n\
         r6 xx\n\
         w1 10100000\n\
         w2 11110110\n\
         w3 01100000\n\
         w4 01100000\n\
         w5 01100000\n\
         w6 11001011\n\
         w7 00011000 0110\n\
         f 010f e000\n\
         n0 00000000 00000000\n\
         n1 00100011 00010100\n\
         s1 0031\n\
         s2 6162 ab\n\
         x1 1.500000\n"
    );
}

/// A legal program may loop 200,000 times without suspending and step
/// through 30,000 `#0` waits at one tick: both are past the circuit-side
/// ceilings and well inside the HDL ones. Icarus 13 prints
/// `s=-1474936480 n=30000 t=0`.
#[test]
fn long_loops_and_zero_delay_chains_run_to_completion() {
    let report = bench(
        "module tb;
  integer i, s, n;
  reg [7:0] a;
  wire [7:0] na = ~a;
  initial begin
    s = 0;
    for (i = 0; i < 200000; i = i + 1) s = s + i;
    n = 0;
    for (i = 0; i < 30000; i = i + 1) begin
      a = i;
      #0;
      if (na === ~a) n = n + 1;
    end
    $display(\"s=%0d n=%0d t=%0t\", s, n, $time);
  end
endmodule
",
        &[],
    );
    assert_eq!(stdout(&report), "s=-1474936480 n=30000 t=0\n");
}

#[test]
fn unbased_fills_take_the_expression_width_and_a_single_bit_in_concatenations() {
    let output = both_orders(
        "module dut;
        reg [1:0] a=1;
        integer unsigned offset = -'d1;
        wire [1:0] c = a[-'d1 +: 2];
        wire [1:0] d = a[offset +: 2];
        reg [39:0] ones;
        reg [3:0] digits;
        reg [7:0] high, low, unknown, floating, bus;
        initial begin
            ones = '1;
            digits = {'0, '1, 'X, 'z};
            high = '1;
            low = '0;
            unknown = 'x;
            floating = 'Z;
            bus = 8'ha6;
            #1;
            $display(\"%b %b %b %b %b %b\", c === 'x, d === 'x, c, d, ones, digits);
            $display(\"%b %b %b %b %b\", high, low, unknown, floating, bus & '1);
        end
        endmodule",
    );
    assert_eq!(
        output.trim(),
        "1 1 xx xx 1111111111111111111111111111111111111111 01xz\n\
        11111111 00000000 xxxxxxxx zzzzzzzz 10100110"
    );
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    assert!(
        compiler
            .compile_canonical_ir("module m; reg [3:0] a; initial a=4'x; endmodule")
            .is_err()
    );
    let error = compiler
        .compile_canonical_ir("module m(p); inout p; electrical p; analog V(p)<+'x; endmodule")
        .expect_err("unknown bits have no analog value")
        .to_string();
    assert!(
        error.contains("four-state") || error.contains("discrete"),
        "{error}"
    );
}

/// A unit that declares no module still goes through the front end: a
/// directive, a missing include or a primitive in it can be in error, and only
/// a unit with nothing wrong in it has nothing to run.
#[test]
fn a_unit_without_a_module_reports_its_front_end_errors() {
    let run = |text: &str| {
        run_digital_testbench(
            &[("unit.v".into(), text.to_owned())],
            &HdlTestbenchOptions::default(),
        )
        .expect_err("a unit without a module runs nothing")
    };
    for (text, expected) in [
        (
            "`timescale 1ns/10ns",
            "precision no coarser than the time unit",
        ),
        ("`include \"absent.v\"\n", "Include file not found"),
        (
            "primitive p(output o, input a);\n  table\n    0 0 : 1;\n  endtable\nendprimitive\n",
            "2 input symbols for 1 inputs",
        ),
    ] {
        match run(text) {
            DigitalRunError::Compile { detail } => {
                assert!(detail.contains(expected), "{text}: {detail}");
            }
            other => panic!("{text}: expected a compile error, got {other:?}"),
        }
    }
    let defined =
        "primitive p(output o, input a);\n  table\n    0 : 1;\n  endtable\nendprimitive\n";
    match run(defined) {
        DigitalRunError::NoDigitalContent { .. } => {}
        other => panic!("expected nothing to run, got {other:?}"),
    }
}

/// Two processes that wake each other with no `#0` between them never settle
/// (Icarus 13 runs the same source forever). Once the step has run 2^10 delta
/// cycles the host finds it back in a state it was in, which proves it never
/// settles, and refuses it naming the loop.
#[test]
fn processes_waking_each_other_report_an_oscillation_promptly() {
    let error = run_digital_testbench(
        &[(
            "tb.v".into(),
            "module tb;
  reg a = 0, b = 0;
  always @(a) b = a;
  always @(b) a = ~b;
  initial #1 a = 1;
endmodule
"
            .into(),
        )],
        &HdlTestbenchOptions::default(),
    )
    .expect_err("the two processes never settle");
    let DigitalRunError::Scheduler(SchedulerError::Oscillation(diagnostic)) = &error else {
        panic!("expected an oscillation, got {error:?}");
    };
    let OscillationCause::RepeatedState { period } = diagnostic.cause else {
        panic!("expected a repeated state, got {:?}", diagnostic.cause);
    };
    // Proven within twice the delta cycles the search waits for.
    assert!(
        (1 << 10..1 << 11).contains(&diagnostic.delta_cycles),
        "{}",
        diagnostic.delta_cycles
    );
    assert!(
        error.to_string().contains(&format!(
            "after {} delta cycles its state repeats every {period}",
            diagnostic.delta_cycles
        )),
        "{error}"
    );
    // Both processes are named by kind, file and line with the variable each
    // writes, and the loop between them is closed through what each waits on.
    let text = error.to_string();
    for expected in [
        "at tick 1 (1e-9 s): after",
        "always#0 (always, tb.v:3) driving b fired",
        "always#1 (always, tb.v:4) driving a fired",
        "initial#2 (initial, tb.v:5) driving a fired 1 time",
        "zero-delay loop: b -> a -> b",
    ] {
        assert!(text.contains(expected), "missing `{expected}`: {text}");
    }
}

/// The smallest combinational loop, `assign a = ~a`, gated so that it starts
/// from a known value, is proven to repeat and named.
#[test]
fn a_continuous_assignment_feeding_itself_is_proven_never_to_settle() {
    let error = run_digital_testbench(
        &[(
            "tb.v".into(),
            "module tb;
  reg go = 0;
  wire a;
  assign a = go ? ~a : 1'b0;
  initial #1 go = 1;
endmodule
"
            .into(),
        )],
        &HdlTestbenchOptions::default(),
    )
    .expect_err("the assignment never settles");
    let DigitalRunError::Scheduler(SchedulerError::Oscillation(diagnostic)) = &error else {
        panic!("expected an oscillation, got {error:?}");
    };
    assert!(
        matches!(diagnostic.cause, OscillationCause::RepeatedState { .. }),
        "{error}"
    );
    assert!(diagnostic.delta_cycles < 1 << 17, "{error}");
    let text = error.to_string();
    for expected in [
        "event network did not settle at tick 1 (1e-9 s): after",
        "assign#1 (continuous assign, tb.v:4) driving a fired",
        "zero-delay loop: a -> a",
    ] {
        assert!(text.contains(expected), "missing `{expected}`: {text}");
    }
}

/// A ring of three inverters goes round in a period the search does not
/// compare at: it finds a multiple of it, and names the period itself.
#[test]
fn a_ring_is_named_by_its_own_period() {
    let error = run_digital_testbench(
        &[(
            "tb.v".into(),
            "module tb;
  reg go = 0;
  wire a, b, c;
  assign a = go ? ~c : 1'b0;
  assign b = ~a;
  assign c = ~b;
  initial #1 go = 1;
endmodule
"
            .into(),
        )],
        &HdlTestbenchOptions::default(),
    )
    .expect_err("the ring never settles");
    let DigitalRunError::Scheduler(SchedulerError::Oscillation(diagnostic)) = &error else {
        panic!("expected an oscillation, got {error:?}");
    };
    assert!(
        matches!(
            diagnostic.cause,
            OscillationCause::RepeatedState { period: 6 }
        ),
        "{error}"
    );
}

/// A count through 200,000 delta cycles at one time step never returns to a
/// state it was in, so it is not refused: it runs to its end, as in Icarus.
#[test]
fn a_long_zero_time_count_that_settles_is_not_refused() {
    let report = bench(
        "module tb;
  reg [31:0] c = 0;
  always @(c) if (c < 200000) c <= c + 1;
  initial begin #1 c = 1; #1 $display(\"%0d\", c); end
endmodule
",
        &[],
    );
    assert_eq!(stdout(&report), "200000\n");
}

/// A step that never settles and never repeats — a 64-bit count that would
/// take centuries to wrap — runs until the run is stopped, and ends as an
/// abort rather than a refusal.
#[test]
fn a_step_that_never_repeats_ends_at_the_runs_stop() {
    let polls = std::sync::atomic::AtomicU32::new(0);
    let stop = || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 3;
    let error = rspice_veriloga_runtime::loop_abort::with_hook(&stop, || {
        run_digital_testbench(
            &[(
                "tb.v".into(),
                "module tb;
  reg [63:0] c = 0;
  always @(c) c <= c + 1;
  initial #1 c = 1;
endmodule
"
                .into(),
            )],
            &HdlTestbenchOptions::default(),
        )
    })
    .expect_err("the count never ends");
    assert!(
        matches!(error, DigitalRunError::Scheduler(SchedulerError::Aborted)),
        "{error:?}"
    );
    assert_eq!(polls.load(std::sync::atomic::Ordering::Relaxed), 4);
}

#[test]
fn plain_real_parameters_retain_ieee_payloads_and_time_width() {
    let source = r#"module top;
        parameter time t=-1.0;
        localparam realtime r=0.25;
        parameter pinf=1.0/0.0;
        localparam pnan=$sqrt(-1.0);
        wire flag=(!pinf)||(!pnan);
        initial #1 $display("%h %0.2f %b %b%b",t,r,flag,!pinf,!pnan);
    endmodule"#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    let report = testbench(&[("real.v", source)], &options);
    assert_eq!(stdout(&report), "ffffffffffffffff 0.25 0 00\n");
    let invalid = "module bad; parameter real n=1.0/0.0; reg [n:0] q; endmodule";
    assert!(matches!(
        run_digital_testbench(
            &[(std::path::PathBuf::from("bad.v"), invalid.to_owned())],
            &options
        ),
        Err(DigitalRunError::Compile { .. })
    ));
}

#[test]
fn standalone_localparam_evaluation_respects_wildcard_functions_and_specialized_repetition() {
    let source = r#"
      module calc #(parameter n=77);
        function [1:0] high(input [2:0] arg);
          casez (arg)
            3'b1??: high=2;
            3'b01?: high=1;
            default: high=0;
          endcase
        endfunction
        localparam HIT=high(3'b01x), MISS=high(3'bx10);
        localparam WORD={4'b1000,{n{1'b0}}};
        localparam UNIT={1'b1,{n{1'b0}}};
        reg [3:0] quotient;
        initial begin
          quotient=WORD/UNIT;
          $display("%b %b %b",HIT,MISS,quotient);
        end
      endmodule
      module top; calc #(104) u(); endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("unit.v", source)], &options)),
        "01 00 1000\n"
    );
    let invalid = source.replace("calc #(104)", "calc #(-1)");
    assert!(
        run_digital_testbench(&[(std::path::PathBuf::from("bad.v"), invalid)], &options).is_err()
    );
}

#[test]
fn positional_ports_bind_disjoint_ranges_preserve_undriven_bits_and_join_inouts() {
    let source = r#"
      module part(.first(a[7:6]), , .rest({b,a[3:2]}), .out(y[5:0]));
        input [7:2] a;
        input b;
        output [5:0] y;
        assign y={b,a[7:3]};
      endmodule
      module jumper(x,x); inout x; endmodule
      module top;
        wire [5:0] y;
        wire left,right;
        reg drive;
        assign right=drive;
        jumper j(left,right);
        part p(2'b01,,3'b110,y);
        initial begin
          drive=0; #1 $display("%b %b %b",p.a,y,left);
          drive=1; #1 $display("%b",left);
        end
      endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("ports.v", source)], &options)),
        "01zz10 101zz1 0\n1\n"
    );
}

#[test]
fn standalone_structural_ports_share_selected_and_concatenated_net_bits() {
    let source = r#"
      module cell1(inout [2:0] w, input d);
        assign w={d,1'bz,1'b0};
      endmodule
      module netlist(a,b);
        inout [0:1] a;
        inout [2:1] b;
        cell1 c({a[1],b},1'b1);
      endmodule
      module leaf(input d, output y); assign y=!d; endmodule
      module tie(input x); pulldown(x); endmodule
      module top;
        wire [0:1] a;
        wire [2:1] b;
        wire [2:0] y;
        netlist n(a,b);
        tie t({b[2]});
        leaf l[1:3](3'b110,y);
        initial #1 $display("%b %b %b",a,b,y);
      endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("unit.v", source)], &options)),
        "z1 00 001\n"
    );
    for invalid in [
        source.replace("3'b110", "2'b10"),
        source.replace("wire [0:1] a;", "reg [0:1] a;"),
    ] {
        assert!(
            run_digital_testbench(&[(std::path::PathBuf::from("bad.v"), invalid)], &options)
                .is_err()
        );
    }
}

#[test]
fn standalone_switches_jointly_settle_overlapping_inout_aliases() {
    let source = r#"
      module link(inout [1:0] ab,input ena);
        tranif1(ab[1],ab[0],ena);
      endmodule
      module top;
        tri [0:3] line;
        reg drive, enable;
        assign line[0]=drive;
        link l(line[0:1],1'b1);
        link mid(line[1:2],enable);
        link r(line[2:3],1'b1);
        initial begin
          drive=1; enable=1; #1 $display("%b",line);
          enable=0; #1 $display("%b",line);
          drive=0; enable=1; #1 $display("%b",line);
          drive=1'bz; #1 $display("%b",line);
        end
      endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("unit.v", source)], &options)),
        "1111\n11zz\n0000\nzzzz\n"
    );
}

#[test]
fn plain_verilog_escaped_commas_are_signal_name_characters() {
    let source = r#"module top;
        reg \a,b.1 ;
        initial begin \a,b.1 =1; $display("%b",\a,b.1 ); end
    endmodule"#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(stdout(&testbench(&[("id.v", source)], &options)), "1\n");
    assert!(
        run_digital_testbench(
            &[(std::path::PathBuf::from("bad.v"), source.to_owned())],
            &Default::default()
        )
        .is_err()
    );
}

#[test]
fn indexed_defparams_follow_parameter_sized_instance_arrays_and_generated_scopes() {
    let source = r#"
      module leaf #(parameter v=0)(output [2:0] y); assign y=v; endmodule
      module bank #(parameter n=1)(output [3*n-1:0] q);
        leaf #(1) x[n-1:0](q);
      endmodule
      module top;
        wire [8:0] q;
        if (1) begin: cfg
          bank b(q);
        end
        localparam total=3;
        defparam top.cfg.b.x[2].v=6, cfg.b.n=total, cfg.b.x[0].v=4;
        genvar k;
        for(k=1;k<3;k=k+1) begin: row
          leaf f();
          defparam row[k].f.v=k+3;
        end
        initial #1 $display("%b %0d %0d",q,row[1].f.v,row[2].f.v);
      endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("unit.v", source)], &options)),
        "110001100 4 5\n"
    );
    for invalid in [
        source.replace("x[2].v", "x[3].v"),
        source.replace("row[k].f", "row[1].f"),
    ] {
        assert!(
            run_digital_testbench(&[(std::path::PathBuf::from("bad.v"), invalid)], &options)
                .is_err()
        );
    }
}

#[test]
fn standalone_packed_rows_are_unsigned_slices_in_declaration_order() {
    let source = r#"
      module rows #(parameter n=4);
        reg signed [1:n][3:0] data;
        wire [n:1][3:0] output_rows;
        assign output_rows[3-:2]=data[1+:2];
        assign output_rows[1]=data[3];
        integer i;
        initial begin
          data=0;
          for(i=1;i<=n;i=i+1) data[i]=i+8;
          data[2][1]=0;
          i=32'h40000003;
          data[i]=0;
          #1 $display("%h %h %h %h %b",data,output_rows,data[1:2],data[3-:2],data[0]);
        end
      endmodule
      module top; rows #(3) u(); endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("unit.v", source)], &options)),
        "98b 98b 98 8b xxxx\n"
    );
    for invalid in [
        source.replace("[1:n][3:0]", "[1:n][3:0][1:0]"),
        source.replace("[1:n][3:0]", "[1:n][99999:0]"),
    ] {
        assert!(
            run_digital_testbench(&[(std::path::PathBuf::from("bad.v"), invalid)], &options)
                .is_err()
        );
    }
}

#[test]
fn packed_row_indices_are_self_determined_and_never_wrap_into_other_rows() {
    let source = r#"
      module top;
        reg [3:0][3:0] word;
        reg [-2:1][3:0] reverse;
        reg [63:0] large_i;
        reg [127:0] huge_i;
        reg signed [3:0] negative;
        reg [1:0] three;
        reg [3:0] saved;
        integer calls;
        function [1:0] pick(input [1:0] row);
          begin calls=calls+1; pick=row; end
        endfunction
        initial begin
          word=16'hc852;
          reverse=16'h74ae;
          large_i=64'h4000000000000000;
          huge_i=128'h40000000000000000000000000000000;
          $display("%h %h",word[large_i],word[huge_i]);
          word[large_i]=0;
          word[huge_i]=1;
          calls=0;
          saved=word[pick(2)];
          negative=-1;
          three=3;
          $display("%h %h %h %h %0d",word,reverse[negative],word[three+2'd1],saved,calls);
        end
      endmodule
    "#;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        ..Default::default()
    };
    assert_eq!(
        stdout(&testbench(&[("index.v", source)], &options)),
        "x x\nc852 4 2 8 1\n"
    );
}

#[test]
fn observed_testbench_dump_and_real_format_options_are_per_run() {
    for (strict, file, explicit, name, real) in [
        (false, None, "", "dump.vcd", "1.25000"),
        (true, Some("foo.vcd"), "", "foo.vcd", "1.25"),
        (
            false,
            Some("foo.vcd"),
            "$dumpfile(\"explicit.vcd\");",
            "explicit.vcd",
            "1.25000",
        ),
    ] {
        let source = format!(
            r#"module tb;
            real r;
            reg clk;
            initial begin
              {explicit}
              $dumpvars(0,clk);
              clk=0; r=1.25;
              $display(r);
              $display("%.3f",r);
              #10 clk=1; #10 clk=0; #10 $finish;
            end
        endmodule"#
        );
        let result = run_digital_testbench_observed(
            &[("tb.v".into(), source)],
            &HdlTestbenchOptions::default(),
            TestbenchControl {
                default_dump_file: file,
                strict_real_format: strict,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stdout(&result), format!("{real}\n1.250\n"));
        assert_eq!(result.end_tick, 30);
        let mut dump = String::new();
        for record in &result.records {
            if let HdlStream::File { path, .. } = &record.stream {
                assert_eq!(path, name);
                dump.push_str(&record.text);
            }
        }
        assert!(
            dump.contains("#10\n1!") && dump.contains("#20\n0!"),
            "{dump}"
        );
    }
}

#[test]
fn observed_testbench_streams_sources_and_floor_aligned_time() {
    let source = "\x60timescale 1ns/1ns\nmodule tb; reg k = 0; always #1 k = ~k;\ninitial #1 $display(\"%0d\", \x60N); endmodule\n";
    let sink = crate::config::HdlOutputCollector::new();
    let report = run_digital_testbench_observed(
        &[("tb.v".into(), source.into())],
        &HdlTestbenchOptions::default(),
        TestbenchControl {
            output: Some(&sink),
            defines: &[("N".into(), Some("42".into()))],
            end_tick: Some(&|precision| {
                TimeResolution::new(precision)?.seconds_to_floor_ticks(2.9e-9)
            }),
            capture_vcd: true,
            ..TestbenchControl::default()
        },
    )
    .unwrap();
    assert!(report.records.is_empty());
    assert_eq!(report.end, HdlTestbenchEnd::TickCeiling);
    assert_eq!(report.end_tick, 2);
    let records = sink.take();
    assert!(
        records
            .iter()
            .any(|r| r.text == "42\n" && r.origin.file == "tb.v" && r.origin.line == 3)
    );
    let vcd: String = records
        .iter()
        .filter(|r| matches!(r.stream, crate::config::HdlStream::File { handle: 0, .. }))
        .map(|r| r.text.as_str())
        .collect();
    assert!(
        vcd.contains("$scope module tb")
            && vcd.contains("#1\n1!")
            && vcd.contains("#2\n0!")
            && !vcd.contains("#3\n"),
        "{vcd}"
    );
}

#[test]
fn observed_testbench_polls_a_running_clock_and_refuses_competing_dumps() {
    let source = "module tb; reg k = 0; always #1 k = ~k; endmodule\n";
    let polls = std::sync::atomic::AtomicU32::new(0);
    let cancelled = || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 8;
    let err = run_digital_testbench_observed(
        &[("tb.v".into(), source.into())],
        &HdlTestbenchOptions {
            tick_ceiling: Some(90),
            ..Default::default()
        },
        TestbenchControl {
            cancelled: Some(&cancelled),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, DigitalRunError::Scheduler(SchedulerError::Aborted)),
        "{err}"
    );
    let err = run_digital_testbench_observed(
        &[(
            "tb.v".into(),
            source.replace("always", "initial $dumpvars; always"),
        )],
        &HdlTestbenchOptions::default(),
        TestbenchControl {
            capture_vcd: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("$dump"), "{err}");
}
