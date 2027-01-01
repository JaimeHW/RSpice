//! What a design sees at time zero.
//!
//! IEEE 1364-2005 leaves the time-zero start order open (section 11.4). The
//! expected text is what Icarus Verilog 13.0 printed for the same sources
//! (`iverilog`, `vvp`), whose order the ivtest gold files record. Each case
//! runs under both start orders: the result must not depend on either.

use super::*;

fn source_order(source: &str) -> String {
    stdout(&testbench(
        &[("tb.v", source)],
        &HdlTestbenchOptions::default(),
    ))
}

#[test]
fn sv_module_static_initializers_read_defaults_before_time_zero() {
    let printed = both_orders(
        r#"`begin_keywords "1800-2017"
        module tb;
          bit a;
          logic b=a;
          logic [2:0] uninitialized;
          logic [2:0] saved=uninitialized;
          bit [2:0] bits=uninitialized;
          int t=$time;
          logic updated;
          always_comb updated=~b;
          always @(b) $display("spurious event");
          initial begin
            a=1;
            uninitialized='1;
            $display("value=%b word=%b bits=%b t=%0d",b,saved,bits,t);
            #1 $display("comb=%b",updated);
          end
        endmodule
        `end_keywords
    "#,
    );
    assert_eq!(printed, "value=0 word=xxx bits=000 t=0\ncomb=1\n");
}

#[test]
fn sv_module_static_initializers_use_each_specialized_scope_and_array_layout() {
    let printed = both_orders(
        r#"`begin_keywords "1800-2017"
        package p; const int OFFSET=3; endpackage
        module leaf #(parameter BASE=1)(output int result);
          bit [7:0] start;
          int items [2:1]='{BASE+start,p::OFFSET-start};
          int copied [0:1]=items;
          function automatic int combine(input int delta);
            return (copied[0]*10)+copied[1]+delta;
          endfunction
          int computed=combine(start);
          initial begin start=7; result=computed; end
        endmodule
        module tb;
          wire signed [31:0] a,b;
          leaf #(.BASE(1)) l(a);
          leaf #(.BASE(5)) r(b);
          initial #1 $display("%0d %0d",a,b);
        endmodule
        `end_keywords
    "#,
    );
    assert_eq!(printed, "13 53\n");
}

#[test]
fn constant_waits_and_empty_event_lists_warn_only_in_compatibility_mode() {
    use crate::config::{HdlOutputCollector, HdlPoint, HdlSeverity};
    let source = r#"module t;
  reg a, b;
  always @* a=0;
  initial begin
    #1;
    @*;
  end
  initial wait (0) $display("FAIL");
  initial wait (1) $display("one");
  initial wait (1'bx) $display("FAIL");
  initial wait (2-2) $display("FAIL");
  initial wait (b) $display("two");
  initial begin #2 b=1; #3 $display("a=%b", a); end
endmodule"#;
    for icarus_extensions in [false, true] {
        let options = HdlTestbenchOptions {
            verilog_mode: true,
            icarus_extensions,
            ..Default::default()
        };
        let sink = HdlOutputCollector::new();
        compile_digital_testbench(
            &[("wait.v".into(), source.into())],
            &options,
            TestbenchControl {
                output: Some(&sink),
                ..Default::default()
            },
        )
        .unwrap();
        let messages = sink.take();
        let expected = if icarus_extensions {
            vec![3, 6, 8, 10, 11]
        } else {
            vec![]
        };
        assert_eq!(
            messages.iter().map(|m| m.origin.line).collect::<Vec<_>>(),
            expected
        );
        for msg in &messages {
            assert_eq!(msg.origin.file, "wait.v");
            assert_eq!(msg.point, HdlPoint::Initialization);
            assert!(matches!(
                msg.stream,
                HdlStream::Diagnostic {
                    severity: HdlSeverity::Warning
                }
            ));
            assert!(msg.text.contains(if msg.origin.line <= 6 {
                "no sensitivities"
            } else {
                "constant false"
            }));
        }
        let report = testbench(&[("wait.v", source)], &options);
        assert_eq!(stdout(&report), "one\ntwo\na=x\n");
        assert_eq!(&report.records[..messages.len()], messages.as_slice());
    }
}

#[test]
fn insensitive_latches_warn_at_elaboration_and_execute_at_time_zero() {
    use crate::config::{HdlOutputCollector, HdlPoint, HdlSeverity};
    let source = r#"module tb;
  logic constant_latch, held;
  bit enable, data;
  always_latch constant_latch=0;
  always_latch if (enable) held=data;
  initial begin
    #1 $display("%b %b",constant_latch,held);
    enable=1;
    data=1;
    #1 $display("%b %b",constant_latch,held);
  end
endmodule"#;
    let options = HdlTestbenchOptions::default();
    let sink = HdlOutputCollector::new();
    compile_digital_testbench(
        &[("latch.sv".into(), source.into())],
        &options,
        TestbenchControl {
            output: Some(&sink),
            ..Default::default()
        },
    )
    .unwrap();
    let messages = sink.take();
    assert_eq!(messages.len(), 1);
    let warning = &messages[0];
    assert!(matches!(warning.point, HdlPoint::Initialization));
    assert!(matches!(
        warning.stream,
        HdlStream::Diagnostic {
            severity: HdlSeverity::Warning
        }
    ));
    assert_eq!(warning.origin.file, "latch.sv");
    assert_eq!(warning.origin.line, 4);
    assert!(warning.text.contains("always_latch has no sensitivity"));
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("latch.sv", source)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(report.warnings, 1);
        assert_eq!(diagnostics(&report).collect::<Vec<_>>(), [warning]);
        assert_eq!(stdout(&report), "0 x\n0 1\n");
    }
}

#[test]
fn compile_only_reports_each_elaboration_task_without_starting_the_scheduler() {
    use crate::config::{HdlOutputCollector, HdlPoint};
    let sink = HdlOutputCollector::new();
    let sources = [(
        "checks.sv".into(),
        r#"module a;
          $info("check %m");
          initial $fatal(1, "not during compilation");
        endmodule
        module b;
          $warning("check %m");
        endmodule"#
            .to_owned(),
    )];
    compile_digital_testbench(
        &sources,
        &HdlTestbenchOptions::default(),
        TestbenchControl {
            output: Some(&sink),
            ..Default::default()
        },
    )
    .unwrap();
    let mut messages = sink.take();
    messages.sort_by_key(|message| message.origin.line);
    assert_eq!(messages.len(), 2);
    for (message, (line, text)) in messages.iter().zip([(2, "check a"), (6, "check b")]) {
        assert_eq!(message.text, text);
        assert_eq!(message.origin.line, line);
        assert!(matches!(message.point, HdlPoint::Initialization));
    }
}

#[test]
fn sv_elaboration_reports_precede_procedures_even_after_linking_roots() {
    use crate::config::{HdlPoint, HdlSeverity, HdlStream};
    let source = r#"module leaf #(parameter int DEPTH=0);
        function automatic int twice(input int n);
          $display("never executed"); return n*2;
        endfunction
        if (DEPTH>0) begin : enabled
          $info("%m size %0d", twice(DEPTH));
          $warning("bits %0h",DEPTH);
        end else $error("inactive");
      endmodule
      module root;
        leaf #(.DEPTH(3)) child();
        initial begin $display("done"); #1 $error("procedural"); end
      endmodule : root
      module other;
        $info("extra");
      endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("checks.sv", source)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "done\n");
        assert_eq!((report.warnings, report.errors, report.fatals), (1, 1, 0));
        let mut messages: Vec<_> = report
            .records
            .iter()
            .filter_map(|record| match record.stream {
                HdlStream::Diagnostic { severity } => Some((
                    severity,
                    record.text.as_str(),
                    record.origin.scope.as_str(),
                    record.origin.line,
                    matches!(record.point, HdlPoint::Initialization),
                )),
                _ => None,
            })
            .collect();
        // Independent roots may be visited in either order.
        assert_eq!(messages.len(), 4);
        messages[..3].sort_by_key(|entry| entry.3);
        assert_eq!(
            messages,
            [
                (
                    HdlSeverity::Info,
                    "root.child.enabled size 6",
                    "root.child.enabled",
                    6,
                    true
                ),
                (
                    HdlSeverity::Warning,
                    "bits 3",
                    "root.child.enabled",
                    7,
                    true
                ),
                (HdlSeverity::Info, "extra", "other", 15, true),
                (HdlSeverity::Error, "procedural", "root", 12, false)
            ]
        );
        assert!(
            report.records[0..3]
                .iter()
                .all(|record| matches!(record.point, HdlPoint::Initialization))
        );
    }
}

#[test]
fn an_initial_block_reads_nets_the_continuous_assignments_already_drive() {
    // Icarus: `b = [zzzz 0000] a=0101 e=0011 f=0111 g=0110`.
    let printed = both_orders(
        "module test;
           wire [3:0] z = 4'd0;
           wire signed [3:0] b[1:0];
           assign b[0] = $signed(z);
           wire [3:0] a = 4'd5;
           wire [3:0] e;
           assign e = 4'd3;
           reg [3:0] r = 4'd7;
           wire [3:0] f = r;
           wire [3:0] g = a + 1;
           initial $display(\"b = [%b %b] a=%b e=%b f=%b g=%b\", b[1], b[0], a, e, f, g);
         endmodule\n",
    );
    assert_eq!(printed, "b = [zzzz 0000] a=0101 e=0011 f=0111 g=0110\n");
}

#[test]
fn an_always_block_waiting_at_time_zero_sees_the_first_driven_values() {
    // Icarus: `0101 0110 0111 0101`. Every `always` reaches its event control
    // before the continuous assignments first drive, constant port
    // connections included, so each computes from them.
    let printed = both_orders(
        "module leaf(input [3:0] a, output reg [3:0] s);
           always @(*) s = a;
         endmodule
         module top;
           wire [3:0] c = 4'd5;
           wire [3:0] d;
           assign d = 4'd6;
           reg [3:0] s, s2;
           wire [3:0] s3, s4;
           always @* s = c;
           always @(d) s2 = d;
           leaf l1(4'd7, s3);
           leaf l2(c, s4);
           initial #1 $display(\"%b %b %b %b\", s, s2, s3, s4);
         endmodule\n",
    );
    assert_eq!(printed, "0101 0110 0111 0101\n");
}

#[test]
fn only_a_level_sensitive_always_is_waiting_when_time_zero_writes_land() {
    // Icarus: `c=0 l=1 m=0 s=1 w=0`. A combinational `always` is parked
    // before the `initial` block writes; an edge-triggered one starts after
    // the `initial` declared before it, so its time-zero edge is gone; and a
    // net an unknown variable drives starts unknown, so its first `x` is no
    // change. The reverse order starts the edge-triggered processes ahead of
    // the `initial` block, so only the source order is pinned.
    let printed = source_order(
        "module top;
           reg c, l, m, u;
           integer nc = 0, nl = 0, nm = 0, ns = 0, nw = 0;
           wire w = u;
           initial begin c = 1; l = 1; m = 1; end
           always @(posedge c) nc = nc + 1;
           always @(l) nl = nl + 1;
           always @(posedge m or l) nm = nm + 1;
           always @* ns = ns + m;
           always @(w) nw = nw + 1;
           initial #1 $display(\"c=%0d l=%0d m=%0d s=%0d w=%0d\", nc, nl, nm, ns, nw);
         endmodule\n",
    );
    assert_eq!(printed, "c=0 l=1 m=0 s=1 w=0\n");
}

#[test]
fn a_net_only_a_constant_z_drives_stays_z_and_wakes_nothing() {
    // Icarus: `v=z w=x u=0 k=x m=xzzz nv=0 nw=0 nu=1 nk=0 nm=1`. A driven net
    // starts unknown, so a first `x` is no change; `assign v = 1'bz` drives
    // nothing (Icarus elaborates it away), so `v` stays `z` and its
    // `always` does not wake either. A first value that differs from `x`
    // anywhere, `0` or `xzzz`, wakes its `always`.
    let printed = both_orders(
        "module top;
           wire v, u, k;
           wire [3:0] m;
           reg r;
           wire w = r;
           integer nv = 0, nw = 0, nu = 0, nk = 0, nm = 0;
           assign v = 1'bz;
           assign u = 1'b0;
           assign k = 1'bx;
           assign m = 4'bxzzz;
           always @(v) nv = nv + 1;
           always @(w) nw = nw + 1;
           always @(u) nu = nu + 1;
           always @(k) nk = nk + 1;
           always @(m) nm = nm + 1;
           initial #1 $display(\"v=%b w=%b u=%b k=%b m=%b nv=%0d nw=%0d nu=%0d nk=%0d nm=%0d\",
                               v, w, u, k, m, nv, nw, nu, nk, nm);
         endmodule\n",
    );
    assert_eq!(printed, "v=z w=x u=0 k=x m=xzzz nv=0 nw=0 nu=1 nk=0 nm=1\n");
}

/// An instance's children start before its own processes, children in
/// declaration order and top-level modules by name, as Icarus elaborates
/// them (ivtest pr596): a child's edge-triggered `always` is already waiting
/// when its parent's `initial` raises the edge. The reverse order starts the
/// other way round, so this case runs in source order only.
#[test]
fn children_start_before_their_parent_and_see_its_first_edge() {
    let printed = source_order(
        "module leaf;
  initial $display(\"leaf %m a\");
  initial $display(\"leaf %m b\");
endmodule
module mid;
  initial $display(\"mid %m a\");
  leaf l1();
  always @(negedge top.rst) $display(\"%m saw reset fall\");
  leaf l2();
endmodule
module top;
  reg rst;
  initial begin $display(\"top a\"); rst = 0; end
  mid m1();
  initial $display(\"top b\");
endmodule
module other; initial $display(\"other a\"); leaf x(); endmodule
",
    );
    assert_eq!(
        printed,
        "leaf other.x a\nleaf other.x b\nother a\n\
         leaf top.m1.l1 a\nleaf top.m1.l1 b\nleaf top.m1.l2 a\nleaf top.m1.l2 b\n\
         mid top.m1 a\ntop a\ntop b\ntop.m1 saw reset fall\n"
    );
}

#[test]
fn sv_package_startup_and_storage_are_shared_by_imports_and_specializations() {
    let printed = both_orders(
        r#"`begin_keywords "1800-2017"
package shared_state;
  int calls;
  bit seed;
  logic [3:0] unknown;
  real voltage = 2.5;
  function automatic int startup();
    calls=calls+1;
    return 12+seed;
  endfunction
  int value=startup();
  logic [3:0] copied=unknown;
  logic [3:0] words[3:2];
endpackage
package unrelated;
  int value=99;
endpackage
module leaf #(parameter int INC=0)(output int seen);
  import shared_state::*;
  int local_copy=value;
  initial begin
    seen=local_copy;
    if(INC!=0) begin
      #1 value=value+INC;
      words[3]=4'hd;
      voltage=voltage+0.25;
    end
  end
endmodule
module tb;
  import shared_state::value;
  wire signed [31:0] left,right;
  leaf #(.INC(3)) a(left);
  leaf b(right);
  initial begin
    #2 $display("calls=%0d seen=%0d,%0d now=%0d/%0d other=%0d words=%h/%b voltage=%0.2f",shared_state::calls,left,right,value,shared_state::value,unrelated::value,shared_state::words[3],shared_state::copied,shared_state::voltage);
  end
endmodule
`end_keywords"#,
    );
    assert_eq!(
        printed,
        "calls=1 seen=12,12 now=15/15 other=99 words=d/xxxx voltage=2.75\n"
    );
}

#[test]
fn sv_package_startup_and_array_storage_are_shared_across_linked_roots() {
    let printed = both_orders(
        r#"`begin_keywords "1800-2017"
package ledger;
  int calls;
  function automatic int next();
    calls=calls+1;
    return 6;
  endfunction
  int saved=next();
  bit [7:0] bank[0:2];
endpackage
module writer;
  import ledger::*;
  initial begin
    #1 saved=33;
    bank[1]=8'h5b;
  end
endmodule
module reader;
  import ledger::bank;
  int early=ledger::saved;
  initial begin
    #2 $display("count=%0d early=%0d saved=%0d word=%h",ledger::calls,early,ledger::saved,bank[1]);
  end
endmodule
`end_keywords"#,
    );
    assert_eq!(printed, "count=1 early=6 saved=33 word=5b\n");
}

#[test]
fn unread_package_destination_keeps_its_initializer_effect_once() {
    let out = both_orders(
        r#"`begin_keywords "1800-2017"
        package p;
            int calls;
            function automatic int init();
                calls=calls+1;
                return 7;
            endfunction
            int unused=init();
        endpackage
        module reader; initial #1 $display("calls=%0d",p::calls); endmodule
        module other; initial #2 $display("other=%0d",p::calls); endmodule
        `end_keywords"#,
    );
    assert_eq!(out, "calls=1\nother=1\n");
}
