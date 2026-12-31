//! Port forms end to end.
//!
//! Expected text is what Icarus Verilog 13.0 printed for the same source
//! (`iverilog -g2005`, `vvp -n`) in an RSpice-authored probe, except where noted.

use super::*;

/// IEEE 1800-2017 §§6.5, 6.8, 23.2.2.3. An output with a declared
/// packed type defaults to a variable. Its untouched low bit contributes
/// X to the parent wire. Only the explicit wire contributes Z, so only
/// that parent's separate zero driver resolves to zero. Icarus 13 treats
/// all three as nets in this case (ivtest br_gh307).
#[test]
fn partial_packed_drives_keep_the_kind_of_each_output() {
    let result = both_sv_orders(
        r#"typedef struct packed {logic b;} element_t;
typedef struct packed {element_t hi; element_t lo;} pair_t;
module typed(output pair_t q); assign q.hi.b = 1'b1; endmodule
module variable(output var pair_t q); assign q.hi.b = 1'b1; endmodule
module net(output wire pair_t q); assign q.hi.b = 1'b1; endmodule
module tb;
  pair_t c,p;
  wire pair_t w;
  wire pair_t qt, qv, qn;
  typed a(qt); variable b(qv); net d(qn);
  assign qt.lo.b = 0;
  assign qv.lo.b = 0;
  assign qn.lo.b = 0;
  assign c.hi.b = 1;
  assign w.hi.b = 1;
  initial begin
    p.hi.b = 1;
    #1 $display("%b %b %b %b %b %b", c,w,p,qt,qv,qn);
  end
endmodule"#,
    );
    assert_eq!(result, "1x 1z 1x 1x 1x 10\n");
}

/// `output time` in both port styles (IEEE 1364-2005 section 12.3.3's
/// output-variable type): an unsigned 64-bit variable that keeps a value past
/// 32 bits, takes `$time`, accepts a declaration initializer and sizes into a
/// narrower net by assignment, beside the older `output t; time t;` pair.
#[test]
fn time_ports_run_as_icarus_runs_them() {
    let report = bench(
        r#"module child(output time t, output time u);
  initial begin t = 64'd5000000000; u = $time; #7 u = $time; end
endmodule
module child2(t); output t; time t; initial t = 3;
endmodule
module child3(t); output time t; initial t = 64'hFFFF_FFFF_FFFF_FFFF; endmodule
module child4(output time t = 9, output time u); initial u = t + 1; endmodule
module top;
  wire [63:0] a, b, c, d, e, f;
  wire [31:0] narrow;
  child c1(a, b); child2 c2(c); child3 c3(d); child4 c4(e, f);
  child3 c5(narrow);
  initial begin #1 $display("%0d %0d %0d %0d %0d %0d %0d", a, b, c, d, e, f, narrow); #10 $display("%0d", b); end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "5000000000 0 3 18446744073709551615 9 10 4294967295\n7\n"
    );
}

/// A net of a different width (IEEE 1364-2005 section 12.3.9): an input
/// reads as `assign port = net;`, extended by the net's signedness or
/// truncated, an output as `assign net = port;` with a wider net's extra bits
/// driven 0, and an inout joins the bits the two share from the least
/// significant, leaving the rest to their own drivers.
#[test]
fn ports_of_a_different_width_truncate_and_extend_as_icarus_does() {
    let report = bench(
        r#"module nin(input [3:0] a, output [3:0] y); assign y = a; endmodule
module nout(input [1:0] a, output [5:0] y); assign y = {a, a, a}; endmodule
module sin(input signed [3:0] a, output [3:0] y); assign y = a; endmodule
module io(inout [3:0] p); wire [3:0] seen = p; endmodule
module top;
  reg [1:0] r2; reg signed [1:0] s2; reg [5:0] r6;
  wire [3:0] y1, y2, y3, y4; wire [2:0] n3; wire [7:0] w8; wire [1:0] y5;
  wire signed [1:0] sw2 = s2;
  wire [1:0] iow; wire [5:0] io6;
  nin u1(.a(r2), .y(y1));
  nin u2(.a(r6), .y(y2));
  nin u3(.a(sw2), .y(y3));
  sin u4(.a(r2), .y(y4));
  nout u5(.a(r2), .y(n3));
  nout u6(.a(r2), .y(w8));
  nin u7(.a(r2), .y(y5));
  io u8(.p(iow));
  io u9(.p(io6));
  assign iow = 2'b10;
  assign io6 = 6'b110011;
  initial begin
    r2 = 2'b11; s2 = -1; r6 = 6'b101101;
    #1 $display("%b %b %b %b %b %b %b", y1, y2, y3, y4, n3, w8, y5);
    $display("%b %b %b %b", u8.p, u9.p, iow, io6);
    r2 = 2'bz1; #1 $display("%b %b", y1, w8);
  end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "0011 1101 1111 0011 111 00111111 11\n\
         zz10 0011 10 110011\n\
         00z1 00z1z1z1\n"
    );
}

/// An output port driving a concatenation and a part-select of another
/// width, and an inout joined to a narrower part-select.
#[test]
fn an_output_drives_a_concatenation_and_a_select_of_another_width() {
    let report = bench(
        r#"module src(input [3:0] a, output [3:0] y, output [1:0] z); assign y = a; assign z = a[1:0]; endmodule
module io(inout [3:0] p); wire [3:0] seen = p; endmodule
module top;
  reg [3:0] r; wire c; wire [1:0] s; wire e, f, g; wire [7:0] bus;
  src u1(.a(r), .y({c, s}), .z({e, f, g}));
  src u2(.a(r), .y(bus[6:5]), .z(bus[3:0]));
  io u3(.p(bus[7:6]));
  initial begin
    r = 4'b1011;
    #1 $display("%b %b %b %b %b %b %b", c, s, e, f, g, bus, u3.p);
    r = 4'b0110;
    #1 $display("%b %b %b %b %b %b %b", c, s, e, f, g, bus, u3.p);
  end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "0 11 0 1 1 z11z0011 zzz1\n\
         1 10 0 1 0 z10z0010 zzz1\n"
    );
}

/// Arrays of instances (IEEE 1364-2005 section 12.1.2): one instance per
/// element, named after its index, each taking its share of a connection as
/// wide as all the ports together, the leftmost element the leftmost bits
/// (section 12.1.3), and the whole of a connection as wide as one port.
#[test]
fn an_array_of_instances_shares_out_its_connections_as_icarus_does() {
    let report = bench(
        r#"module inv2(input [1:0] a, input en, output [1:0] y);
  parameter D = 3;
  assign y = en ? ~a : a;
  initial #D if (a == 2'b01) $display("%0t %m holds 01", $time);
endmodule
module top;
  parameter N = 3;
  reg [5:0] a; reg en; wire [5:0] y; wire [0:5] z; wire [3:0] w;
  inv2 u[N-1:0] (.a(a), .en(en), .y(y));
  inv2 #(.D(4)) v[0:2] (a, en, z);
  inv2 #(5) b[1:0] (.a(a[5:2]), .en(en), .y(w));
  initial begin
    a = 6'b110100; en = 0;
    #1 $display("%b %b %b", y, z, w);
    en = 1;
    #1 $display("%b %b %b", y, z, w);
  end
endmodule
"#,
        &[],
    );
    assert_eq!(
        stdout(&report),
        "110100 110100 1101\n\
         001011 001011 0010\n\
         3 top.u[1] holds 01\n\
         4 top.v[1] holds 01\n\
         5 top.b[0] holds 01\n"
    );
}

/// An `output` net its module only reads is coerced to `inout` (IEEE
/// 1364-2005 section 12.3.8), as Icarus coerces it (ivtest br_gh127c): a
/// connection of another width joins the low bits both have, so the module
/// reads its parent's value and a missing high bit floats.
#[test]
fn an_output_its_module_only_reads_joins_its_connection_as_an_inout() {
    let report = bench(
        "module copy(input [1:0] out, output [1:0] in);
  assign out = in;
endmodule
module top;
  reg [2:0] r;
  wire [0:0] i1 = r;
  wire [2:0] i3 = r;
  wire [1:0] o1, o3;
  copy c1(o1, i1);
  copy c3(o3, i3);
  initial for (r = 0; r < 4; r = r + 1) #1 $display(\"%b %b %b\", r[1:0], o1, o3);
endmodule
",
        &[],
    );
    assert_eq!(stdout(&report), "00 z0 00\n01 z1 01\n10 z0 10\n11 z1 11\n");
}

#[test]
fn sv_integer_and_time_ports_follow_the_declared_or_default_net_kind() {
    for (src, expected) in [
        (
            r#"module top(input [3:0] nibble, [1:0] pair, integer count, time timestamp, wire flag);
    initial begin
        #1 $display("%0d %0d %0d %0d %0d %b %b",$bits(nibble),$bits(pair),
            $bits(count),$bits(timestamp),$bits(flag), count === 'z, timestamp === 'z);
    end
endmodule"#,
            "4 2 32 64 1 1 1\n",
        ),
        (
            r#"`default_nettype tri1
module top(input integer count, wire integer other);
    initial #1 $display("%b %b", count === '1, other === 'z);
endmodule"#,
            "1 1\n",
        ),
        (
            r#"module child(input integer a, integer unsigned b, time signed ts, output integer out);
   initial #1 begin out = a; $display("%b %b %b %0d",a<0,b<0,ts<0,out); end
endmodule
module top;
   wire [31:0] result;
   child dut(-1,32'hffffffff,64'hffffffffffffffff,result);
endmodule"#,
            "1 0 1 -1\n",
        ),
    ] {
        let report = testbench(&[("ports.sv", src)], &Default::default());
        assert_eq!(stdout(&report), expected, "{src}");
    }
}

#[test]
fn sv_integer_variables_preserve_sign_and_unknowns_through_continuous_drivers() {
    let src = r#"module child(input integer input_word, output integer out);
    assign out = input_word;
endmodule
module top;
    integer src[2], dst[1:0];
    wire integer result;
    assign dst = src;
    child dut(dst[1], result);
    initial begin
        src[0]=-21; src[1]=4;
        #1 $display("%0d %0d %0d",result,dst[0],dst[1]);
        src[0]<=32'h80000000; src[1]<='x;
        #1 $display("%0d %b %0d",result,dst[0]==='x,dst[1]);
    end
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("ports.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "-21 4 -21\n-2147483648 1 -2147483648\n");
    }
}

#[test]
fn forwarded_packed_type_arguments_preserve_row_and_bit_order_for_nbas() {
    let src = r#"module leaf #(parameter type T=logic [3:0][3:0], type U=T)(output U q='0);
    initial #1 begin
        q[2]=4'ha;
        q[1][2] <= 1;
    end
endmodule
module top;
    wire [15:0] a,b,c;
    leaf u(a);
    leaf #(.T(bit[0:3][0:3])) v(b);
    leaf #(.T(bit[3:0][3:0])) w(c);
    initial #2 $display("%h %h %h",a,b,c);
endmodule"#;
    let report = testbench(&[("axes.sv", src)], &Default::default());
    assert_eq!(stdout(&report), "0a40 02a0 0a40\n");
}

#[test]
fn package_bounds_and_generated_objects_survive_a_packed_typedef_port() {
    let src = r#"package p;
    parameter int W=3;
    typedef logic [1:0][W-1:0] data_t;
endpackage
module leaf #(type T=p::data_t)(output T d='0);
    if ($bits(T)>4) begin : src
        T value='0;
        initial #1 begin
            value[1]=3;
            value[0][1]=1;
            d<=value;
        end
    end
endmodule
module top;
    p::data_t a;
    leaf u(a);
    initial #2 $display("%b %b %b %0d %0d %0d",a,a[1],a[0],$bits(a),$dimensions(a),$bits(a[0]));
endmodule"#;
    let report = testbench(&[("alias.sv", src)], &Default::default());
    assert_eq!(stdout(&report), "011010 011 010 6 2 3\n");
}

#[test]
fn enum_endpoints_use_the_instance_parameter_values() {
    let src = r#"module child #(parameter integer K=2)(output logic [3:0] o);
    typedef enum logic [3:0] {A=K,B=K+1} state_t;
    state_t s;
    assign o=s.last();
endmodule
module top;
    wire [3:0] x,y;
    child #(.K(4)) a(x);
    child #(.K(10)) b(y);
    initial #1 $display("%0d %0d",x,y);
endmodule"#;
    let report = testbench(&[("endpoint.sv", src)], &Default::default());
    assert_eq!(stdout(&report), "5 11\n");
}
