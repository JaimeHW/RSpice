//! Literal values, selects and the directives that shape a net, end to end.
//!
//! Expected text is what Icarus Verilog 13.0 printed for the same source
//! (`iverilog -g2005`, `vvp -n`) in an RSpice-authored probe.

use super::*;

#[test]
fn event_arrays_address_the_triggered_cell_without_firing_on_index_changes() {
    // IEEE 1364-2005 §9.7.3. Icarus 13 declines event_array, while
    // Verilator 5.048 accepts it in explicit 1364-2005 mode.
    let source = r#"module tb;
  event ev[2:4];
  integer seen[2:4], selected, which, sender;
  genvar i;
  generate for (i=2; i<=4; i=i+1) begin: listeners
    always @(ev[i]) seen[i]=seen[i]+1;
  end endgenerate
  always @(ev[which]) selected=selected+1;
  initial begin
    seen[2]=0; seen[3]=0; seen[4]=0; selected=0;
    which=2; sender=2;
    #1 -> ev[2];
    #1 which=3;
    #1 -> ev[sender];
    #1 -> ev[3];
    #1 -> ev[4];
    #1 -> ev[3];
    #1 -> ev[3];
    #1 $display("%0d %0d %0d %0d",seen[2],seen[3],seen[4],selected);
  end
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("events.v", source)],
            &HdlTestbenchOptions {
                schedule,
                verilog_mode: true,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "2 3 1 4\n");
    }
    let increment = r#"module tb;
  event ev[2:4];
  integer idx=2, first=0, second=0;
  always @(ev[2]) first=first+1;
  always @(ev[3]) second=second+1;
  initial begin
    #1 -> ev[idx++];
    #1 $display("%0d %0d %0d",idx,first,second);
  end
endmodule"#;
    assert_eq!(both_sv_orders(increment), "3 1 0\n");
    for body in [
        "event copy=n;",
        "initial -> n[1];",
        "initial -> ev;",
        "initial @(posedge ev[3]) ;",
        "initial data=ev[2];",
        "initial ev[2]=data;",
    ] {
        let source = format!("module tb; event n,ev[2:4]; reg data; {body} endmodule");
        let err = run_digital_testbench(
            &[("invalid.sv".into(), source)],
            &HdlTestbenchOptions::default(),
        )
        .expect_err(body)
        .to_string();
        assert!(
            err.contains("invalid.sv:1:") && err.to_ascii_lowercase().contains("named event"),
            "{body}: {err}"
        );
    }
}

#[test]
fn widened_parameter_arithmetic_is_explicit_and_keeps_typed_defaults() {
    // Icarus 13 agrees in -g2005 and -g2012. Use SV here for $bits.
    let source = r#"module top;
    parameter s=1'h1 + 1'h1;
    parameter d=1'h0 - 1'h1;
    parameter m=(2'h3 + 2'h3) * 2'h3;
    localparam neg=4'sh8 - 4'sd1;
    parameter [0:0] fixed=1'h1 + 1'h1;
    initial begin
        $display("%0d %b %0d %b %0d %b %0d %0d", $bits(s),s,$bits(d),d,$bits(m),m,$bits(neg),neg);
        $display("%b %b", fixed, 1'h1+1'h1);
    end
endmodule"#;
    for (icarus_extensions, icarus_parameter_widths, expected) in [
        (false, false, "1 0 1 1 2 10 4 7\n0 0\n"),
        (true, false, "1 0 1 1 2 10 4 7\n0 0\n"),
        (true, true, "2 10 2 11 5 10010 5 -9\n0 0\n"),
    ] {
        let report = testbench(
            &[("top.sv", source)],
            &HdlTestbenchOptions {
                source_language: Some(SourceLanguage::SystemVerilog),
                icarus_extensions,
                icarus_parameter_widths,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), expected);
    }
}

#[test]
fn clog2_uses_the_integral_override_before_numeric_storage() {
    let source = r#"module part #(parameter n=4, log_n=$clog2(n)) (output [15:0] count);
        localparam checked=1+$clog2(n);
        assign count={log_n[7:0],checked[7:0]};
    endmodule
    module top #(parameter n=5);
        wire [15:0] a,b,c;
        part #(n/2) first(a);
        part #(n-n/2) second(b);
        part #(40'h100000001) wide(c);
        initial #1 $display("%h %h %h",a,b,c);
    endmodule"#;
    for icarus_parameter_widths in [false, true] {
        for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
            let options = HdlTestbenchOptions {
                schedule,
                verilog_mode: true,
                icarus_parameter_widths,
                ..Default::default()
            };
            let report = testbench(&[("parts.v", source)], &options);
            assert_eq!(stdout(&report), "0102 0203 2122\n");
            let invalid = source.replace("40'h100000001", "1.5");
            let error = run_digital_testbench(&[("bad.v".into(), invalid)], &options)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("$clog2") && error.contains("integral"),
                "{error}"
            );
        }
    }
}

#[test]
fn parameter_specialization_keeps_the_selected_selector_rules() {
    let source = r#"module top; child #(.W(5)) c(); endmodule
module child #(parameter W=3);
    reg [W-1:0] q;
    initial begin
        q = -1;
        q[W-1:1'bx] = 0;
        $display("%b", q);
    end
endmodule"#;
    let run = |enabled| {
        run_digital_testbench(
            &[("child.v".into(), source.into())],
            &HdlTestbenchOptions {
                top_module: Some("top".into()),
                verilog_mode: true,
                icarus_extensions: enabled,
                ..Default::default()
            },
        )
    };
    assert_eq!(stdout(&run(true).unwrap()), "11111\n");
    let error = run(false).unwrap_err().to_string();
    assert!(error.contains("constant bounds"), "{error}");
}

#[test]
fn recursive_limit_counts_same_module_ancestors_and_preserves_cycle_checks() {
    let source = r#"module top; rec #(2) t(); rec #(2) u(); endmodule
module rec #(parameter N=2);
  generate if (N>0) begin: g
    rec #(N-1) u();
  end else begin: leaf
    initial $display("ok");
  end endgenerate
endmodule"#;
    let run = |source: &str, depth| {
        run_digital_testbench(
            &[("recursive.v".into(), source.into())],
            &HdlTestbenchOptions {
                top_module: Some("top".into()),
                verilog_mode: true,
                recursive_module_limit: depth,
                ..Default::default()
            },
        )
    };
    for limit in [None, Some(2), Some(5)] {
        assert_eq!(stdout(&run(source, limit).unwrap()), "ok\nok\n");
    }
    for limit in [0, 1] {
        let message = run(source, Some(limit)).unwrap_err().to_string();
        assert!(
            message.contains("recursive.v:4:")
                && message.contains(&format!("recursive module limit of {limit}")),
            "{message}"
        );
    }
    let cycle = source.replace("#(N-1)", "#(N)");
    let message = run(&cycle, Some(5)).unwrap_err().to_string();
    assert!(
        message.contains("specialization repeats ancestor"),
        "{message}"
    );
}

#[test]
fn possible_nested_comments_are_a_compatibility_diagnostic_only_in_active_text() {
    for name in ["tb.v", "tb.sv"] {
        let extension = HdlTestbenchOptions {
            verilog_mode: true,
            icarus_extensions: true,
            ..Default::default()
        };
        let standard = HdlTestbenchOptions {
            verilog_mode: true,
            ..Default::default()
        };
        let source =
            "/*\n /* not a second comment */\nmodule t; initial $display(\"ok\"); endmodule";
        assert_eq!(stdout(&testbench(&[(name, source)], &standard)), "ok\n");
        let message = run_digital_testbench(&[(name.into(), source.into())], &extension)
            .expect_err("possible nested comment")
            .to_string();
        assert!(
            message.contains(&format!("{name}:2:")) && message.contains("Possible nested comment"),
            "{message}"
        );
        let source = r#"`ifdef OFF
/* /* */
`endif
`ifdef OFF /* /* */ `endif
`define NOTE /* /* */
module t;
  reg \path/*dir/* ;
  // /* /*
  initial $display("/* /* */");
endmodule"#;
        assert_eq!(
            stdout(&testbench(&[(name, source)], &extension)),
            "/* /* */\n"
        );
    }
}

#[test]
fn binary_nand_and_nor_are_icarus_extensions_with_distinct_precedence() {
    let source = r#"module tb;
  reg [3:0] a, b, c;
  initial begin
    a = 4'b0110; b = 4'b1010; c = 4'b0001;
    $display("%b %b %b %b %b %b", a ~& b, a ~| b, a | b ~| c, a ^ b ~| c, a ~& b & c, a ~| b & c);
    a = 4'bx1z0; b = 4'b0110;
    $display("%b %b %b %b", a ~& b, a ~| b, ~&a, ~|a);
  end
endmodule"#;
    for name in ["tb.v", "tb.sv"] {
        let options = HdlTestbenchOptions {
            verilog_mode: true,
            icarus_extensions: true,
            ..Default::default()
        };
        let report = testbench(&[(name, source)], &options);
        assert_eq!(
            stdout(&report),
            "1101 0001 0110 0010 0001 1001\n10x1 x001 1 0\n"
        );
        for (symbol, operation) in [("~&", "NAND"), ("~|", "NOR")] {
            let fixture = format!("module tb; reg a,b; initial a = a {symbol} b; endmodule");
            let result = run_digital_testbench(
                &[(name.into(), fixture.clone())],
                &HdlTestbenchOptions {
                    verilog_mode: true,
                    ..Default::default()
                },
            );
            let message = result.expect_err(operation).to_string();
            assert!(
                message.contains(operation) && message.contains("Icarus extensions"),
                "{message}"
            );
            let split = fixture.replace(symbol, &format!("~ {}", &symbol[1..]));
            assert!(run_digital_testbench(&[(name.into(), split)], &options).is_err());
        }
    }
    assert_eq!(
        both_orders("module t; initial $display(\"%b %b\", ~&4'b1010, ~|4'b0101); endmodule"),
        "1 0\n"
    );
}

#[test]
fn constant_unknown_selects_preserve_neighbors_only_in_compatibility_mode() {
    // Verified with iverilog 13 -g2005. Invalid fixed part bounds are
    // diagnostics in the standard language modes (including SV 2017).
    let source = r#"module tb;
  localparam [3:0] X = 4'b10x1;
  localparam [7:0] P = 8'h69;
  wire [2:-1] n;
  wire [-1:2] m;
  wire [2:0] a [2:1];
  reg [7:0] v, r, s;
  reg [2:0] b [2:1];
  assign n = 4'b0110;
  assign n[X] = 1;
  assign n[1'bz+:3] = 3'b111;
  assign m = 4'b0110;
  assign m[0:X] = 1;
  assign m[X-:3] = 3'b111;
  assign a[1] = 3'd2;
  assign a[2] = 3'd4;
  assign a[0] = 3'd1;
  assign a[X] = 3'd7;
  initial begin
    v = 8'h96;
    b[1] = 3'd3; b[2] = 3'd5;
    v[X:0] = 0;
    v[7:1'bz] <= 0;
    assign b[X] = 3'd1;
    assign v[X:0] = 0;
    force n[1'bz] = 1;
    force m[X-:2] = 1;
    r = v[7:X];
    s = P['dz:0];
    #1 $display("%h %b %b %b %b %d%d %d%d",v,r,s,n,m,a[1],a[2],b[1],b[2]);
    release n[1'bz]; release m[X-:2];
    deassign v[X:0]; deassign b[X];
    v = 8'h5a;
    #1 $display("%h %b %b",v,n,m);
  end
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let options = HdlTestbenchOptions {
            schedule,
            icarus_extensions: true,
            ..Default::default()
        };
        let report = testbench(&[("tb.v", source)], &options);
        assert_eq!(
            stdout(&report),
            "96 xxxxxxxx xxxxxxxx 0110 0110 24 35\n5a 0110 0110\n"
        );
    }
    for (body, extensions, expected) in [
        (
            "reg [7:0] q; initial q[7:1'bx]=1;",
            false,
            "constant bounds",
        ),
        (
            "integer i; reg [7:0] q; initial q[1'bx:i]=1;",
            true,
            "constant bounds",
        ),
        (
            "integer i; wire [7:0] q; assign q[i]=1;",
            true,
            "constant selector",
        ),
        ("wire [7:0] q; assign q[0+:1'bx]=1;", true, "width"),
        (
            "wire a[0:1]; wire b; initial force {a[2], b}=2'b11;",
            true,
            "out-of-range word",
        ),
        (
            "wire [7:0] q; assign q[97'd18446744073709551616]=1;",
            true,
            "constant selector",
        ),
        (
            "logic [1:0][1:0] q; integer i; assign q[i]=0;",
            false,
            "constant selector",
        ),
    ] {
        let result = run_digital_testbench(
            &[("tb.sv".into(), format!("module tb; {body} endmodule"))],
            &HdlTestbenchOptions {
                icarus_extensions: extensions,
                ..Default::default()
            },
        );
        let message = result.expect_err(body).to_string();
        assert!(message.contains(expected), "{body}: {message}");
    }
}

/// IEEE 1800-2017 §11.5.1. An invalid single-bit select from bit
/// yields 0. Even for bit, a part-select fills missing positions with X.
/// The parameter's declared type survives folding and local shadowing.
#[test]
fn invalid_indices_keep_the_domain_of_the_selected_parameter() {
    let trace = both_sv_orders(
        r#"module tb;
  localparam bit [15:8] T = 8'b10011101;
  localparam logic [15:8] L = T;
  localparam logic [95:0] W = (96'd1<<65)+8;
  localparam logic [7:0] F = {T[6],T['x],T[11:6]};
  localparam logic [7:0] G = {L[6],L['x],L[11:6]};
  localparam logic [7:0] H = {T[W],T['z],T[W+:6]};
  bit [15:8] t;
  logic [15:8] l;
  logic [95:0] w;
  integer i;
  initial begin
    t=T; l=L; w=W; i=6;
    $display("%b %b %b", F,G,H);
    $display("%b %b %b", {T[i],T['x],T[i+:6]}, {L[i],L['x],L[i+:6]}, {T[w],T['z],T[w+:6]});
    $display("%b %b %b", {t[i],t['x],t[i+:6]}, {l[i],l['x],l[i+:6]}, {t[w],t['z],t[w+:6]});
    begin : shadow
      logic [15:8] T;
      T=0;
      $display("%b", T[i]);
    end
  end
endmodule"#,
    );
    assert_eq!(trace, "001101xx xx1101xx 00xxxxxx\n".repeat(3) + "x\n");
}

/// A 69-bit vector in both orientations. Ranges 3..8 and 70..75
/// miss exactly two bits at opposite ends. Number the retained
/// nibbles from the declared left edge even for the ascending vector.
#[test]
fn nonzero_packed_bounds_only_update_the_intersection_of_each_part() {
    let trace = both_sv_orders(
        r#"module tb;
  localparam logic [73:5] D = {4'b1z01,61'b0,4'bx110};
  localparam logic [5:73] A = D;
  localparam logic [11:0] F = {D[75:70],A[70:75]};
  logic [73:5] d;
  logic [5:73] a;
  bit [73:5] b;
  integer i;
  initial begin
    d=D; a=A; b=D;
    $display("%b", F);
    i=70;
    $display("%b %b %b", d[i+:6],a[i+:6],b[i+:6]);
    d[i+:6]=6'b01xz01; a[i+:6]=6'b01xz01; b[i+:6]=6'b01xz01;
    i=8;
    $display("%b %b %b", d[i-:6],a[i-:6],b[i-:6]);
    d[i-:6]=6'b10xz10; a[i-:6]=6'b10xz10; b[i-:6]=6'b10xz10;
    $display("%b%b %b%b %b%b", d[73:70],d[8:5],a[5:8],a[70:73],b[73:70],b[8:5]);
    $display("%b %b %b", |d[69:9], |a[9:69], |b[69:9]);
  end
endmodule"#,
    );
    assert_eq!(
        trace,
        "\
xx1z01x110xx
xx1z01 x110xx xx1001
x110xx xx1z01 0110xx
xz0110xz xz1001xz 00011000
0 0 0
"
    );
}

/// IEEE 1800-2017 §7.4.6 and Table 7-1. The low bits of a very wide
/// index may name a valid slot. Only an entirely valid index may use it.
#[test]
fn invalid_array_indices_do_not_alias_a_valid_word_or_a_pending_update() {
    let trace = both_sv_orders(
        r#"module tb;
  logic [12:5] a[10:9];
  bit [5:12] b[-10:-9];
  logic signed [96:0] index;
  integer i;
  initial begin
    a[9]=8'h96; a[10]=8'h69; b[-9]=8'h96; b[-10]=8'h69;
    for(i=0;i<6;i++) begin
      case(i)
        0:index=8;
        1:index=11;
        2:index=(97'd1<<65)+9;
        3:index=-((97'd1<<68)-10);
        4:index='x;
        5:index='z;
      endcase
      $display("%b %b %b %b",a[index],a[index][6+:4],b[-index],b[-index][6+:4]);
      a[index]='1; b[-index]='1;
      a[index][7]=1; b[-index][7]=1;
      a[index][6+:4]=0; b[-index][6+:4]=0;
      a[index][11:8]<='x; b[-index][8:11]<='x;
    end
    #1 $display("%h %h %h %h",a[9],a[10],b[-9],b[-10]);
  end
endmodule"#,
    );
    assert_eq!(
        trace,
        "xxxxxxxx xxxx 00000000 0000\n".repeat(6) + "96 69 96 69\n"
    );
}

/// IEEE 1800-2017 §§6.12.2, 11.4.1. A real operand promotes division
/// even inside a compound assignment. The result rounds on assignment.
#[test]
fn mixed_compound_division_rounds_constants_and_live_values() {
    let samples = both_sv_orders(
        r#"module tb;
  function automatic integer divide(input integer v);
    divide = v;
    divide /= 2.0;
  endfunction
  localparam integer POS=divide(5), NEG=divide(-5);
  integer a,b,c,d;
  initial begin
    a=5; b=-5; c=5; d=5;
    a/=2.0; b/=2.0; c/=3.0; d/=2;
    $display("%0d %0d %0d %0d %0d %0d",POS,NEG,a,b,c,d);
  end
endmodule"#,
    );
    assert_eq!(samples, "3 -3 3 -3 2 2\n");
}

/// IEEE 1800-2017 §§7.4.5, 20.7. Each new unpacked dimension
/// encloses the typedef's dimensions. Packed dimensions follow them.
#[test]
fn nested_typedef_array_queries_start_at_the_outermost_declaration() {
    let dimensions = both_sv_orders(
        r#"module tb;
  typedef logic [31:0] row_t[3];
  typedef row_t matrix_t[5][2];
  matrix_t m[7], y;
  initial begin
    $display("%0d %0d %0d %0d %0d", $size(m,1),$size(m,2),$size(m,3),$size(m,4),$size(m,5));
    $display("%0d %0d %0d %0d", $size(y,1),$size(y,2),$size(y,3),$bits(matrix_t));
  end
endmodule"#,
    );
    assert_eq!(dimensions, "7 5 2 3 32\n5 2 3 960\n");
}

/// IEEE 1800-2017 §11.5.1. A generate iteration outside a packed
/// dimension reads unknown bits and writes no bits (br_gh840a/b).
#[test]
fn an_invalid_generated_packed_index_only_poisons_that_slice() {
    let values = both_sv_orders(
        r#"module tb;
  logic [1:0][1:0] input_word = 4'b0011;
  logic [2:0][1:0] result;
  logic [1:0][1:0] narrow;
  for(genvar i=0; i<3; i++) begin: g
    assign result[i] = input_word[i];
    assign narrow[i] = input_word[i];
  end
  initial begin
    #1 $display("%b %b", result, narrow);
    input_word = 4'b0110;
    #1 $display("%b %b", result, narrow);
  end
endmodule"#,
    );
    assert_eq!(values, "xx0011 0011\nxx0110 0110\n");
}

/// Indexed part-selects (IEEE 1364-2005 section 5.2.1): `+:` and `-:` on a
/// descending and an ascending vector, read, written and driven by a
/// variable base, including a select that runs past the vector's bits.
#[test]
fn indexed_part_selects_read_write_and_drive_as_icarus_does() {
    let report = bench(
        r#"module top;
  reg [15:0] r; reg [0:15] b; integer i; wire [7:0] w; wire [3:0] lo;
  assign w = r[i +: 8];
  assign lo = b[i -: 4];
  initial begin
    r = 16'hA5C3; b = 16'h1234; i = 4;
    #1 $display("%h %h %h %h %h", r[4 +: 8], r[11 -: 8], b[0 +: 4], b[7 -: 4], w);
    $display("%h", lo);
    r[i +: 4] = 4'hF; b[8 +: 8] = 8'hEE;
    #1 $display("%h %h %h", r, b, w);
    i = 14;
    #1 $display("%h %b", w, r[i +: 4]);
  end
endmodule
"#,
        &[],
    );
    assert_eq!(stdout(&report), "5c 5c 1 2 5c\n2\na5f3 12ee 5f\nxX xx10\n");
}

/// String literals (IEEE 1364-2005 section 3.6) as values: assigned to
/// vectors wider and narrower than the string, in parameters, a continuous
/// assignment, arithmetic, comparisons, a `case`, concatenations and octal
/// and tab escapes.
#[test]
fn string_literals_are_the_vectors_icarus_makes_of_them() {
    let report = bench(
        r#"module top;
  parameter P = "hi";
  localparam [8*3:1] Q = "abc";
  reg [8*5:1] s; reg [15:0] t; reg [7:0] c; reg [31:0] x; reg [31:0] y [0:1];
  wire [31:0] z = "\000a\000b";
  wire [23:0] q3 = "a\tb";
  integer i;
  initial begin
    s = "hello"; t = "hello"; c = "A" + 1; x = "\101\102";
    y[0] = "ab"; y[1] = {"a", "b"};
    #1;
    $display("%s|%s|%s|%h|%h|%0d", s, t, c, x, z, "AB" == 16'h4142);
    $display("%h %h %s %s", y[0], y[1], P, Q);
    $display("%h %b", q3, "\n");
    if (s == "hello") $display("eq");
    case (t) "lo": $display("case lo"); default: $display("case other"); endcase
    for (i = 0; i < 3; i = i + 1) $write("%s", Q[8*(3-i) -: 8]);
    $display("");
    $display("%0d", {"x", "yz"} === 24'h78797a);
  end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "hello|lo|B|00004142|00610062|1\n\
         00006162 00006162 hi abc\n\
         610962 00001010\n\
         eq\n\
         case lo\n\
         abc\n\
         1\n"
    );
}

/// `vectored` and `scalared` (IEEE 1364-2005 section 4.3.2) change nothing a
/// net holds, and `` `begin_keywords `` selects the language this compiler
/// reads already.
#[test]
fn vectored_and_scalared_nets_hold_what_plain_nets_hold() {
    let report = bench(
        r#"`begin_keywords "1364-2005"
module top;
  wire vectored [3:0] v = 4'b1010;
  tri scalared [1:0] s;
  wire scalared [0:2] n = 3'b011;
  assign s = v[1:0];
  initial #1 $display("%b %b %b %b %b", v, s, v[2], n, n[0]);
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "1010 10 0 011 0\n");
}

/// `` `unconnected_drive `` (IEEE 1364-2005 section 19.9) pulls the
/// unconnected input ports of the modules that follow it, until
/// `` `nounconnected_drive `` or `` `resetall ``, its operand on a later line
/// when a comment pushes it there; a connected port keeps its connection.
#[test]
fn unconnected_drive_pulls_the_inputs_nothing_connects() {
    let report = bench(
        r#"module top;
  wire [1:0] y0, y1, yz; wire c;
  pl0 a(.y(y0));
  pl1 b(.y(y1), .in());
  plz z(.y(yz));
  pl1 d(.in(2'b01), .y(c));
  initial #1 $display("%b %b %b %b", y0, y1, yz, c);
endmodule
`unconnected_drive pull0
module pl0(in, y); input [1:0] in; output [1:0] y; assign y = in; endmodule
`nounconnected_drive
`unconnected_drive /* an operand a comment
  pushes onto the next line */ pull1
module pl1(in, y); input [1:0] in; output [1:0] y; assign y = in; endmodule
`resetall
module plz(in, y); input [1:0] in; output [1:0] y; assign y = in; endmodule
"#,
        &[],
    );
    assert_eq!(stdout(&report), "00 11 zz 1\n");
}
