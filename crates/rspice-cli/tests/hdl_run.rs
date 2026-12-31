//! The digital-only CLI runs the same event host as a mixed circuit.
mod common;
#[path = "hdl_run/lists.rs"]
mod lists;
#[path = "hdl_run/mixed.rs"]
mod mixed;

use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fixtures(root: &Path, names: &[&str]) {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cli_release");
    for name in names {
        fs::copy(directory.join(name), root.join(name)).unwrap();
    }
}

fn invoke(dir: &Path, args: &[&str], expected: i32) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args(["--quiet", "--error-format", "json", "hdl", "run"])
        .args(args)
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(expected), "{args:?}: {output:?}");
    output
}

fn summary(dir: &Path, args: &[&str], expected: i32) -> Value {
    let mut full = args.to_vec();
    full.extend(["--summary", "-"]);
    let output = invoke(dir, &full, expected);
    let doc: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
    assert_eq!(doc["schema"], "rspice.hdl.summary");
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["accepted"], expected == 0);
    assert_eq!(doc["passed"], expected == 0);
    let records: Vec<Value> = std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert!(
        records.iter().all(|r| r["run_id"] == doc["run_id"]),
        "{records:?}"
    );
    if expected != 0 {
        assert_eq!(records.last().unwrap()["error"]["exit_code"], expected);
    }
    doc
}

#[test]
fn standalone_sources_select_keywords_per_root_without_changing_include_order() {
    let dir = common::test_dir("hdl named roots");
    let sv = "package p; localparam real K = 1.5; endpackage\n\
              module tb; import p::*; initial $display(\"K=%f\", K); endmodule";
    fs::write(dir.join("tb.sv"), sv).unwrap();
    fs::write(
        dir.join("classic.v"),
        "module classic; reg logic; initial logic = 1; endmodule",
    )
    .unwrap();
    fs::write(dir.join("named.f"), "classic.v\ntb.sv\n").unwrap();
    fs::write(
        dir.join("explicit.v"),
        format!("`begin_keywords \"1800-2017\"\n{sv}\n`end_keywords"),
    )
    .unwrap();
    for files in [
        &["tb.sv"][..],
        &["tb.sv", "classic.v"],
        &["-f", "named.f"],
        &["explicit.v"],
    ] {
        let run = invoke(
            &dir,
            &[&["--isolated", "--top", "tb"][..], files].concat(),
            0,
        );
        assert_eq!(String::from_utf8(run.stdout).unwrap().trim(), "K=1.500000");
    }
    fs::write(dir.join("plain.v"), sv).unwrap();
    invoke(&dir, &["--isolated", "--top", "tb", "plain.v"], 65);
    let forced = invoke(
        &dir,
        &["--isolated", "--systemverilog", "--top", "tb", "plain.v"],
        0,
    );
    assert_eq!(
        String::from_utf8(forced.stdout).unwrap().trim(),
        "K=1.500000"
    );

    // A .vh inherits the .sv root's language and -I wins over its parent.
    // The subsequent include uses the directory of the chosen header.
    for name in ["project", "lib", "lib/nested"] {
        fs::create_dir(dir.join(name)).unwrap();
    }
    fs::write(dir.join("project/top.SV"), "`include \"defs.vh\"").unwrap();
    fs::write(dir.join("project/defs.vh"), "bad").unwrap();
    fs::write(dir.join("lib/defs.vh"), "`include \"nested/body.vh\"").unwrap();
    fs::write(dir.join("lib/nested/body.vh"), "`include \"test.vh\"").unwrap();
    fs::write(dir.join("lib/test.vh"), "bad").unwrap();
    fs::write(dir.join("lib/nested/test.vh"), sv).unwrap();
    let run = invoke(
        &dir,
        &["--isolated", "--top", "tb", "-Ilib", "project/top.SV"],
        0,
    );
    assert_eq!(String::from_utf8(run.stdout).unwrap().trim(), "K=1.500000");
}

#[test]
fn clocked_assertion_summaries_report_the_failing_tick_and_owning_instance() {
    let dir = common::test_dir("hdl concurrent assertion");
    let src = r#"`timescale 1ns/100ps
module check_ack(input logic clk, req, ack);
  grant: assert property (@(posedge clk) req |=> ack) else $error("missing grant");
endmodule
module tb;
  logic clk, req, ack;
  check_ack receiver(clk,req,ack);
  initial begin
    clk=0; req=1; ack=0;
    #1 clk=1;
    #1 clk=0; req=0;
    #1 clk=1; ack<=1;
    #1 $finish;
  end
endmodule"#;
    let file = dir.join("checks.sv");
    let args = ["--top", "tb", "checks.sv"];
    fs::write(&file, src).unwrap();
    let fail = summary(&dir, &args, 3);
    let checks = fail["properties"].as_array().unwrap();
    assert_eq!(checks.len(), 1);
    let check = &checks[0];
    assert_eq!(check["kind"], "concurrent");
    assert_eq!(check["label"], "grant");
    assert_eq!(check["scope"], "tb.receiver");
    assert_eq!(check["edge"], "posedge");
    assert_eq!(check["file"], "checks.sv");
    assert_eq!(check["line"], 3);
    assert_eq!(check["samples"], 2);
    assert_eq!(check["vacuous"], 1);
    assert_eq!(check["attempts"], 1);
    assert_eq!(check["failed"], 1);
    assert_eq!(check["pending"], 0);
    let issues = fail["hdl_diagnostics"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{fail}");
    let issue = &issues[0];
    assert_eq!(issue["tick"], 30);
    assert!((issue["time"].as_f64().unwrap() - 3e-9).abs() < 1e-22);
    assert_eq!(issue["file"], "checks.sv");
    assert_eq!(issue["line"], 3);
    assert_eq!(issue["scope"], "tb.receiver");
    assert_eq!(issue["severity"], "error");
    let text = issue["text"].as_str().unwrap();
    for expected in [
        "grant failed at tick 30",
        "from tick 10",
        "ack=0",
        "missing grant",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(fail["hdl_output"]["diagnostics"]["errors"], 1);
    fs::write(
        &file,
        src.replace("#1 clk=0; req=0;", "#1 clk=0; req=0; ack=1;"),
    )
    .unwrap();
    let pass = summary(&dir, &args, 0);
    assert_eq!(pass["properties"][0]["passed"], 1);
    assert_eq!(pass["properties"][0]["failed"], 0);
    assert_eq!(pass["hdl_diagnostics"], serde_json::json!([]));
    fs::write(&file, src.replace("clk=1;", "clk=0;")).unwrap();
    let idle = summary(&dir, &args, 0);
    assert_eq!(idle["properties"][0]["samples"], 0);
    assert_eq!(idle["properties"][0]["attempts"], 0);
}

#[test]
fn immediate_assertion_severity_controls_exit_status_at_the_source_site() {
    let dir = common::test_dir("hdl immediate assertions");
    fs::write(
        dir.join("checks.sv"),
        "`timescale 1ns/1ns\nmodule tb;\ninitial begin\n#3 assert (1'bx);\nend endmodule",
    )
    .unwrap();
    let doc = summary(&dir, &["--top", "tb", "checks.sv"], 3);
    assert_eq!(doc["end_tick"], 3);
    assert_eq!(doc["hdl_diagnostics"][0]["file"], "checks.sv");
    assert_eq!(doc["hdl_diagnostics"][0]["line"], 4);
    assert_eq!(doc["properties"][0]["kind"], "immediate");
    assert_eq!(doc["properties"][0]["line"], 4);
    assert_eq!(doc["properties"][0]["attempts"], 1);
    assert_eq!(doc["properties"][0]["failed"], 1);
    assert_eq!(doc["hdl_output"]["diagnostics"]["errors"], 1);
    fs::write(
        dir.join("checks.sv"),
        "module tb; initial assume(0) else $warning(\"handled\"); endmodule",
    )
    .unwrap();
    let doc = summary(&dir, &["--top", "tb", "checks.sv"], 0);
    assert_eq!(doc["hdl_output"]["diagnostics"]["warnings"], 1);
    assert_eq!(doc["properties"][0]["kind"], "assume");
    assert_eq!(doc["properties"][0]["failed"], 1);
}

#[test]
fn standalone_diagnostics_keep_the_second_roots_own_lines() {
    let dir = common::test_dir("hdl named diagnostics");
    fs::write(dir.join("first.v"), "`define FAIL $error\n\n").unwrap();
    fs::write(dir.join("tb.sv"), "package p; localparam real K = 1.5; endpackage\nmodule tb;\ninitial `FAIL(\"message\");\nendmodule").unwrap();
    let doc = summary(&dir, &["--isolated", "--top", "tb", "first.v", "tb.sv"], 3);
    assert_eq!(doc["hdl_diagnostics"][0]["line"], 3, "{doc}");
    assert!(
        doc["hdl_diagnostics"][0].to_string().contains("tb.sv"),
        "{doc}"
    );
}

#[test]
fn sv_four_state_ports_variables_and_resolved_nets() {
    let dir = common::test_dir("SV four-state data");
    let sv = r#"module dff(input logic clk, input logic signed [0:3] d, output logic signed [3:0] q);
  always @(posedge clk) q <= d;
endmodule
module tb;
  logic clk;
  logic signed [0:3] d;
  wire logic signed [3:0] q;
  wire logic [3:0] resolved;
  logic signed [7:0] wide;
  dff dut(clk,d,q);
  assign resolved = q;
  assign resolved = 4'bz10z;
  initial begin
    $display("initial=%b", d);
    clk=0; d=4'b10xz;
    #1 clk=1;
    #1 $display("q=%b bus=%b", q, resolved);
    clk=0; d=4'b1011;
    #1 clk=1;
    #1 wide=q;
    $display("wide=%b", wide);
  end
endmodule"#;
    fs::write(dir.join("tb.sv"), sv).unwrap();
    let out = invoke(&dir, &["--isolated", "--top", "tb", "tb.sv"], 0);
    assert_eq!(
        String::from_utf8(out.stdout)
            .unwrap()
            .replace("\r\n", "\n")
            .trim(),
        "initial=xxxx\nq=10xz bus=1xxz\nwide=11111011"
    );
    for source in [
        "module tb(input logic a); initial a=0; endmodule",
        "module tb(output wire logic q); initial q=1; endmodule",
        "module tb; reg logic q; initial q=0; endmodule",
    ] {
        fs::write(dir.join("bad.sv"), source).unwrap();
        invoke(&dir, &["--isolated", "--top", "tb", "bad.sv"], 65);
    }
}

#[test]
fn sv_clocked_modports_keep_distinct_widths_through_a_generic_wrapper() {
    let dir = common::test_dir("SV clocked interfaces");
    let source = r#"interface channel #(parameter W=4)();
  logic [W-1:0] d, q;
  modport rx(input d, output q);
endinterface
module capture(channel.rx p, input logic clk);
  always_ff @(posedge clk) p.q <= p.d;
endmodule
module bridge(interface p, input logic clk);
  capture child(.p(p), .clk);
endmodule
module tb;
  logic clk;
  channel a();
  channel #(.W(65)) b();
  bridge left(a,clk), right(b,clk);
  initial begin
    clk=0; a.d=4'b10xz; b.d={1'bz,62'b0,2'bx1};
    #1 clk=1;
    #1 clk=0; a.d=4'b0101; b.d='1;
    $display("%b %b %b",a.q,b.q[64],b.q[1:0]);
    #1 clk=1;
    #1 $display("%b %b %b",a.q,b.q[64],b.q[1:0]);
  end
endmodule"#;
    fs::write(dir.join("tb.sv"), source).unwrap();
    let out = invoke(&dir, &["--isolated", "--top", "tb", "tb.sv"], 0);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["10xz z x1", "0101 1 11"]
    );
}

#[test]
fn sv_optional_for_clauses_work_in_constant_functions_and_after_suspension() {
    let dir = common::test_dir("SV for clauses");
    let source = r#"module tb;
  function integer count(input integer n);
    integer i;
    begin
      i = 0;
      for (; i < n; i = i + 1) ;
      count = i;
    end
  endfunction
  localparam integer N = count(4);
  integer i, sum;
  initial begin
    sum = 0;
    for (i = 0; i < N; ) begin
      #1 i = i + 1;
      sum = sum + i;
    end
    for (; i > 0; i = i - 1) #1 sum = sum + i;
    if (sum == 20 && count(5) == 5) $display("pass");
  end
endmodule"#;
    fs::write(dir.join("tb.sv"), source).unwrap();
    fs::write(dir.join("tb.v"), source).unwrap();
    let out = invoke(&dir, &["--isolated", "--top", "tb", "tb.sv"], 0);
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "pass");
    invoke(&dir, &["--isolated", "--top", "tb", "tb.v"], 65);

    let unbounded = r#"module tb;
  integer ticks;
  initial begin
    ticks = 0;
    for (;;) begin
      #1 ticks = ticks + 1;
      if (ticks == 3) begin
        $display("ticks=%0d", ticks);
        $finish;
      end
    end
  end
endmodule"#;
    fs::write(dir.join("loop.sv"), unbounded).unwrap();
    let out = invoke(
        &dir,
        &["--isolated", "--top", "tb", "--timeout", "5", "loop.sv"],
        0,
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "ticks=3");
}

#[test]
fn sv_routine_ports_inherit_direction_and_preserve_four_state_values() {
    let dir = common::test_dir("SV routine ports");
    let source = r#"module tb;
  function automatic logic [7:0] pair(logic [3:0] a, b);
    logic [7:0] temp;
    begin
      temp = {a,b};
      pair = temp;
    end
  endfunction
  task split(input logic [7:0] word, output logic [3:0] top, logic [1:0] tail, input keep);
    begin
      top = word[7:4];
      tail = keep ? word[1:0] : 2'bzz;
    end
  endtask
  logic [3:0] hi;
  logic [1:0] lo;
  initial begin : check
    logic [7:0] tmp;
    tmp = pair(4'b10xz,4'bz010);
    split(tmp,hi,lo,1);
    $display("pair=%b hi=%b lo=%b",tmp,hi,lo);
  end
endmodule"#;
    fs::write(dir.join("tb.sv"), source).unwrap();
    let out = invoke(&dir, &["--isolated", "--top", "tb", "tb.sv"], 0);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "pair=10xzz010 hi=10xz lo=10"
    );
    let inferred = "module tb; function integer twice(integer x); twice=x+x; endfunction initial $display(\"%0d\",twice(4)); endmodule";
    fs::write(dir.join("tf.v"), inferred).unwrap();
    invoke(&dir, &["--isolated", "--top", "tb", "tf.v"], 65);
    let out = invoke(
        &dir,
        &["--isolated", "--top", "tb", "--systemverilog", "tf.v"],
        0,
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "8");
}

#[test]
fn sv_header_localparams_follow_specialization_without_taking_override_slots() {
    let dir = common::test_dir("SV header localparams");
    let source = r#"module memory #(parameter integer DEPTH=256,
                localparam integer AW=$clog2(DEPTH), LAST=DEPTH-1,
                parameter integer EXTRA=1)
                (output wire logic [AW+EXTRA-1:0] q);
  assign q = {{EXTRA{1'b1}}, LAST[AW-1:0]};
endmodule
module tb;
  wire logic [4:0] small_q;
  wire logic [8:0] large_q;
  memory #(5,2) small_mem(small_q);
  memory #(.DEPTH(128),.EXTRA(2)) large_mem(large_q);
  initial #1 $display("%b %b",small_q,large_q);
endmodule"#;
    fs::write(dir.join("tb.sv"), source).unwrap();
    let out = invoke(&dir, &["--isolated", "--top", "tb", "tb.sv"], 0);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "11100 111111111"
    );
    fs::write(dir.join("bad.sv"), source.replace(".EXTRA(2)", ".AW(7)")).unwrap();
    let rejected = invoke(&dir, &["--isolated", "--top", "tb", "bad.sv"], 65);
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("AW"));
    fs::write(
        dir.join("legacy.v"),
        "module tb #(parameter A=1, localparam B=A) (); endmodule",
    )
    .unwrap();
    invoke(&dir, &["--isolated", "--top", "tb", "legacy.v"], 65);
}

#[test]
fn sv_processes_settle_register_swaps_and_chained_updates_before_sampling() {
    let dir = common::test_dir("SV procedure ordering");
    fs::write(
        dir.join("tb.sv"),
        r#"`timescale 1ns/1ps
module tb;
  logic clk,rst,d,a,b,delayed,toggle;
  logic [3:0] bus;
  logic gate,constant,q;
  logic en;
  function logic enable(input logic v);
    enable = bus[2] && v;
  endfunction
  always_comb constant=1;
  always_comb gate=enable(d);
  always_latch if (en) q=gate;
  always_ff @(posedge clk or posedge rst)
    if (rst) begin a<=0; b<=1; end
    else begin a<=b; b<=a; end
  always_ff @(posedge a or posedge rst)
    if (rst) delayed<=0; else delayed<=a;
  always_ff @(posedge clk)
    toggle<=d;
  task sample;
    $display("%b%b%b%b%b%b%b",constant,gate,q,a,b,delayed,toggle);
  endtask
  initial begin
    clk=0; rst=0; d=0; en=1; bus=0;
    #1 sample;
    #1 rst=1; clk=1;
    #1 sample;
    #1 rst=0; clk=0; d=1; bus=4;
    #1 sample;
    #1 clk=1;
    #1 sample;
    #1 en=0;
    #1 d=0; clk=0;
    #1 sample;
    #1 clk=1'bx;
    #1 sample;
    #1 d=1; clk=1;
    #1 sample;
    #1 rst=1;
    #1 sample;
    #1 rst=0;
    #1 sample;
  end
endmodule"#,
    )
    .unwrap();
    let out = invoke(&dir, &["--isolated", "--top", "tb", "tb.sv"], 0);
    let stdout = String::from_utf8(out.stdout).unwrap();
    // Each sample occurs a tick after the last drive. The toggle samples
    // both 0 -> X and X -> 1. A reset release by itself clocks nothing.
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            "100xxxx", // constant and transparent latch at startup
            "1000100", // simultaneous clock and reset
            "1110100", // mask changed inside the called function
            "1111011", // swap, then a second NBA round on the rise of a
            "1011011", // closed latch
            "1010110", // 0 -> X
            "1111011", // X -> 1
            "1110101", // asynchronous reset
            "1110101",
        ]
    );
}

#[test]
fn sv_pwm_visits_every_count_and_gate_value_at_each_duty() {
    let dir = common::test_dir("SV PWM trajectories");
    for (width, duties) in [
        (1, &[0, 1][..]),
        (4, &[0, 1, 5, 8, 15][..]),
        (12, &[0, 1, 2048, 4095][..]),
    ] {
        let stimulus = duties
            .iter()
            .map(|duty| {
                format!(
                    r#"duty={duty};
    repeat (1 << W) begin
      #5 clk=1; #4 $display("%0d %b", count, gate);
      #1 clk=0;
    end
    "#
                )
            })
            .collect::<String>();
        let source = format!(
            r#"`timescale 1ns/1ps
module pwm #(parameter integer WIDTH=4) (
    input logic clk, rst, input logic [WIDTH-1:0] duty,
    output logic [WIDTH-1:0] count, output logic gate);
  always @(posedge clk)
    if (rst) count <= '0;
    else count <= count + 1'b1;
  always @* gate = !rst && (count < duty);
endmodule
module tb;
  localparam integer W = {width};
  logic clk, rst;
  logic [W-1:0] duty;
  wire logic [W-1:0] count;
  wire logic gate;
  pwm #(.WIDTH(W)) dut(clk,rst,duty,count,gate);
  initial begin
    clk=0; rst=1; duty='1;
    #5 clk=1; #4 $display("%0d %b", count, gate);
    #1 clk=0; rst=0;
    {stimulus}
    $finish;
  end
endmodule"#
        );
        let specialized = source
            .replace("always @(", "always_ff @(")
            .replace("always @*", "always_comb");
        for variant in [source, specialized] {
            fs::write(dir.join("pwm.sv"), variant).unwrap();
            let out = invoke(&dir, &["--isolated", "--top", "tb", "pwm.sv"], 0);
            let stdout = String::from_utf8(out.stdout).unwrap();
            let mut samples = stdout.lines();
            assert_eq!(samples.next(), Some("0 0"), "reset with maximum duty");
            // Sample after the NBA. A one-clock shift preserves the duty total
            // but fails this absolute sequence, including the wrap to zero.
            let period = 1 << width;
            for duty in duties {
                for edge in 1..=period {
                    let count = edge % period;
                    let expected = format!("{count} {}", u8::from(count < *duty));
                    assert_eq!(
                        samples.next(),
                        Some(expected.as_str()),
                        "width {width}, duty {duty}, edge {edge}"
                    );
                }
            }
            assert_eq!(samples.next(), None);
        }
    }
}

#[test]
fn a_delta_pulse_runs_its_handler_before_the_inactive_write() {
    let dir = common::test_dir("hdl delta pulse");
    // Both controls settle to the same value at every reported VCD time.
    // Observe the handler itself to distinguish a swallowed active event.
    for (drive, expected) in [(0, "final=0"), (1, "edge=1\nfinal=0")] {
        fs::write(
            dir.join("tb.sv"),
            format!(
                r#"`timescale 1ns/1ps
module tb;
  reg a;
  initial begin
    a = 0;
    #10 a = {drive};
    #0 a = 0;
    #10 $display("final=%b", a);
  end
  always @(posedge a) $display("edge=%b", a);
endmodule"#
            ),
        )
        .unwrap();
        let out = invoke(
            &dir,
            &["--isolated", "--top", "tb", "tb.sv", "--vcd", "trace.vcd"],
            0,
        );
        assert_eq!(
            String::from_utf8(out.stdout)
                .unwrap()
                .replace("\r\n", "\n")
                .trim(),
            expected
        );
    }
}

#[test]
fn ordered_sources_lists_seed_macros_delays_and_plusargs() {
    let dir = common::test_dir("digital sources");
    fs::create_dir(dir.join("include")).unwrap();
    fs::create_dir(dir.join("list")).unwrap();
    fixtures(&dir, &["selftest.v", "design.v"]);
    fixtures(&dir.join("include"), &["source.vh"]);
    fs::write(
        dir.join("list/inputs.f"),
        "# files\n../design.v\n../selftest.v\n",
    )
    .unwrap();
    let flags = [
        "--top",
        "selftest",
        "-I",
        "include",
        "-DEXPECTED=0",
        "--seed",
        "9",
        "+EXPECT=1",
        "+EXPECT=0",
        "--hdl-delay-select",
        "max",
    ];
    let direct = invoke(&dir, &[&flags[..], &["design.v", "selftest.v"]].concat(), 0);
    let list = invoke(&dir, &[&flags[..], &["-f", "list/inputs.f"]].concat(), 0);
    assert_eq!(direct.stdout, list.stdout);
    let text = String::from_utf8(direct.stdout).unwrap();
    assert!(
        text.contains("expect=1") && text.contains("PASS") && text.contains("at=4000 "),
        "{text}"
    );
    let fail = summary(
        &dir,
        &[
            "--top",
            "selftest",
            "-Iinclude",
            "-DEXPECTED=0",
            "-f",
            "list/inputs.f",
        ],
        3,
    );
    assert_eq!(fail["hdl_failures"], 1);
    assert_eq!(
        fail["hdl_diagnostics"][0]["source"]["analysis_id"],
        "hdl-001"
    );
    assert_eq!(fail["hdl_diagnostics"][0]["line"], 14);
    assert_eq!(fail["end"], "finish");
    fs::write(dir.join("list/inputs.f"), "../design.v\n").unwrap();
    fs::write(dir.join("first.v"), "\x60define EXPECTED 1\n").unwrap();
    let ordered = summary(
        &dir,
        &[
            "--top",
            "selftest",
            "-Iinclude",
            "first.v",
            "-f",
            "list/inputs.f",
            "selftest.v",
        ],
        0,
    );
    let paths = ordered["sources"].as_array().unwrap();
    assert_eq!(paths.len(), 3);
    assert_eq!(paths[0], "first.v");
    assert!(paths[1].as_str().unwrap().ends_with("design.v"));
    assert_eq!(paths[2], "selftest.v");
}

#[test]
fn digital_time_grid_trace_boundaries_and_cancelled_clock() {
    let dir = common::test_dir("digital clock");
    fixtures(&dir, &["runaway.v"]);
    for (seconds, tick) in [
        ("1n", 1000),
        ("1d-9", 1000),
        ("1.9999n", 1000),
        ("1.99999999999999999999n", 1000),
        ("2n", 2000),
    ] {
        let receipt = summary(
            &dir,
            &[
                "--top",
                "tb",
                "runaway.v",
                "--end-time",
                seconds,
                "--vcd",
                "trace.vcd",
            ],
            0,
        );
        assert_eq!(receipt["end"], "end_time");
        assert_eq!(receipt["end_tick"], tick);
        assert_eq!(receipt["vcd"], "trace.vcd");
        let text = fs::read_to_string(dir.join("trace.vcd")).unwrap();
        assert!(
            text.contains("$scope module tb")
                && text.contains("$timescale\n\t1ps")
                && text.contains("#1000\n1!"),
            "{text}"
        );
        assert_eq!(text.contains("#2000\n0!"), tick == 2000);
    }
    let trace = fs::read(dir.join("trace.vcd")).unwrap();
    let receipt = summary(
        &dir,
        &[
            "--top",
            "tb",
            "runaway.v",
            "--timeout",
            "0.2",
            "--vcd",
            "trace.vcd",
            "--report-file",
            "out.tap",
            "--report-format",
            "tap",
        ],
        124,
    );
    assert_eq!(receipt["status"], "timed_out");
    assert_eq!(receipt["error_details"]["code"], "timed_out");
    assert!(receipt["vcd"].is_null());
    assert_eq!(fs::read(dir.join("trace.vcd")).unwrap(), trace);
    assert!(
        fs::read_to_string(dir.join("out.tap"))
            .unwrap()
            .contains("not ok")
    );
}

#[test]
fn failed_and_missing_designs_publish_no_false_success() {
    let dir = common::test_dir("digital error");
    fixtures(&dir, &["fatal.v", "tb.v", "clock.v"]);
    let receipt = summary(
        &dir,
        &[
            "--top",
            "tb",
            "fatal.v",
            "--report-format",
            "junit",
            "--report-file",
            "checks.xml",
            "--vcd",
            "trace.vcd",
        ],
        3,
    );
    assert_eq!(receipt["end"], "fatal");
    assert_eq!(receipt["end_tick"], 2000);
    assert_eq!(receipt["hdl_diagnostics"][0]["file"], "fatal.v");
    assert_eq!(receipt["hdl_diagnostics"][0]["line"], 7);
    assert_eq!(receipt["hdl_output"]["diagnostics"]["fatals"], 1);
    let xml = fs::read_to_string(dir.join("checks.xml")).unwrap();
    assert!(
        xml.contains("$fatal") && xml.contains("bad clock") && xml.contains("<failure"),
        "{xml}"
    );
    let failure = summary(&dir, &["--top", "tb", "tb.v", "--hdl-output-bytes", "0"], 3);
    assert_eq!(failure["omitted_hdl"]["errors"], 1);
    assert_eq!(failure["omitted_hdl"]["first_failure"]["file"], "tb.v");
    let missing = summary(
        &dir,
        &[
            "--top",
            "absent",
            "clock.v",
            "--report-file",
            "bad.tap",
            "--report-format",
            "tap",
        ],
        65,
    );
    assert_eq!(missing["error_details"]["code"], "hdl.invalid_input");
    assert!(
        missing["error"].as_str().unwrap().contains("absent"),
        "{missing}"
    );
    assert!(
        fs::read_to_string(dir.join("bad.tap"))
            .unwrap()
            .contains("not ok")
    );
}

#[test]
fn reject_invalid_stop_times_before_design_writes() {
    let dir = common::test_dir("digital stop admission");
    fs::write(dir.join("io.v"), "\x60timescale 1ns/1ps\nmodule tb; integer fd; initial begin fd=$fopen(\"ran\",\"w\"); $fdisplay(fd,\"started\"); $fclose(fd); end endmodule\n").unwrap();
    for bound in [
        "1e-999",
        "-1e-999",
        "NaN",
        "-1n",
        "1e300",
        "1e999",
        "18446744.073709551616",
        "18446744.07370955161501",
    ] {
        invoke(
            &dir,
            &[
                "--top",
                "tb",
                "io.v",
                &format!("--end-time={bound}"),
                "--vcd",
                "out.vcd",
                "--summary",
                "out.json",
            ],
            2,
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "{bound}");
    }
    for bound in ["0", "18446744.073709551615"] {
        summary(&dir, &["--top", "tb", "io.v", "--end-time", bound], 0);
        assert_eq!(fs::read_to_string(dir.join("ran")).unwrap(), "started\n");
        fs::remove_file(dir.join("ran")).unwrap();
    }
}

#[test]
fn validate_settings_and_protect_all_input_and_report_roles() {
    let dir = common::test_dir("digital roles");
    fixtures(&dir, &["selftest.v", "design.v", "source.vh", "bench.f"]);
    let base = ["--top", "selftest", "-I.", "-f", "bench.f"];
    for extra in [
        &["--timeout", "0"][..],
        &["--end-time", "1e300"],
        &["--end-time", "NaN"],
        &["--vcd", "out", "--summary", "./out"],
        &["--hdl-output-bytes", "-1"],
        &["--define", "9BAD"],
        &["--summary", "selftest.v"],
        &["--vcd", "source.vh"],
        &["--summary", "bench.f"],
        &["--report-format", "tap", "--report-file", "design.v"],
    ] {
        let before: Vec<_> = ["selftest.v", "design.v", "source.vh", "bench.f"]
            .map(|name| fs::read(dir.join(name)).unwrap())
            .into();
        invoke(&dir, &[&base[..], extra].concat(), 2);
        assert_eq!(
            before,
            ["selftest.v", "design.v", "source.vh", "bench.f"]
                .map(|name| fs::read(dir.join(name)).unwrap())
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
    }
    fs::write(dir.join("source.vh"), "\x60include \"missing.vh\"\n").unwrap();
    invoke(&dir, &[&base[..], &["--summary", "source.vh"]].concat(), 2);
    assert_eq!(
        fs::read_to_string(dir.join("source.vh")).unwrap(),
        "\x60include \"missing.vh\"\n"
    );
}

#[test]
fn files_obey_the_run_directory_and_cannot_replace_a_report() {
    let dir = common::test_dir("digital files");
    fs::create_dir(dir.join("work")).unwrap();
    fs::write(
        dir.join("io.v"),
        r#"module tb; integer fd; initial begin
        fd = $fopen("out.txt","w");
        if(fd) begin $fdisplay(fd,"done"); $fclose(fd); end
        else $error("write failed");
    end endmodule"#,
    )
    .unwrap();
    let base = ["--top", "tb", "io.v", "--hdl-run-dir", "work"];
    summary(&dir, &base, 0);
    assert_eq!(
        fs::read_to_string(dir.join("work/out.txt")).unwrap(),
        "done\n"
    );
    assert!(!dir.join("out.txt").exists());
    invoke(
        &dir,
        &[&base[..], &["--summary", "work/out.txt"]].concat(),
        2,
    );
    assert_eq!(
        fs::read_to_string(dir.join("work/out.txt")).unwrap(),
        "done\n"
    );
}

#[test]
fn source_limits_apply_to_lists_includes_and_expansions_without_publication() {
    let dir = common::test_dir("digital limits");
    fixtures(&dir, &["bench.f", "design.v", "source.vh", "selftest.v"]);
    for budget in [
        "max_netlist_bytes",
        "max_netlist_lines",
        "max_dependency_source_bytes",
        "max_expanded_source_bytes",
    ] {
        fs::write(dir.join("limit.toml"), format!("[resources]\n{budget}=1\n")).unwrap();
        invoke(
            &dir,
            &[
                "--config",
                "limit.toml",
                "--top",
                "selftest",
                "-I.",
                "-f",
                "bench.f",
                "--vcd",
                "out.vcd",
                "--summary",
                "result.json",
            ],
            75,
        );
        assert!(!dir.join("out.vcd").exists() && !dir.join("result.json").exists());
    }
}

#[test]
fn protect_unread_and_invalid_includes_even_when_compilation_is_cut_short() {
    let dir = common::test_dir("digital incomplete input");
    fs::write(
        dir.join("tb.v"),
        "\x60include \"bad.vh\"\n\x60include \"later.vh\"\n",
    )
    .unwrap();
    let old = b"existing source\n";
    let bad = b"not utf-8\xff";
    fs::write(dir.join("bad.vh"), bad).unwrap();
    fs::write(dir.join("later.vh"), old).unwrap();
    let input = ["--top", "tb", "tb.v"];
    // The first include's own failing read must not lose its protection.
    for role in [
        &["--summary", "./bad.vh"][..],
        &["--vcd", "bad.vh"],
        &["--report-format", "tap", "--report-file", "bad.vh"],
    ] {
        invoke(&dir, &[&input[..], role].concat(), 2);
        assert_eq!(fs::read(dir.join("bad.vh")).unwrap(), bad);
    }
    for (args, code) in [(&[][..], 65), (&["--timeout", "1n"][..], 124)] {
        let output = invoke(
            &dir,
            &[&input[..], args, &["--summary", "later.vh"]].concat(),
            code,
        );
        let records: Vec<Value> = std::str::from_utf8(&output.stderr)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(
            records[0]["diagnostic"]["code"], "hdl_reports_skipped",
            "{records:?}"
        );
        assert_eq!(records[0]["run_id"], records.last().unwrap()["run_id"]);
        let doc = summary(
            &dir,
            &[
                &input[..],
                args,
                &["--report-format", "junit", "--report-file", "later.vh"],
            ]
            .concat(),
            code,
        );
        let kind = if code == 124 {
            "timed_out"
        } else {
            "hdl.invalid_input"
        };
        assert_eq!(doc["error_details"]["code"], kind);
        assert_eq!(fs::read(dir.join("later.vh")).unwrap(), old);
    }
    fs::remove_file(dir.join("bad.vh")).unwrap();
    invoke(&dir, &[&input[..], &["--summary", "bad.vh"]].concat(), 65);
    assert!(!dir.join("bad.vh").exists());
    invoke(
        &dir,
        &[&input[..], &["-I", "missing", "--summary", "later.vh"]].concat(),
        2,
    );
    assert_eq!(fs::read(dir.join("later.vh")).unwrap(), old);
}

#[test]
fn explicit_and_configured_includes_precede_the_working_directory() {
    let dir = common::test_dir("digital search order");
    for (folder, tick) in [(".", 1), ("configured", 2), ("explicit", 3)] {
        fs::create_dir_all(dir.join(folder)).unwrap();
        fs::write(
            dir.join(folder).join("clock.vh"),
            format!("module tb; initial #{tick} $finish; endmodule\n"),
        )
        .unwrap();
    }
    fs::write(dir.join("tb.v"), "\x60include \"clock.vh\"\n").unwrap();
    fs::write(
        dir.join("cfg.toml"),
        "[paths]\nveriloga_includes=['configured']\n",
    )
    .unwrap();
    let input = ["--top", "tb", "tb.v"];
    for (options, tick) in [
        (&[][..], 1),
        (&["--config", "cfg.toml"], 2),
        (&["--config", "cfg.toml", "-Iexplicit"], 3),
    ] {
        assert_eq!(
            summary(&dir, &[&input[..], options].concat(), 0)["end_tick"],
            tick
        );
    }
    // An early initial block must never truncate a source read later in
    // the same compilation unit, including a nested include.
    fs::write(dir.join("tb.v"), "module tb; integer fd; initial fd=$fopen(\"later.vh\",\"w\"); endmodule\n\x60include \"clock.vh\"\n").unwrap();
    fs::write(dir.join("clock.vh"), "\x60include \"later.vh\"\n").unwrap();
    fs::write(dir.join("later.vh"), "// preserve\n").unwrap();
    invoke(&dir, &input, 2);
    assert_eq!(
        fs::read_to_string(dir.join("later.vh")).unwrap(),
        "// preserve\n"
    );
}

#[test]
fn isolated_headers_use_declared_roots_and_nested_header_parents() {
    let dir = common::test_dir("digital isolated header roots");
    for (source, tick) in [("project", 1), ("preferred", 2), (".", 3)] {
        let sub = dir.join(source).join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("head.vh"), "\x60include \"leaf.vh\"\n").unwrap();
        fs::write(
            sub.join("leaf.vh"),
            format!("module tb; initial #{tick} $finish; endmodule\n"),
        )
        .unwrap();
    }
    fs::write(dir.join("project/tb.v"), "\x60include \"sub/head.vh\"\n").unwrap();
    fs::write(dir.join("project/files.f"), "tb.v\n").unwrap();
    let base = ["--isolated", "--top", "tb"];
    let direct = [&base[..], &["project/tb.v"]].concat();
    assert_eq!(summary(&dir, &direct, 0)["end_tick"], 1);
    assert_eq!(
        summary(&dir, &[&base[..], &["-f", "project/files.f"]].concat(), 0)["end_tick"],
        1
    );
    assert_eq!(
        summary(&dir, &[&direct[..], &["-Ipreferred"]].concat(), 0)["end_tick"],
        2
    );
    fs::remove_file(dir.join("project/sub/head.vh")).unwrap();
    assert_eq!(
        summary(&dir, &direct, 65)["error_details"]["code"],
        "hdl.invalid_input"
    );
    assert_eq!(
        summary(&dir, &[&direct[..], &["-I."]].concat(), 0)["end_tick"],
        3
    );
    assert_eq!(
        summary(&dir, &["--top", "tb", "project/tb.v"], 0)["end_tick"],
        3
    );
    fs::copy(dir.join("project/tb.v"), dir.join("tb.v")).unwrap();
    assert_eq!(
        summary(&dir, &[&base[..], &["tb.v"]].concat(), 0)["end_tick"],
        3
    );
}

#[test]
fn dependency_budget_covers_the_whole_digital_input() {
    let dir = common::test_dir("digital total budget");
    let module = "module tb; initial #1 $finish; endmodule\n";
    let header = "\x60include \"header.vh\"\n";
    let list = "tb.v\n";
    let check = |size: usize, input: &[&str], code| {
        fs::write(
            dir.join("budget.toml"),
            format!("[resources]\nmax_dependency_source_bytes={size}\n"),
        )
        .unwrap();
        let doc = summary(
            &dir,
            &[&["--config", "budget.toml", "--top", "tb"][..], input].concat(),
            code,
        );
        if code != 0 {
            assert_eq!(doc["error_details"]["limit"], size);
        }
    };
    fs::write(dir.join("tb.v"), module).unwrap();
    check(module.len() - 1, &["tb.v"], 75);
    check(module.len(), &["tb.v"], 0);
    fs::write(dir.join("tb.v"), header).unwrap();
    fs::write(dir.join("header.vh"), module).unwrap();
    fs::write(dir.join("list.f"), list).unwrap();
    let total = header.len() + module.len() + list.len();
    check(total - 1, &["-f", "list.f"], 75);
    check(total, &["-f", "list.f"], 0);
}

#[test]
fn zero_retention_keeps_late_failures_and_source_provenance() {
    let dir = common::test_dir("digital late failures");
    fs::write(
        dir.join("tb.v"),
        r#"module tb; integer i;
    initial begin
      for(i=0;i<100;i=i+1) begin #1 $warning("loop=%d",i); end
      #1 $error("wrong");
      #1 $fatal(1,"late");
    end endmodule"#,
    )
    .unwrap();
    let result = summary(
        &dir,
        &[
            "--top",
            "tb",
            "tb.v",
            "--hdl-output-bytes",
            "0",
            "--report-format",
            "junit",
            "--report-file",
            "checks.xml",
        ],
        3,
    );
    assert_eq!(result["end"], "fatal");
    assert_eq!(result["hdl_failures"], 2);
    assert_eq!(result["omitted_hdl"]["first_failure"]["line"], 4);
    assert_eq!(result["omitted_hdl"]["first_failure"]["file"], "tb.v");
    let diagnostics = &result["hdl_output"]["diagnostics"];
    assert_eq!(diagnostics["retained_bytes"], 0);
    assert_eq!(diagnostics["dropped_records"], 102);
    assert_eq!(diagnostics["warnings"], 100);
    assert_eq!(diagnostics["errors"], 1);
    assert_eq!(diagnostics["fatals"], 1);
    let xml = fs::read_to_string(dir.join("checks.xml")).unwrap();
    assert!(
        xml.contains("<failure") && xml.contains("$fatal: 1") && xml.contains("tb.v:4"),
        "{xml}"
    );
}

#[test]
fn closed_live_pipe_stops_a_free_running_testbench() {
    let dir = common::test_dir("digital lost consumer");
    fs::write(
        dir.join("tb.v"),
        format!(
            "module tb; always #1 $display(\"{}\"); endmodule",
            "x".repeat(1024)
        ),
    )
    .unwrap();
    fs::write(dir.join("old.json"), "previous").unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args([
            "--error-format",
            "json",
            "hdl",
            "run",
            "--top",
            "tb",
            "tb.v",
            "--timeout",
            "5",
            "--summary",
            "old.json",
        ])
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    let doc: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(doc["error"]["path"], "stdout");
    assert_eq!(
        fs::read_to_string(dir.join("old.json")).unwrap(),
        "previous"
    );
}

#[test]
fn reports_and_traces_roll_back_as_a_set_on_delivery_failure() {
    let dir = common::test_dir("digital delivery");
    fixtures(&dir, &["clock.v"]);
    for path in ["out.vcd", "checks.xml"] {
        fs::write(dir.join(path), path).unwrap();
    }
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args([
            "--error-format",
            "json",
            "hdl",
            "run",
            "--top",
            "tb",
            "clock.v",
            "--vcd",
            "out.vcd",
            "--report-format",
            "junit",
            "--report-file",
            "checks.xml",
            "--summary",
            "-",
        ])
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    for path in ["out.vcd", "checks.xml"] {
        assert_eq!(fs::read_to_string(dir.join(path)).unwrap(), path);
    }
}
