//! IEEE 1800-2017 14.4, 14.13 and 14.14.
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
        "clocking cb @(posedge c); input bus; endclocking",
        "clocking cb @(posedge c); input d; endclocking : bad",
    ] {
        let src = format!("module top; logic c,d; logic [2:0] bus;\n{body}\nendmodule");
        assert!(
            run_digital_testbench(&[("bad.sv".into(), src)], &Default::default()).is_err(),
            "{body}"
        );
    }
}
