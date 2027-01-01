//! IEEE 1800-2017 14.4, 14.13, 14.14 and 14.16.
use super::*;

fn sample(source: &str, expected: &str) {
    let src = format!("`timescale 1ns/1ns\n{source}");
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let r = testbench(
            &[("sample.sv", &src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!((r.errors, r.warnings), (0, 0), "{r:?}");
        assert_eq!(stdout(&r), expected, "{r:?}");
    }
}

#[test]
fn input_skews_separate_preponed_values_from_blocking_and_nba_updates() {
    sample(
        r#"module top;
    logic clk, data;
    clocking cb @(posedge clk);
        default input #1step;
        input prior = data;
        input #0 current = data;
    endclocking : cb
    always @(cb) $display("%b %b",cb.prior,cb.current);
    initial begin
        clk=0; data=0;
        #1 clk=1; data<=1;
        #1 clk=0;
        #1 clk=1; data=0;
        #1 clk=0;
        #1 clk=1; data=1'bz;
        #1 clk=0;
        #1 clk=1;
        #1 $finish;
    end
endmodule"#,
        "0 1\n1 0\n0 z\nz z\n",
    );
}

#[test]
fn reactive_writes_do_not_resample_zero_skew_inputs() {
    sample(
        r#"module top;
    logic clk, d;
    clocking cb @(negedge clk);
        input d;
        input #0 current = d;
    endclocking
    fix_value: assert property (@(negedge clk) d) else d=1'b1;
    always @(cb) $strobe("%b %b %b",cb.d,cb.current,d);
    initial begin
        d=0;clk=1;
        #1 clk=0;
        #1 clk=1;
        #1 clk=0;
        #1 $finish;
    end
endmodule"#,
        "0 0 1\n1 1 1\n",
    );
}

#[test]
fn sampled_inputs_survive_hierarchical_linkage_and_per_signal_overrides() {
    sample(
        r#"module tap(input logic clk,a,b);
    clocking sample_data @(posedge clk);
        default input #0;
        input #1step old_a = a;
        input a,b;
    endclocking
    always @(sample_data) $display("%m %b %b %b",sample_data.old_a,sample_data.a,sample_data.b);
endmodule
module top;
    logic x,y,r,s;
    tap first(x,r,s);
    tap second(y,s,r);
    initial begin
        x=0; y=0; r=0; s=1;
        #1 x=1; r<=1;
        #1 y=1; s<=0;
        #1 $finish;
    end
endmodule"#,
        "top.first 0 1 1\ntop.second 1 0 1\n",
    );
}

#[test]
fn consecutive_event_waits_wake_only_after_the_sample_is_published() {
    sample(
        r#"module top;
    logic clk,d;
    clocking cb @(posedge clk); input d; endclocking
    initial begin
        clk=0; d=0;
        #1 clk=1;
        #1 clk=0; d=1;
        #1 clk=1;
        #1 $finish;
    end
    initial begin
        @(cb) $display("%b",cb.d);
        @(cb) $display("%b",cb.d);
    end
endmodule"#,
        "0\n1\n",
    );
}

#[test]
fn an_edge_at_time_zero_uses_declared_defaults_for_the_prior_sample() {
    sample(
        r#"module top;
    bit clk;
    bit a;
    logic b=1;
    logic c;
    clocking cb @(posedge clk);
        input a,b,c;
        input #0 late = c;
    endclocking
    always @(cb) $display("%b %b %b %b",cb.a,cb.b,cb.c,cb.late);
    initial begin
        a=1;b=0;c=1;clk=1;
        #1 clk=0;
        #1 clk=1;
        #1 $finish;
    end
endmodule"#,
        "0 1 x 1\n1 0 1 1\n",
    );
}

#[test]
fn one_edge_publishes_whole_samples_to_both_clocking_blocks() {
    sample(
        r#"module top;
    bit clk;
    logic x,y;
    clocking a @(posedge clk);
        input x;
        input #0 y;
    endclocking
    clocking b @(posedge clk);
        input y;
        input #0 x;
    endclocking
    always @(a) $display("%b %b %b %b",a.x,a.y,b.x,b.y);
    initial begin
        x=1;y=0;
        #1 clk=1; x<=0; y<=1;
        #1 clk=0;
        #1 clk=1; x<=1; y<=0;
        #1 $finish;
    end
endmodule"#,
        "1 1 0 0\n0 0 1 1\n",
    );
}

#[test]
fn a_clockvar_value_change_wait_ignores_unchanged_samples() {
    sample(
        r#"module top;
    bit clk;
    logic d;
    clocking cb @(posedge clk); input #0 d; endclocking
    always @(cb.d) $display("%b",cb.d);
    initial begin
        d=1;
        repeat(4) begin
           #1 clk=1;
           #1 clk=0;d=1;
           #1 clk=1;d<=0;
           #1 clk=0;d=0;
        end
        #1 $finish;
    end
endmodule"#,
        "1\n0\n",
    );
}

#[test]
fn ascending_signed_clockvars_preserve_indices_and_state_domains() {
    sample(
        r#"module top;
    bit clk;
    logic signed [0:3] data;
    bit [3:0] flags;
    clocking cb @(posedge clk);
        input data, flags;
        input #0 now=data, live=flags;
    endclocking
    always @(cb) $display("%b %b %b %b %b %b", cb.data,cb.data[0:1],cb.data < 0,cb.now,cb.flags,cb.live);
    initial begin
        data=4'b1001; flags=1;
        #1 clk=1; data<=4'b00xz; flags<=4'b1x1z;
        #1 clk=0;
        #1 clk=1; data=4'b1100; data<=4'b0011; flags=0;
        #1 $finish;
    end
endmodule"#,
        "1001 10 1 00xz 0001 1010\n00xz 00 x 0011 1010 0000\n",
    );
}

#[test]
fn clockvars_inherit_each_specialization_across_word_boundaries() {
    sample(
        r#"module watch #(parameter W=4) (input bit clk,input logic [W-1:0] payload);
    clocking cb @(posedge clk);
        input payload;
        input #0 now=payload;
    endclocking
    always @(cb) $display("%m %0d %b %b",$bits(cb.payload),cb.payload,cb.now);
endmodule
module top;
    bit a,b;
    logic [3:0] x;
    logic [68:0] y;
    watch small_watch(a,x);
    watch #(.W(69)) big_watch(b,y);
    initial begin
        x=4'b1x0z;
        y={4'b01xz,65'd1};
        #1 a=1; x<=3;
        #1 b=1; y<={69{1'b1}};
        #1 $finish;
    end
endmodule"#,
        &format!(
            "top.small_watch 4 1x0z 0011\ntop.big_watch 69 01xz{}1 {}\n",
            "0".repeat(64),
            "1".repeat(69)
        ),
    );
}

#[test]
fn vector_sampling_starts_from_declared_defaults() {
    sample(
        r#"module top;
    bit clk;
    logic [4:0] a=5'b10z01;
    bit [3:0] b;
    logic [3:0] c;
    clocking cb @(posedge clk);
        input a,b,c;
        input #0 post=c;
    endclocking
    always @(cb) $display("%b %b %b %b",cb.a,cb.b,cb.c,cb.post);
    initial begin
        a=0;b=1;c=5;clk=1;
        #1 clk=0;
        #1 clk=1;
        #1 $finish;
    end
endmodule"#,
        "10z01 0000 xxxx 0101\n00000 0001 0101 0101\n",
    );
}

#[test]
fn packed_rows_preserve_each_axis_and_ascending_column_order() {
    sample(
        r#"module top;
    bit clk;
    logic [1:0][0:3] bus;
    clocking cb @(posedge clk); input old_bus = bus; input #0 bus; endclocking
    always @(cb) $display("%0d %0d %0d %0d %b %b %b %b",
        $bits(cb.bus),$dimensions(cb.bus),$left(cb.bus,2),$right(cb.bus,2),
        cb.old_bus[1],cb.bus[0],cb.old_bus[0][2],cb.bus[1][1]);
    initial begin
        bus=8'b1zx00101;
        #1 clk=1;bus<=8'b101001zx;
        #1 clk=0;
        #1 clk=1;bus<=8'b00110011;
        #1 $finish;
    end
endmodule"#,
        "8 2 0 3 1zx0 01zx 0 0\n8 2 0 3 1010 0011 z 0\n",
    );
}

#[test]
fn illegal_writes_and_unsupported_sampling_are_diagnosed() {
    for body in [
        r#"clocking cb @(posedge c); input d; endclocking initial begin logic cb; cb=1; $display("%b",cb.d); end"#,
        "clocking cb @(posedge c); input d; endclocking initial cb.d=1;",
        "clocking cb @(posedge c); input d; endclocking initial cb.d<=1;",
        "clocking cb @(posedge c); input d; endclocking initial -> cb;",
        "clocking cb @(posedge c); input d; endclocking assign cb.d=1;",
        "clocking cb @(posedge c); input d; endclocking initial force cb.d=1;",
        "clocking cb @(posedge c); input d; endclocking initial @(posedge cb);",
        r#"clocking cb @(posedge c); input d; endclocking initial $display("%b",cb.q);"#,
        "clocking cb @(posedge c); input d; endclocking clocking cb @(posedge d); input c; endclocking",
        "clocking cb @(posedge c); input d,d; endclocking",
        "clocking cb @(posedge c); input #1 d; endclocking",
        "clocking cb @(posedge c); input #1ns d; endclocking",
        "clocking cb @(c); input d; endclocking",
        "clocking cb @(posedge c); input missing; endclocking",
        "logic [2:0] mem[0:1]; clocking cb @(posedge c); input mem; endclocking",
        "real analog_data; clocking cb @(posedge c); input analog_data; endclocking",
        "logic [1:0] w; clocking cb @(posedge w); input d; endclocking",
        "logic [7:0] w; clocking cb @(posedge c); input w; endclocking initial cb.w[2]=1;",
        "logic [7:0] w; clocking cb @(posedge c); input w; endclocking always @(cb) cb.w[3:1]<=0;",
        "event sig; clocking cb @(posedge c); input sig; endclocking",
        "clocking cb @(posedge c); endclocking initial ##1;",
        "default clocking missing; initial ##2;",
        "default clocking @(posedge c); endclocking initial ##(1.5);",
        "logic q; clocking cb @(posedge c); output q; endclocking initial cb.q<=##(1.5) 1;",
        "default clocking cb; clocking cb @(posedge c); endclocking",
        "default clocking cb @(posedge c); endclocking default clocking cb;",
        "default clocking cb @(posedge c); endclocking initial d=##1 0;",
        "default clocking cb @(posedge c); endclocking initial d<=##1 0;",
        "clocking cb @(posedge c); input d; endclocking : bad",
    ] {
        let src = format!("module top; logic c,d;\n{body}\nendmodule");
        assert!(
            run_digital_testbench(&[("bad.sv".into(), src)], &Default::default()).is_err(),
            "{body}"
        );
    }
}

#[test]
fn off_edge_drives_capture_now_and_coalesce_at_the_next_clock() {
    sample(
        r#"module top;
    logic clk;
    logic [3:0] data, q;
    clocking cb @(posedge clk); output request=q; endclocking
    always @(q) $display("q %0d %h",$time,q);
    initial begin
        clk=0; data=4'ha;
        #1 cb.request <= data;
        #1 data=4'h5;
        #1 clk=1;
        #1 clk=0; cb.request <= 4'hb;
        #1 cb.request <= 4'hd;
        #1 clk=1; cb.request <= 4'hc; cb.request <= data;
        #1 $finish;
    end
endmodule"#,
        "q 3 a\nq 6 5\n",
    );
}

#[test]
fn clocked_drives_follow_both_input_skews_and_precede_strobe() {
    sample(
        r#"module top;
    logic clk, data, q;
    clocking cb @(posedge clk);
        default input #1step output #0;
        input old_d=data;
        input #0 current=data;
        output q;
    endclocking
    always @(cb) begin
        $display("edge %b %b %b", cb.old_d, cb.current, q);
        cb.q <= cb.current;
        $strobe("after %b", q);
    end
    initial begin
        clk=0; data=0;
        #1 clk=1; data<=1;
        #1 clk=0;
        #1 clk=1; data<=0;
        #1 $finish;
    end
endmodule"#,
        "edge 0 1 x\nafter 1\nedge 1 0 1\nafter 0\n",
    );
}

#[test]
fn negative_edges_schedule_independent_zero_and_positive_skews() {
    sample(
        r#"module top;
    logic clk, q, delayed;
    clocking cb @(negedge clk);
        default output #3;
        output delayed;
        output #0 q;
    endclocking
    always @(q) $display("now %0d %b",$time,q);
    always @(delayed) $display("later %0d %b",$time,delayed);
    initial begin
        clk=1;
        #1 cb.q <= 0; cb.delayed <= 0;
        #1 clk=0;
        #1 clk=1; cb.q <= 1; cb.delayed <= 1;
        #1 clk=0;
        #1 clk=1; cb.q <= 0; cb.delayed <= 0;
        #1 clk=0;
        #4 $finish;
    end
endmodule"#,
        "now 2 0\nnow 4 1\nlater 5 0\nnow 6 0\nlater 7 1\nlater 9 0\n",
    );
}

#[test]
fn an_output_change_can_drive_another_output_in_the_same_slot() {
    sample(
        r#"module top;
    logic clk, q, r;
    clocking cb @(posedge clk); output q,r; endclocking
    always @(cb) cb.q <= 1;
    always @(posedge q) begin $display("q %b %b",q,r); cb.r <= 0; end
    always @(r) $display("r %b %b",q,r);
    initial begin
        clk=0; #1 clk=1;
        #1 $finish;
    end
endmodule"#,
        "q 1 x\nr 1 0\n",
    );
}

#[test]
fn packed_drives_preserve_four_states_and_coerce_two_state_outputs() {
    sample(
        r#"module top;
    logic clk;
    logic [68:0] data;
    bit [3:0] two;
    clocking cb @(posedge clk);
        output data,two;
    endclocking
    initial begin
        clk=0;
        #1 cb.data <= {1'b1,64'bz,4'b10xz}; cb.two <= 4'b10xz;
        #1 clk=1;
        #1 $display("%b %b %b %b",data[68],data[50],data[3:0],two);
        $finish;
    end
endmodule"#,
        "1 z 10xz 1000\n",
    );
}

#[test]
fn specialized_output_delays_and_widths_are_instance_local() {
    sample(
        r#"module tap #(parameter W=4, N=2)(input logic clk);
    logic [W-1:0] q;
    clocking cb @(posedge clk);
        output #(N) q;
    endclocking
    always @(cb) cb.q <= '1;
    always @(q) $display("%m %0d %0d %b %b",$time,$bits(q),q[W-1],q[0]);
endmodule
module top;
    logic clk;
    tap narrow(clk);
    tap #(.W(69),.N(4)) wide(clk);
    initial begin
        clk=0;
        #1 clk=1;
        #6 $finish;
    end
endmodule"#,
        "top.narrow 3 4 1 1\ntop.wide 5 69 1 1\n",
    );
}

#[test]
fn an_older_drive_matures_while_a_new_one_is_scheduled() {
    sample(
        r#"module top;
    logic clk,q;
    clocking cb @(posedge clk);
        output #2 q;
    endclocking
    initial begin
        clk=0;
        #1 clk=1;
        cb.q<=1;
        #1 clk=0;
        #1 clk=1;
        cb.q<=0;
        #1 clk=0;
        #1 clk=1;
        #1 $finish;
    end
    always @(cb) $strobe("edge %0d %b",$time,q);
endmodule"#,
        "edge 1 x\nedge 3 1\nedge 5 0\n",
    );
}

#[test]
fn explicit_time_literals_set_the_output_skew() {
    sample(
        r#"module top;
    logic clk,q;
    clocking cb @(posedge clk);
        output #1ns q;
    endclocking
    initial begin
        clk=0; cb.q<=1;
        #1 clk=1;
        #2 $display("%b",q);
        $finish;
    end
endmodule"#,
        "1\n",
    );
}

#[test]
fn reject_non_drives_and_unsupported_output_forms() {
    for body in [
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial cb.q=1;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial cb.q <= #1 0;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial cb.q <= @(posedge c) 0;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial q <= ##1 0;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial force cb.q=1;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial q=cb.q;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial {cb.q}<=1;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial cb.q[1] <= 1;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking assign cb.q = 0;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial cb.q++;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking always_ff @(posedge c) q <= 0;",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial begin logic cb; cb.q <= 1; end",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial @(cb.q);",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking initial $display(\"%b\",cb.q);",
        "logic [1:0] q; clocking cb @(posedge c); output q; endclocking assign q=1;",
        "wire q; clocking cb @(posedge c); output q; endclocking",
        "clocking cb @(posedge c); output q; endclocking",
        "real q; clocking cb @(posedge c); output q; endclocking",
        "logic q; clocking cb @(posedge c); output q,also=q; endclocking",
        "logic q; clocking cb @(posedge c); output #1step q; endclocking",
        "logic q; clocking cb @(posedge c); output #(d) q; endclocking",
        "logic q; clocking cb @(posedge c); inout q; endclocking",
    ] {
        let src = format!("module top; logic c,d;\n{body}\nendmodule");
        let error = run_digital_testbench(&[("bad.sv".into(), src)], &Default::default())
            .unwrap_err()
            .to_string();
        assert!(!error.contains("Internal error"), "{body} {error}");
    }
}

#[test]
fn clocking_modports_share_the_specialized_samples_and_output_drives() {
    sample(
        r#"interface bus #(parameter W=4)(input wire clk);
    logic [W-1:0] d, q;
    clocking cb @(posedge clk);
        default input #1step output #0;
        input before_d=d;
        input #0 current=d;
        output result=q;
    endclocking
    modport agent(clocking cb);
endinterface
module driver(bus.agent b);
    always @(b.cb) b.cb.result <= b.cb.current;
endmodule
module top;
    logic clk;
    bus #(.W(8)) links[1:0](clk);
    for (genvar i=0; i<2; i=i+1) begin : lane
        if (i<2) begin : stage
            driver dut(links[i]);
        end
    end
    initial begin
        clk=0; links[0].d=8'h45; links[1].d=8'h1e;
        #3 clk=1; links[0].d<=8'ha2; links[1].d<=8'hb6;
        #1 clk=0;
        $display("%0d %h %h %h %h %h %h",
            $bits(links[0].cb.current), links[0].cb.before_d,links[1].cb.before_d,
            links[0].cb.current,links[1].cb.current,links[0].q,links[1].q);
        #2 clk=1; links[0].d<=8'hzz; links[1].d<=8'hx3;
        #1 $display("%h %h %h %h",links[0].cb.before_d,links[1].cb.before_d,links[0].q,links[1].q);
        $finish;
    end
endmodule"#,
        "8 45 1e a2 b6 a2 b6\na2 b6 zz x3\n",
    );
}

#[test]
fn zero_cycles_sync_to_an_observed_sample_and_positive_counts_are_captured_once() {
    for declaration in [
        "default clocking cb @(posedge clk); input #0 d; endclocking",
        "clocking cb @(posedge clk); input #0 d; endclocking default clocking cb;",
    ] {
        sample(
            &format!(
                r#"module top;
    logic clk,d; int n;
    {declaration}
    initial begin
        clk=0; d=0; n=2;
        #2 clk=1; d<=1;
        #1 clk=0; n=5;
        #2 clk=1; d<=0;
        #1 clk=0;
        #2 clk=1; d<=1;
        #1 clk=0;
        #2 clk=1; d<=0;
        #1 $finish;
    end
    initial begin
        #1; ##0;
        $display("%0d %b",$time,cb.d);
        ##0 $display("same %0d %b",$time,cb.d);
        ##(n) $display("later %0d %b",$time,cb.d);
        ##1 $display("last %0d %b",$time,cb.d);
    end
endmodule"#
            ),
            "2 1\nsame 2 1\nlater 8 1\nlast 11 0\n",
        );
    }
}

#[test]
fn default_clocking_can_be_unnamed_and_event_only() {
    sample(
        r#"module top;
    logic clk;
    initial begin
        clk=1; repeat (4) #1 clk=~clk;
        #1 $finish;
    end
    initial ##2 $display("%0d",$time);
    default clocking @(negedge clk); endclocking
endmodule"#,
        "3\n",
    );
}

#[test]
fn cycle_drives_capture_values_without_blocking_and_apply_output_skew_after_the_edge() {
    sample(
        r#"module top;
    logic clk;
    logic [7:0] q,d;
    clocking cb @(posedge clk); output #1 q; endclocking
    always @(q) $display("q %0d %h",$time,q);
    initial begin
        clk=0; d=8'ha4;
        #1 cb.q <= ##(1'b1) d; d=8'h5c;
        cb.q <= ##0 d;
        $display("sent %0d",$time);
        #1 clk=1;
        #2 clk=0;
        #1 clk=1;
        #2 clk=0;
        #1 clk=1;
        #2 $finish;
    end
    initial begin @(cb); cb.q <= ##2 8'h8e; end
endmodule"#,
        "sent 1\nq 3 5c\nq 6 a4\nq 9 8e\n",
    );
}

#[test]
fn a_cycle_drive_follows_its_own_modport_clock_and_sampled_count() {
    sample(
        r#"interface bus(input wire clk);
    logic [7:0] data;
    clocking cb @(posedge clk); output data; endclocking
    modport producer(clocking cb);
endinterface
module producer(bus.producer p);
    initial begin
        int count;
        logic [7:0] value;
        count=1; value=8'hac;
        #1 p.cb.data <= ##count value;
        count=8; value=8'h00;
        @(p.cb);
        p.cb.data <= ##0 8'h18;
    end
endmodule
module top;
    logic clk,other;
    default clocking @(negedge other); endclocking
    bus link(clk);
    producer u(link);
    initial begin
        clk=0; other=1;
        #3 clk=1;
        #1 $display("%h",link.data);
        #1 clk=0;
        #1 clk=1;
        #1 $display("%h",link.data);
        $finish;
    end
endmodule"#,
        "18\nac\n",
    );
}
