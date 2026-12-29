//! SystemVerilog packages and imports (IEEE 1800-2017 clause 26) and
//! nettypes (section 6.6.7), end to end.
//!
//! The visibility cases print what Icarus Verilog 13.0 printed for the same
//! sources (`iverilog -g2012`, `vvp -n`) in RSpice-authored probes, or are
//! refused where it refused them. Icarus 13 does not parse `nettype`, so the
//! nettype cases are closed forms. Each source selects SystemVerilog with
//! `` `begin_keywords "1800-2017" `` (section 22.14), as a `.v` file must.

use super::*;

const PACKAGES: &str = r#"`begin_keywords "1800-2017"
package p;
  localparam real K = 1.5;
  localparam real L = K * 2.0;
endpackage
package q;
  localparam real K = 7.0;
endpackage
`end_keywords
"#;

/// The packages above, then `module`, as two files of one unit.
fn with_packages(module: &str) -> Result<HdlTestbenchReport, DigitalRunError> {
    let sources = [
        (std::path::PathBuf::from("pkgs.v"), PACKAGES.to_owned()),
        (
            std::path::PathBuf::from("m.v"),
            format!("`begin_keywords \"1800-2017\"\n{module}`end_keywords\n"),
        ),
    ];
    run_digital_testbench(&sources, &HdlTestbenchOptions::default())
}

fn printed(module: &str) -> String {
    stdout(&with_packages(module).expect("the testbench runs"))
}

fn refused(module: &str) -> String {
    match with_packages(module) {
        Err(DigitalRunError::Compile { detail }) => detail,
        Err(error) => panic!("refused, but not by the compiler: {error}"),
        Ok(report) => panic!("ran: {:?}", stdout(&report)),
    }
}

/// Section 26.3: a local declaration hides a wildcard-imported name when it
/// is declared before any use, and the package's own parameter keeps its
/// package's meaning of the name: `p::L` is `p::K * 2.0` = 3.0, not 5.0.
#[test]
fn a_local_declaration_hides_a_wildcard_import() {
    assert_eq!(
        printed(
            "module shadow;
  import p::*;
  localparam real K = 2.5;
  initial $display(\"shadow K=%f L=%f\", K, L);
endmodule
"
        ),
        "shadow K=2.500000 L=3.000000\n"
    );
}

/// Section 26.3: an explicitly imported name may not also be declared in
/// the importing scope. Icarus: "'K' has already been imported into this
/// scope from package 'p'".
#[test]
fn an_explicit_import_and_a_local_declaration_of_one_name_conflict() {
    let detail = refused(
        "module explicit_conflict;
  import p::K;
  localparam real K = 2.5;
  initial $display(\"%f\", K);
endmodule
",
    );
    assert!(
        detail.contains("import p::K;") && detail.contains("26.3"),
        "{detail}"
    );
}

/// Section 26.3: a name two wildcard imports provide is ambiguous where it
/// is used, and nowhere else. Icarus: "Ambiguous use of 'K'. It is exported
/// by both 'p' and by 'q'", and `unref L=3.000000` without the use.
#[test]
fn two_wildcard_sources_are_ambiguous_only_where_the_name_is_used() {
    let detail = refused(
        "module ambiguous;
  import p::*;
  import q::*;
  initial $display(\"%f\", K);
endmodule
",
    );
    assert!(
        detail.contains("`K` is ambiguous")
            && detail.contains("package `p`")
            && detail.contains("package `q`"),
        "{detail}"
    );
    assert_eq!(
        printed(
            "module unreferenced;
  import p::*;
  import q::*;
  initial $display(\"unref L=%f\", L);
endmodule
"
        ),
        "unref L=3.000000\n"
    );
}

/// Section 26.3: a use that a wildcard import satisfies, before the local
/// declaration of the name, binds the import, and the declaration then
/// conflicts with it. Icarus refuses this source too.
#[test]
fn a_use_before_the_local_declaration_binds_the_import() {
    let detail = refused(
        "module before_local;
  import p::*;
  initial $display(\"%f\", K);
  localparam real K = 2.5;
endmodule
",
    );
    assert!(
        detail.contains("before its declaration") && detail.contains("package `p`"),
        "{detail}"
    );
}

/// `p::name` reads a package's declaration without importing it, and an
/// import in the module header (section 26.4) serves the port and parameter
/// lists as well as the body.
#[test]
fn scoped_names_and_header_imports_reach_package_parameters() {
    assert_eq!(
        printed(
            "module scoped;
  initial $display(\"scoped p::L=%f q::K=%f\", p::L, q::K);
endmodule
"
        ),
        "scoped p::L=3.000000 q::K=7.000000\n"
    );
    assert_eq!(
        printed(
            "module header import p::*; ();
  initial $display(\"header L=%f\", L);
endmodule
"
        ),
        "header L=3.000000\n"
    );
}

/// The HDL sources of a run are one compilation unit, and its packages are
/// collected before any name is bound, so an importer may come first. That
/// is this compiler's rule: Icarus 13 reads files in order and refuses the
/// import of a package it has not yet read.
#[test]
fn an_importer_may_precede_its_package() {
    let sources = [
        (
            std::path::PathBuf::from("m.v"),
            "`begin_keywords \"1800-2017\"\nmodule early;\n  import p::*;\n  initial \
             $display(\"early L=%f\", L);\nendmodule\n`end_keywords\n"
                .to_owned(),
        ),
        (std::path::PathBuf::from("pkgs.v"), PACKAGES.to_owned()),
    ];
    let report = run_digital_testbench(&sources, &HdlTestbenchOptions::default()).expect("it runs");
    assert_eq!(stdout(&report), "early L=3.000000\n");
}

#[test]
fn integral_nettypes_use_data_defaults_and_coerce_every_contribution() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package pk;
  localparam W=4;
  typedef bit [W-1:0] bits_t;
  nettype bits_t sample;
  nettype logic signed [W-1:0] sensed;
endpackage
module top;
  localparam W=1;
  nettype pk::sample alias_t;
  nettype byte octet;
  alias_t none, two;
  import pk::sensed;
  sensed open, four;
  wire [3:0] ordinary;
  octet narrow;
  logic [3:0] d;
  assign two = d;
  assign four = d;
  assign narrow = four;
  initial begin
    d=4'b1xz1;
    #1 $display("%b %b %b %b %b %b",none,open,ordinary,two,four,narrow);
    d=4'bz0x0;
    #1 $display("%b %b %b",two,four,narrow);
    d=4'b1110;
    #1 $display("%b %b %0d",two,four,narrow);
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(
        trace,
        "0000 xxxx zzzz 1001 1xz1 11111001\n0000 z0x0 00000000\n1110 1110 -2\n"
    );
}

#[test]
fn a_nettype_alias_merges_while_an_ordinary_port_copies_the_value() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package pk;
  nettype logic [3:0] value_t;
  nettype value_t alias_t;
endpackage
module leaf import pk::*; (input value_t x, output alias_t y);
  assign y=x;
endmodule
module top;
  wire [3:0] open;
  import pk::*;
  value_t value;
  leaf u(.x(open),.y(value));
  initial #1 $display("%b %b",open,value);
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "zzzz zzzz\n");
}

#[test]
fn a_delayed_driver_changes_under_a_force_and_release_exposes_the_latest_value() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
module top;
  nettype logic [1:0] lane;
  lane q;
  logic [1:0] d;
  assign #2 q=d;
  initial begin
    d=2'b01;
    #1 $display("%b",q);
    #2 $display("%b",q);
    force q=2'b10;
    d=2'b1z;
    #3 $display("%b",q);
    release q;
    #1 $display("%b",q);
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "xx\n01\n10\n1z\n");
}

#[test]
fn a_collapsed_real_alias_does_not_use_the_childs_local_resolver_index() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package pk;
  function automatic real add(input real d[]);
    add=1.0;
    foreach (d[i]) add=add+d[i];
  endfunction
  function automatic real other(input real d[]);
    other=99.0;
  endfunction
  nettype real voltage with add;
  nettype real dummy with other;
endpackage
module leaf import pk::*; (output voltage n);
  nettype dummy unrelated;
  assign n=1.25;
endmodule
module top;
  nettype pk::voltage alias_t;
  alias_t v;
  leaf a(v);
  leaf b(v);
  initial #1 $display("%f",v);
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "3.500000\n");
}

#[test]
fn integral_resolvers_see_zero_one_and_many_drivers_across_alias_ports() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package types;
  function automatic logic [3:0] merge(input logic [3:0] d[]);
    merge = 4'b1010;
    if (d.size() == 1) merge = d[0];
    if (d.size() > 1) begin
      merge = 0;
      foreach(d[i]) merge = merge | d[i];
    end
  endfunction
  nettype logic [3:0] bus_t with merge;
endpackage
module leaf import types::*; (inout bus_t x);
  assign x = 4'b0100;
endmodule
module top;
  nettype types::bus_t alias_t;
  alias_t none, one, many;
  logic [3:0] source;
  assign one = source;
  assign many = source;
  leaf u(many);
  initial begin
    source = 4'b10xz;
    #1 $display("%b %b %b", none, one, many);
    source = 4'b0010;
    #1 $display("%b %b %b", none, one, many);
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "1010 10xz 11xx\n1010 0010 0110\n");
}

#[test]
fn integral_resolver_preserves_sign_width_and_driver_state_domain() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
module top;
  function automatic logic signed [3:0] neg(input logic signed [3:0] d[]);
    neg = 0;
    foreach(d[i]) if (d[i] < 0) neg = neg + d[i];
  endfunction
  function automatic byte add(input byte d[]);
    add = d.size();
    foreach(d[i]) add = add + d[i];
  endfunction
  function automatic logic [79:0] mask(input logic [79:0] d[]);
    mask = 0;
    foreach(d[i]) mask = mask | d[i];
  endfunction
  nettype logic signed [3:0] signed_t with neg;
  nettype byte sum_t with add;
  nettype logic [79:0] mask_t with mask;
  signed_t n;
  sum_t a;
  mask_t m;
  assign n = -3;
  assign n = 2;
  assign n = -1;
  assign a = 8'b10xz0001;
  assign a = 3;
  assign m = 80'h80000000000000000004;
  assign m = 80'h10000000000000000001;
  initial #1 $display("%0d %0d %h", n, a, m);
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "-4 -122 90000000000000000005\n");
}

#[test]
fn driver_reads_outside_the_array_return_the_element_default() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
module top;
  function automatic logic [3:0] bad(input logic [3:0] d[]);
    bad = d[-1] ^ d[1'bx] ^ d[65'h10000000000000000];
  endfunction
  function automatic bit [3:0] good(input bit [3:0] d[]);
    good = d[d.size()];
    foreach (d[i]) good = good ^ d[i];
  endfunction
  nettype logic [3:0] data_t with bad;
  nettype bit [3:0] bits_t with good;
  data_t a;
  bits_t b, empty;
  assign a = 0;
  assign b = 4'b1xz1;
  assign b = 4'b0100;
  initial #1 $display("%b %b %b", a, b, empty);
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "xxxx 1101 0000\n");
}

#[test]
fn integral_resolvers_check_the_whole_signature_and_reject_side_effects() {
    for (result, input, body, reason) in [
        ("bit [3:0]", "logic [3:0]", "", "must return"),
        ("logic [3:0]", "bit [3:0]", "", "same element type"),
        ("logic [3:0]", "logic signed [3:0]", "", "same element type"),
        ("logic [3:0]", "logic [0:3]", "", "same element type"),
        ("logic [7:0]", "logic [7:0]", "", "must return"),
        ("logic [3:0]", "logic [3:0]", "$display(7);", "system task"),
    ] {
        let detail = refused(&format!(
            "module top; function automatic {result} f(input {input} d[]); {body} f=0; endfunction\n\
             nettype logic [3:0] sample with f; sample x; endmodule\n"
        ));
        assert!(detail.contains(reason), "{result} {input} {body}: {detail}");
    }
}

#[test]
fn integral_resolvers_select_bits_and_parts_in_the_declared_direction() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package pk;
  function automatic logic [2:5] merge(input logic [2:5] d[]);
    merge = 0;
    foreach (d[i]) begin
      merge[2] = merge[2] | d[i][4];
      merge[3:4] = merge[3:4] | d[i][2:3];
    end
    merge[5] = d[-1][4];
  endfunction
  nettype logic [2:5] bus_t with merge;
endpackage
module top;
  import pk::*;
  function automatic bit [3:0] fold(input bit [3:0] d[]);
    fold = 0;
    foreach (d[i]) fold[1] = fold[1] ^ d[i][2];
    fold[3] = d[999][2];
  endfunction
  nettype bit [3:0] sum_t with fold;
  bus_t data;
  sum_t folded;
  assign data = 4'b1000;
  assign data = 4'b0011;
  assign folded = 4'bx10z;
  assign folded = 4'b1010;
  initial #1 $display("%b %b", data, folded);
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "110x 0010\n");
}

#[test]
fn resolver_type_aliases_are_bound_where_the_function_is_declared() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package types;
  typedef logic signed [3:0] word_t;
  typedef word_t value_t;
  function automatic word_t pick(input value_t d[]);
    pick = 0;
    foreach (d[i]) if (d[i] < pick) pick = d[i];
  endfunction
  nettype value_t low_t with pick;
endpackage
module top;
  typedef bit [7:0] word_t;
  function automatic word_t fold(input word_t d[]);
    fold = d.size();
    foreach (d[i]) fold = fold + d[i];
  endfunction
  nettype word_t sum_t with fold;
  nettype types::word_t local_t with types::pick;
  import types::low_t;
  low_t low;
  local_t alt;
  sum_t sum;
  assign low = -3;
  assign low = 2;
  assign alt = -5;
  assign sum = 8'b1xz0_0001;
  assign sum = 8'd3;
  initial #1 $display("%0d %0d %0d",low,alt,sum);
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "-3 -5 134\n");
}

#[test]
fn named_routine_signatures_require_a_visible_matching_type() {
    for (declarations, reason) in [
        (
            "function automatic absent f(input logic d[]); f = 0; endfunction",
            "does not name a visible data type",
        ),
        (
            "function automatic t f(input logic d[]); f = 0; endfunction typedef logic t;",
            "declared before use",
        ),
        (
            "typedef bit t; function automatic t f(input t d[]); f = 0; endfunction",
            "must return",
        ),
        (
            "typedef bit t; function automatic logic f(input t d[]); f = 0; endfunction",
            "same element type",
        ),
    ] {
        let detail = refused(&format!(
            "module top; {declarations} nettype logic test_t with f; test_t x; endmodule\n"
        ));
        assert!(detail.contains(reason), "{declarations}: {detail}");
    }
}

#[test]
fn a_nonterminating_resolution_fails_before_the_initial_processes_run() {
    for ty in ["logic", "real"] {
        let source = format!(
            "module top;\n\
             function automatic {ty} stuck(input {ty} d[]);\n\
               integer i; i=0; while(i<1) i=d.size(); stuck=0;\n\
             endfunction\n\
             nettype {ty} resolved_t with stuck; resolved_t empty;\n\
             initial $fatal(1, \"initial ran\");\n\
             endmodule\n"
        );
        let Err(DigitalRunError::Evaluation { process, error }) = with_packages(&source) else {
            panic!("expected an activation failure for {ty}");
        };
        assert!(process.contains("stuck"), "{process}");
        assert!(
            matches!(error, DigitalEvalError::StepLimitExceeded(_)),
            "{error}"
        );
    }
}

#[test]
fn integral_net_drivers_and_port_identity_are_checked_before_execution() {
    for (decl, reason) in [
        (
            "nettype bit [3:0] t; t n; assign n[0]=1;",
            "whole user-defined net",
        ),
        (
            "nettype bit [3:0] t; t n; assign n=0; assign n=1;",
            "takes one driver",
        ),
        (
            "nettype logic [3:0] t; t n; leaf u(n);",
            "same nettype declaration",
        ),
        (
            "nettype bit [2:0] t; t n; assign #(1,2) n=1;",
            "at most one delay",
        ),
        (
            "nettype logic t; t n; pullup p(n);",
            "ordinary continuous driver",
        ),
        (
            "nettype later_t t; typedef bit later_t; t n;",
            "declared before use",
        ),
        ("wire [2:0] n; leaf u(n);", "matching data types"),
        ("bit [3:0] n; leaf u(n);", "matching data types"),
        ("wire [3:0] n; through u(n);", "both sides of an inout"),
        (
            "nettype real r; r n; real_leaf u(n);",
            "same nettype declaration",
        ),
    ] {
        let detail = refused(&format!(
            "package types; nettype logic [3:0] value_t; nettype real voltage; endpackage\n\
            module leaf import types::*; (input value_t d); endmodule\n\
            module through import types::*; (inout value_t d); endmodule\n\
            module real_leaf import types::*; (input voltage d); endmodule\n\
            module top; {decl} endmodule\n"
        ));
        assert!(detail.contains(reason), "{decl}: {detail}");
    }
}

/// A real nettype net (section 6.6.7) carries what its one driver drives,
/// through an alias of the nettype too, and a process reads it.
#[test]
fn a_real_nettype_net_carries_its_driver() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
package pk;
  nettype real rnet;
endpackage
module top;
  import pk::*;
  nettype rnet r2;
  rnet n;
  r2 m;
  pk::rnet o;
  real v;
  assign n = v;
  assign m = 2.0 * n;
  assign o = m + 0.25;
  initial begin
    v = 1.25;
    #1 $display("n=%f m=%f o=%f", n, m, o);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "n=1.250000 m=2.500000 o=2.750000\n");
}

/// Section 6.6.7: a `nettype real` that names a resolution function resolves
/// a net of it by calling that function over the values of the net's
/// drivers. Two drivers, summed by the author's own function.
#[test]
fn a_real_nettype_resolves_its_drivers_through_its_own_function() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
package pk;
  function real res_sum(input real drivers[]);
    begin
      res_sum = 0.0;
      foreach (drivers[i]) res_sum = res_sum + drivers[i];
    end
  endfunction
  nettype real rnet with res_sum;
endpackage
module top;
  pk::rnet n;
  real a, b;
  assign n = a;
  assign n = b;
  initial begin
    a = 1.5;
    b = 0.25;
    #1 $display("n=%f", n);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "n=1.750000\n");
}

#[test]
fn resolver_driver_selection_honors_the_entire_signed_or_unsigned_index() {
    // The valid indices select 3.5 and 8.5. Every other read contributes
    // the real default. A truncated index would alias one of those two.
    let source = r#"`begin_keywords "1800-2017"
package pk;
  function real choose(input real drivers[]);
    begin
      choose = 100.0 * drivers[65'd0] + 10.0 * drivers[128'd1] + drivers[1'b1]
             + drivers[1'sb1] + drivers[-1] + drivers[2] + drivers[65'h1_0000_0000_0000_0000]
             + drivers[65'bx] + drivers[128'bz] + drivers[{1'bx,64'd1}] + drivers[{1'bz,64'd0}];
    end
  endfunction
  nettype real rnet with choose;
endpackage
module top;
  pk::rnet n;
  assign n = 3.5;
  assign n = 8.5;
  initial #1 $display("n=%f", n);
endmodule
`end_keywords
"#;
    assert_eq!(stdout(&bench(source, &[])), "n=443.500000\n");
}

/// A net's resolution reaches its function through the nettype's own scope:
/// the module declares a net of a package's nettype without importing the
/// function, which section 6.6.7 binds where the nettype is declared.
#[test]
fn a_package_nettypes_resolution_function_needs_no_import_at_the_net() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
package pk;
  function real res_max(input real drivers[]);
    integer i;
    begin
      res_max = drivers[0];
      for (i = 1; i < drivers.size(); i = i + 1)
        if (drivers[i] > res_max) res_max = drivers[i];
    end
  endfunction
  nettype real rnet with res_max;
endpackage
module top;
  import pk::rnet;
  rnet n;
  real a, b, c;
  assign n = a;
  assign n = b;
  assign n = c;
  initial begin
    a = -2.0;
    b = 3.5;
    c = 1.0;
    #1 $display("n=%f", n);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "n=3.500000\n");
}

/// The driver array is the design's order, not the schedule's: the function
/// weights driver `i` by `i + 1`, so a net whose drivers are declared `a`
/// then `b` resolves differently from one declared `b` then `a`, and neither
/// answer depends on which process ran last.
///
/// Which order that is, the standard does not say: section 6.6.7 describes
/// the array's contents and its size and fixes no order for its entries. So
/// declaration order is this compiler's choice, taken because it is the one
/// order a reader can see in the source, and what the test pins is that the
/// answer does not move with the schedule. A library that wants an answer
/// that holds in every tool resolves without regard to the order.
#[test]
fn a_resolution_functions_driver_array_follows_the_declaration_order() {
    let source = |first: &str, second: &str| {
        format!(
            r#"`begin_keywords "1800-2017"
package pk;
  function real res_rank(input real drivers[]);
    begin
      res_rank = 0.0;
      foreach (drivers[i]) res_rank = res_rank + (i + 1) * drivers[i];
    end
  endfunction
  nettype real rnet with res_rank;
endpackage
module top;
  pk::rnet n;
  real a, b;
  assign n = {first};
  assign n = {second};
  initial begin
    a = 1.0;
    b = 10.0;
    #1 $display("n=%f", n);
  end
endmodule
`end_keywords
"#
        )
    };
    assert_eq!(both_orders(&source("a", "b")), "n=21.000000\n");
    assert_eq!(both_orders(&source("b", "a")), "n=12.000000\n");
}

/// `drivers.size()` is the dynamic array's length (sections 7.5.2 and 20.7),
/// which is how an averaging resolution divides by the number of drivers the
/// net has.
#[test]
fn a_resolution_function_reads_its_driver_arrays_size() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
package pk;
  function real res_avg(input real drivers[]);
    real total;
    integer i;
    begin
      total = 0.0;
      for (i = 0; i < drivers.size(); i = i + 1) total = total + drivers[i];
      res_avg = total / drivers.size();
    end
  endfunction
  nettype real rnet with res_avg;
endpackage
module top;
  pk::rnet n;
  real a, b, c;
  assign n = a;
  assign n = b;
  assign n = c;
  initial begin
    a = 1.0;
    b = 2.0;
    c = 6.0;
    #1 $display("n=%f", n);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "n=3.000000\n");
}

/// Section 6.7.3: a net of a user-defined nettype has its resolution
/// function "activated at time zero at least once", and "this activation
/// occurs even for such nets with no drivers" — its note saying the value
/// "would be determined by the resolution function executed with an empty
/// array of driver values". So the function below answers 100.0 for the
/// undriven net, which is how a real-number-modelling library gives an
/// undriven node a defined level.
#[test]
fn an_undriven_nettype_net_is_resolved_from_an_empty_driver_array() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
package pk;
  function real res_offset(input real drivers[]);
    begin
      res_offset = 100.0;
      foreach (drivers[i]) res_offset = res_offset + drivers[i];
    end
  endfunction
  nettype real rnet with res_offset;
endpackage
module top;
  pk::rnet quiet;
  pk::rnet driven;
  real a;
  assign driven = a;
  initial begin
    a = 0.5;
    #1 $display("quiet=%f driven=%f", quiet, driven);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "quiet=100.000000 driven=100.500000\n");
}

/// An alias of a nettype resolves the way the nettype it names does, so a
/// net of the alias is resolved by the function the named nettype carries
/// (section 6.6.7).
#[test]
fn a_nettype_alias_resolves_through_the_nettype_it_names() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
package pk;
  function real res_sum(input real drivers[]);
    begin
      res_sum = 0.0;
      foreach (drivers[i]) res_sum = res_sum + drivers[i];
    end
  endfunction
  nettype real rnet with res_sum;
endpackage
module top;
  import pk::*;
  nettype rnet rnet_alias;
  rnet_alias n;
  real a, b;
  assign n = a;
  assign n = b;
  initial begin
    a = 2.0;
    b = 3.0;
    #1 $display("n=%f", n);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "n=5.000000\n");
}

/// The constant term distinguishes a call with no drivers from the default
/// real value. A zero-valued contribution still counts as a driver.
#[test]
fn aliased_resolver_sees_each_nets_own_driver_list_across_updates() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package resolved;
  function automatic real distinct(input real d[]);
    distinct = 1.0 + 10.0 * d.size();
    foreach (d[i]) distinct = distinct + d[i];
  endfunction
  nettype real sample with distinct;
endpackage
module top;
  nettype resolved::sample copied;
  copied none,one,many;
  real a,b;
  assign one = a;
  assign many = a;
  assign many = b;
  initial begin
    a=1.25; b=0.5;
    #1 $display("%f %f %f",none,one,many);
    a=-0.25;
    #1 $display("%f %f %f",none,one,many);
    b=0.0;
    #1 $display("%f %f %f",none,one,many);
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(
        trace,
        "1.000000 12.250000 22.750000\n\
         1.000000 10.750000 21.250000\n\
         1.000000 10.750000 20.750000\n"
    );
}

/// The refusals of section 6.6.7's `with` clause. Each names the function
/// and the signature a resolution function has, so the author is told what
/// to write rather than only that something is wrong.
#[test]
fn a_resolution_function_that_is_not_one_is_refused_by_name() {
    const SIGNATURE: &str = "function real f(input real drivers[]);";
    let cases: [(&str, &str); 7] = [
        ("nettype real rnet with nope;", "is not declared in"),
        (
            "task res(input real drivers[]); endtask\n  nettype real rnet with res;",
            "is a task, not a function",
        ),
        (
            "function integer res(input real drivers[]); res = 0; endfunction\n  \
             nettype real rnet with res;",
            "does not return a real",
        ),
        (
            "function real res(input real drivers[], input real extra); res = 0.0; endfunction\n  \
             nettype real rnet with res;",
            "takes 2 arguments, not one",
        ),
        (
            "function real res(output real drivers[]); res = 0.0; endfunction\n  \
             nettype real rnet with res;",
            "an `output`, not an `input`",
        ),
        (
            "function real res(input real drivers); res = 0.0; endfunction\n  \
             nettype real rnet with res;",
            "a single value, not the dynamic array `drivers[]`",
        ),
        (
            "function real res(input integer drivers[]); res = 0.0; endfunction\n  \
             nettype real rnet with res;",
            "an array of something other than `real`",
        ),
    ];
    for (declarations, expected) in cases {
        let detail = refused(&format!(
            "module top;\n  {declarations}\n  rnet n;\n  real a;\n  assign n = a;\nendmodule\n"
        ));
        for wanted in [expected, SIGNATURE, "6.6.7"] {
            assert!(
                detail.contains(wanted),
                "{declarations}\nwanted {wanted}, got {detail}"
            );
        }
    }
}

/// An alias of a nettype resolves the way the nettype it names does, so it
/// takes no `with` clause of its own (section 6.6.7).
#[test]
fn a_nettype_alias_may_not_name_a_resolution_function() {
    let detail = refused(
        "module top;\n  function real res(input real drivers[]); res = 0.0; endfunction\n  \
         nettype real rnet with res;\n  nettype rnet other with res;\n  other n;\nendmodule\n",
    );
    assert!(
        detail.contains("an alias of another nettype takes no resolution function of its own"),
        "{detail}"
    );
}

/// The driver array is the kernel's, so the body may index it, iterate it or
/// ask its size, and nothing else: it is not a value to assign on or pass.
#[test]
fn a_resolution_functions_driver_array_is_not_a_value() {
    let detail = refused(
        "module top;\n  function real res(input real drivers[]); res = drivers; endfunction\n  \
         nettype real rnet with res;\n  rnet n;\n  real a;\n  assign n = a;\nendmodule\n",
    );
    for wanted in ["`drivers`", "drivers[i]", "drivers.size()"] {
        assert!(detail.contains(wanted), "{wanted}: {detail}");
    }
}

/// A resolution function runs on the values of a net's drivers and nothing
/// else, so a body that reaches for the design's own storage is refused with
/// what it reached for, rather than resolving the net some other way.
#[test]
fn a_resolution_function_that_reaches_the_design_is_refused() {
    let detail = refused(
        "module top;\n  reg [7:0] k;\n  \
         function real res(input real drivers[]); res = k; endfunction\n  \
         nettype real rnet with res;\n  rnet n;\n  real a;\n  assign n = a;\nendmodule\n",
    );
    for wanted in [
        "`k` is not one of this function's own names",
        "resolution function `res`",
        "the values of the net's drivers and nothing else",
    ] {
        assert!(detail.contains(wanted), "{wanted}: {detail}");
    }
}

/// A `$display` left in a resolution function for debugging does not stop
/// the net from resolving. Section 6.6.7 asks a resolution function to be
/// automatic and free of side effects, and says nothing about printing, so a
/// library carrying a debug line elaborates and runs like any other. Its
/// output does not appear: a net is resolved below the level that performs
/// output, which the lowering notes where it drops the task.
#[test]
fn a_resolution_functions_debug_line_costs_only_its_output() {
    let report = bench(
        r#"`begin_keywords "1800-2017"
module top;
  function real res(input real drivers[]);
    begin
      $display("resolving");
      res = drivers[0] + drivers[1];
    end
  endfunction
  nettype real rnet with res;
  rnet n;
  real a, b;
  assign n = a;
  assign n = b;
  initial begin
    a = 1.25;
    b = 2.5;
    #1 $display("n=%f", n);
  end
endmodule
`end_keywords
"#,
        &[],
    );
    assert_eq!(stdout(&report), "n=3.750000\n");
}

#[test]
fn fixed_record_patterns_preserve_field_domains_and_alias_identity() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
package pkg;
  typedef struct {real v; bit valid; logic signed [3:0] tag;} sample_t;
  nettype sample_t link_t;
  nettype link_t copy_t;
endpackage
module leaf import pkg::*; (output link_t n);
  typedef sample_t alias_t;
  alias_t value;
  assign n=value;
  initial begin
    value='{tag:-3, valid:1'b1, v:-1.25};
    #2 value.v=-0.0;
    #2 value='{2.5,1'bx,4'b10xz};
  end
endmodule
module top;
  import pkg::*;
  copy_t n,open;
  leaf u(n);
  initial begin
    #1 $display("%f %b %0d %f %b %b",n.v,n.valid,n.tag,open.v,open.valid,open.tag);
    #2 $display("%h %0d",$realtobits(n.v),n.tag);
    #2 $display("%f %b %b",n.v,n.valid,n.tag);
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(
        trace,
        "-1.250000 1 -3 0.000000 0 xxxx\n8000000000000000 -3\n2.500000 0 10xz\n"
    );
}

#[test]
fn record_resolver_copies_driver_values_and_initializes_untouched_fields() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
module top;
  typedef struct {real v; bit valid; logic [1:0] tag;} sample_t;
  function automatic sample_t peak(input sample_t d[]);
    sample_t selected;
    foreach (d[i])
      if (d[i].valid && d[i].v > selected.v) selected=d[i];
    peak=selected;
  endfunction
  nettype sample_t link_t with peak;
  link_t n,open;
  real v;
  assign n='{1.0,1'b1,2'b01};
  assign n='{v,1'b1,2'b1z};
  initial begin
    v=3.25;
    #1 $display("%f %b %b %f %b %b",n.v,n.valid,n.tag,open.v,open.valid,open.tag);
    v=0.5;
    #1 $display("%f %b %b",n.v,n.valid,n.tag);
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "3.250000 1 1z 0.000000 0 xx\n1.000000 1 01\n");
}

#[test]
fn record_resolver_combines_sources_and_changes_only_on_a_new_result() {
    let trace = both_orders(concat!(
        "`begin_keywords \"1800-2017\"\n",
        include_str!("../../../../tests/veriloga/fixtures/thevenin.sv"),
        r#"
module top;
  import sources::*;
  branch_t node,open;
  real injection, ignored;
  integer changes;
  assign node = '{1.8,100.0,0.0,1'b1,1'b0};
  assign node = '{0.0,200.0,injection,1'b1,1'b0};
  assign node = '{ignored,10.0,0.0,1'b0,1'b0};
  always @(node.voltage or node.active or node.resistance)
    if ($time > 0) begin
      changes=changes+1;
      $display("%f %f %b",node.voltage,node.resistance,node.active);
    end
  initial begin
    changes=0;
    injection=0.0;
    ignored=0.0;
    #1 $display("%f %f %f %b %b",node.voltage,node.resistance,(1.8-node.voltage)/100.0,node.active,open.active);
    ignored=2.0;
    #1 injection=0.003;
    #1 $display("%f %f %0d",node.voltage,(1.8-node.voltage)/100.0,changes);
  end
endmodule
`end_keywords
"#,
    ));
    assert_eq!(
        trace,
        "1.200000 66.666667 0.006000 1 0\n1.400000 66.666667 1\n1.400000 0.004000 1\n"
    );
}

#[test]
fn floating_sources_are_distinct_from_invalid_or_conflicting_ideal_drives() {
    let trace = both_orders(concat!(
        "`begin_keywords \"1800-2017\"\n",
        include_str!("../../../../tests/veriloga/fixtures/thevenin.sv"),
        r#"
module top;
  import sources::*;
  branch_t empty, n, conflict;
  source_t a;
  assign n=a;
  assign conflict='{1.2,0.0,0.0,1'b1,1'b0};
  assign conflict='{3.3,0.0,0.0,1'b1,1'b0};
  initial begin
    a='{1.5,50.0,0.0,1'b1,1'b0};
    #1 $display("%b%b %b%b %b%b %f",empty.active,empty.invalid,conflict.active,conflict.invalid,n.active,n.invalid,n.voltage);
    a.active=1'bx;
    #1 $display("%b%b",n.active,n.invalid);
    a.active=1'bz;
    #1 $display("%b%b",n.active,n.invalid);
    a='{1.5,-1.0,0.0,1'b1,1'b0};
    #1 $display("%b%b",n.active,n.invalid);
    a='{1.5,0.0,0.0,1'b1,1'b0};
    #1 $display("%b%b",n.active,n.invalid);
    a='{1.5,$bitstoreal(64'h7ff0000000000000),0.0,1'b1,1'b0};
    #1 $display("%b%b",n.active,n.invalid);
    a='{$bitstoreal(64'h7ff8000000000000),100.0,0.0,1'b1,1'b0};
    #1 $display("%b%b",n.active,n.invalid);
    a.active=0;
    #1 $display("%b%b",n.active,n.invalid);
  end
endmodule
`end_keywords
"#,
    ));
    assert_eq!(trace, "00 01 10 1.500000\n01\n01\n01\n01\n01\n01\n00\n");
}

#[test]
fn named_records_preserve_scope_and_declaration_initializers() {
    let trace = both_orders(
        r#"`begin_keywords "1800-2017"
module top;
  typedef struct {real v; bit active;} data_t;
  nettype data_t bus_t;
  bus_t n='{v:1.5,default:0};
  function automatic real inc(input real n);
    inc=n+1.0;
  endfunction
  function automatic data_t pick(input data_t n[]);
    data_t best='{default:0};
    foreach (n[i]) if (n[i].active) best=n[i];
    return best;
  endfunction
  nettype data_t link_t with pick;
  link_t driven,open;
  assign driven=data_t'{inc(n.v),1'b1};
  initial begin
    #1 $display("%f %b %f %b %f %b",n.v,n.active,driven.v,driven.active,open.v,open.active);
    begin : local_scope
      real n;
      n=4.0;
      $display("%f",inc(n));
    end
  end
endmodule
`end_keywords
"#,
    );
    assert_eq!(trace, "1.500000 0 2.500000 1 0.000000 0\n5.000000\n");
}

#[test]
fn a_record_does_not_expose_its_storage_bits_as_a_vector() {
    let head = r#"
module leaf(input wire [64:0] n); endmodule
module narrow(input wire [63:0] n); endmodule
module top;
  typedef struct { real v; bit ok; } data_t;
  typedef struct { real v; bit ok; } other_t;
  nettype data_t bus_t;
  bus_t n;
"#;
    for (body, expected) in [
        ("assign n=65'b0;", "same record type"),
        ("other_t a; assign n=a;", "same record type"),
        ("data_t a; narrow u(a);", "same unpacked record type"),
        ("wire [64:0] q=data_t'(65'b0);", "packed cast"),
        ("initial force n.v=1.5;", "whole user-defined net"),
        ("assign n={64'd0,1'b0};", "one value per record member"),
        ("assign n.v=2.5;", "whole user-defined net"),
        ("wire w=n[0];", "member name"),
        ("wire [64:0] w=n;", "scalar expression"),
        ("leaf u(n);", "same unpacked record type"),
        ("assign n='{ok:1,ok:0};", "duplicate record member"),
        ("assign n='{ok:1};", "one value per record member"),
        ("wire w=n.missing;", "has no member"),
        (
            "typedef struct packed {data_t d;} word_t; word_t w;",
            "unpacked record",
        ),
        (
            "function automatic data_t f(input other_t d[]); f='{1.5,1'b1}; endfunction nettype data_t bad with f;",
            "same element type",
        ),
    ] {
        let detail = refused(&format!("{head}\n{body}\nendmodule\n"));
        assert!(detail.contains(expected), "{body}\n{detail}");
    }
}

#[test]
fn packed_typedef_keeps_unwritten_variable_bits_x_and_undriven_net_bits_z() {
    let src = r#"package p;
        typedef struct packed { logic [3:0] hi; logic [3:0] lo; } word_t;
    endpackage
    module swap(input wire p::word_t a, output wire p::word_t b);
        assign b.hi = a.lo;
        assign b.lo = a.hi;
    endmodule
    module top;
        p::word_t v;
        wire p::word_t w;
        wire p::word_t a = '{lo: 9, hi: 3}, b;
        wire p::word_t mem[2];
        int i;
        swap u(a,b);
        assign mem[0] = b;
        assign mem[1] = a;
        assign v.hi[2:1] = 2'b11;
        assign w.hi[2:1] = 2'b11;
        initial begin
            #1 $display("%b %b %h %h %h", v,w,a,b,mem[0].hi);
            i=1;
            #1 $display("%h %h", mem[i].hi,mem[i].lo);
        end
    endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("wire.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "x11xxxxx z11zzzzz 39 93 9\n3 9\n");
    }
}

#[test]
fn static_and_automatic_constants_keep_their_values_across_calls_and_waits() {
    let src = r#"module top;
    function automatic int doubled(input int k);
        const int a=2*k;
        return a;
    endfunction
    function int offset(input int k);
        const static logic signed [3:0] delta=-3;
        const static int value=delta*2;
        return k+value;
    endfunction
    task automatic capture(input int k, output int value);
        const int sampled=doubled(k);
        #1 value=sampled;
    endtask
    initial begin
        const static integer x=10, y=x+20;
        int a,b;
        capture(x,a);
        capture(y,b);
        $display("%0d %0d %0d %0d",a,b,offset(x),offset(y));
    end
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("locals.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "20 60 4 24\n");
    }
}

#[test]
fn static_constants_precede_all_processes_and_automatic_values_refresh_at_entry() {
    let src = r#"module top;
    initial begin : cfg
        const static int bias=7;
    end
    initial begin
        const static bit [3:0] lut[2:1]='{4'bx111,4'b1z00};
        int i;
        $display("%0d %0d %0d",cfg.bias,lut[2],lut[1]);
        for (i=0;i<3;i++) begin
            const automatic int v=i+cfg.bias;
            const automatic int a[2]='{i,v+1};
            #1 $display("%0d %0d %0d",v,a[0],a[1]);
        end
    end
    endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("lifetime.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "7 7 8\n7 0 8\n8 1 9\n9 2 10\n");
    }
}

#[test]
fn imported_constant_dependencies_stay_in_their_declaring_scope() {
    let src = r#"const integer x=10, y=x+20;
    package P;
        parameter N=5;
        const logic signed [N-1:0] x=-2, z=3;
        const int sum=x+z;
        function automatic int add(input int k);
            return x+k;
        endfunction
    endpackage
    package Q;
        import P::*;
        const int result=2*sum;
    endpackage
    module top;
        import Q::*;
        import P::sum;
        localparam N=13;
        int x=99;
        const integer total=sum+result+y;
        if (1) begin : show
            initial $display("%0d %0d %0d %0d %0d %0d %0d %0d %0d",
                x,$unit::x,y,P::x,$bits(P::x),sum,result,total,P::add(6));
        end
    endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("constants.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "99 10 30 -2 5 1 2 33 4\n");
    }
}

#[test]
fn package_port_connections_precede_implicit_net_creation() {
    let src = r#"`default_nettype none
module sink(input wire signed [31:0] i, output wire signed [31:0] o);
    assign o=i;
endmodule
module top;
    import P::*;
    wire signed [31:0] a,b,c;
    sink direct(P::x,a);
    sink unqualified(x,b);
    if (1) begin : g
        sink param_value(N,c);
    end
    initial #1 $display("%0d %0d %0d",a,b,c);
endmodule
package P;
    parameter int N=12;
    const int x=N-15;
endpackage"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("connections.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "-3 -3 12\n");
    }
}

#[test]
fn packed_port_lanes_use_the_type_parameter_of_each_instance() {
    let src = r#"package p;
    typedef logic [0:3] nibble;
endpackage
module pick #(parameter type T=logic, parameter int N=2)
    (input T [N-1:0] data, input logic sel, output T value, output var T[1:0] pair);
    wire T [N-1:0] bus = data;
    always_comb begin
        value=bus[sel];
        pair={bus[0],bus[N-1]};
    end
endmodule
module top;
    logic sel;
    wire [3:0] a;
    wire [7:0] b, aa;
    wire [15:0] bb;
    pick #(.T(p::nibble),.N(3)) n(12'h9ac,sel,a,aa);
    pick #(.T(logic[7:0])) w(16'h5a3c,sel,b,bb);
    initial begin
        sel=0; #1; $display("%h %h %h %h",a,b,aa,bb);
        sel=1; #1; $display("%h %h %h %h",a,b,aa,bb);
    end
endmodule"#;
    for schedule in [HdlSchedule::Source, HdlSchedule::ReverseActive] {
        let report = testbench(
            &[("lanes.sv", src)],
            &HdlTestbenchOptions {
                schedule,
                ..Default::default()
            },
        );
        assert_eq!(stdout(&report), "c 3c c9 3c5a\na 5a c9 3c5a\n");
    }
}
