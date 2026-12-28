//! IEEE 1800-2017 23.11. A bound module uses the target occurrence's scope.
use super::*;

#[test]
fn selected_checkers_inherit_each_specialization_without_leaking_to_siblings() {
    let src = r#"`timescale 1ns/1ns
module check_word #(parameter W=1, parameter EXPECT=0)
    (input logic clk, input logic [W-1:0] data);
    wire ok;
    assign ok = data == EXPECT;
    verify_word: assert property (@(posedge clk) ok);
endmodule
module lane #(parameter WIDTH=2, parameter VALUE=3)
    (input logic clk, input logic [WIDTH-1:0] d);
    wire [WIDTH-1:0] payload;
    assign payload = d;
endmodule
module top;
    logic clk;
    logic [1:0] a;
    logic [4:0] b;
    lane first(clk,a);
    lane #(.WIDTH(5), .VALUE(21)) second(clk,b);
    lane other(clk,2'b00);
    initial begin
        clk=0; a=3; b=21;
        #1 clk=1;
        #1 clk=0; a=1;
        #1 clk=1;
        #1 clk=0; a=3; b=5;
        #1 clk=1;
        #1 $finish;
    end
endmodule
bind lane: top.first, top.second check_word #(.W(WIDTH), .EXPECT(VALUE)) audit(.clk, .data(payload));"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let r = testbench(
            &[("bound.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(r.errors, 2, "{r:?}");
        let events = diagnostics(&r)
            .map(|f| {
                assert!(f.origin.file.ends_with("bound.sv"));
                assert!(f.text.contains("verify_word failed"));
                (f.tick, f.origin.scope.as_str(), f.origin.line)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            events,
            [(3, "top.first.audit", 6), (5, "top.second.audit", 6)]
        );
    }
}

#[test]
fn selecting_a_hierarchy_keeps_checker_definitions_without_direct_instances() {
    let src = r#"`timescale 1ns/1ps
module check_grant(input logic clk,ack);
    seen: assert property (@(posedge clk) ack);
endmodule
module lane(input logic clk,ack);
endmodule
module top;
    bit clk;
    logic expected;
    lane u(clk, expected);
    wire copy = u.ack;
    initial begin
        expected=0;
        #1 clk=1;
        #1 $display("%b",copy);
        #1 $finish;
    end
endmodule
bind lane check_grant monitor(.clk, .ack);"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let r = testbench(
            &[("bound.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&r), "0\n");
        assert_eq!(r.errors, 1, "{r:?}");
        let note = diagnostics(&r).next().unwrap();
        assert_eq!(
            (note.tick, note.origin.scope.as_str(), note.origin.line),
            (1000, "top.u.monitor", 3)
        );
    }
}

#[test]
fn type_and_instance_directives_share_the_target_scope_but_do_not_create_roots() {
    let src = r#"`timescale 1ns/1ns
module sense(input logic clk, enabled);
  active: assert property (@(negedge clk) enabled);
endmodule
module dut(input logic clk, enabled);
endmodule
module top;
  logic clk, x;
  dut a(clk,x);
  dut b(clk,x);
  bind a sense selected(.*);
  initial begin
    clk=1; x=0;
    #1 clk=0;
    #1 $finish;
  end
endmodule
bind dut sense every(.*);"#;
    for top_module in [None, Some("top".to_string())] {
        let r = testbench(
            &[("top.sv", src)],
            &HdlTestbenchOptions {
                top_module,
                ..Default::default()
            },
        );
        assert_eq!(r.errors, 3, "{r:?}");
        let mut scopes = diagnostics(&r)
            .map(|f| f.origin.scope.as_str())
            .collect::<Vec<_>>();
        scopes.sort_unstable();
        assert_eq!(scopes, ["top.a.every", "top.a.selected", "top.b.every"]);
    }
}

#[test]
fn generated_siblings_do_not_shift_the_reporting_scope_of_a_bound_checker() {
    let src = r#"`timescale 1ns/1ns
module probe(input logic clk, good);
    captured: assert property (@(posedge clk) good);
endmodule
module leaf(input logic clk, good); endmodule
module top;
    logic clk, good;
    for (genvar i=0;i<3;i++) begin : bank
        leaf u(clk,good);
    end
    initial begin
        clk=0; good=0;
        #1 clk=1;
        #1 $finish;
    end
endmodule
bind top.bank[1].u probe check_it(.*);"#;
    let report = testbench(&[("bank.sv", src)], &Default::default());
    let hits = diagnostics(&report)
        .map(|row| (row.tick, row.origin.scope.as_str(), row.origin.line))
        .collect::<Vec<_>>();
    assert_eq!(hits, [(1, "top.bank[1].u.check_it", 3)]);
}

#[test]
fn invalid_targets_collisions_and_active_checkers_are_refused_at_the_directive() {
    let base = r#"module watch(input logic clk, enabled);
    prop: assert property (@(posedge clk) enabled);
endmodule
module bad(input logic clk, output logic enabled);
    prop: assert property (@(posedge clk) enabled);
endmodule
module dut(input logic clk, enabled);
    wire occupied;
endmodule
module wrong(input logic clk, enabled); endmodule
module top;
    logic clk, enabled;
    dut left(clk, enabled);
    wrong right(clk, enabled);
    initial begin clk=0; enabled=1; #1 clk=1; end
endmodule"#;
    for (directive, reason) in [
        ("bind top.absent watch w(.*);", "not found"),
        ("bind dut: top.right watch w(.*);", "expected `dut`"),
        ("bind top.left watch occupied(.*);", "duplicate name"),
        (
            "bind dut: top.left, top.left watch w(.*);",
            "duplicate name",
        ),
        ("bind top.left bad w(.*);", "digital inputs only"),
        ("bind top.left watch w(.clk);", "every checker input"),
        ("bind top.left missing w(.*);", "assertion module"),
        (
            "bind top.left watch w(.*); bind top.left.w watch nested(.*);",
            "below bound instance",
        ),
        (
            "bind top.left watch w(.*); bind watch watch nested(.*);",
            "below bound instance",
        ),
    ] {
        let report = run_digital_testbench(
            &[("invalid.sv".into(), format!("{base}\n{directive}"))],
            &HdlTestbenchOptions {
                top_module: Some("top".to_string()),
                ..Default::default()
            },
        );
        let error = report.unwrap_err().to_string();
        assert!(
            error.contains("invalid.sv:17") && error.contains(reason),
            "{directive}: {error}"
        );
    }
}
