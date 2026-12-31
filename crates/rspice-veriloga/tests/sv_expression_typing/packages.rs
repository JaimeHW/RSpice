use super::*;

#[test]
fn package_calls_in_constant_widths_and_live_code_agree() {
    let source = r#"package widths;
    function automatic int unsigned idx_width(input int unsigned count);
        if (count > 32'd1) return unsigned'($clog2(count));
        else return 32'd1;
    endfunction
endpackage
module m;
    parameter int unsigned Threshold = 4;
    localparam int unsigned W = widths::idx_width(Threshold + 1);
    logic [W-1:0] count;
    logic [3:0] live, single;
    int n;
    initial begin
        n=Threshold+1;
        count='1;
        live=widths::idx_width(n);
        single=widths::idx_width(1);
    end
endmodule"#;
    assert_eq!(
        execute(source, ["count", "live", "single"]),
        ["111", "0011", "0001"]
    );
}

#[test]
fn qualified_and_imported_calls_keep_their_lexical_scope() {
    let source = r#"package base;
    localparam int BIAS=3;
    function automatic int add(input int x);
        add=x+BIAS;
    endfunction
endpackage
package scale;
    import base::add;
    localparam int STEP=2;
    function automatic int transform(input int BIAS);
        int x;
        x=add(BIAS);
        begin : local_names
            int STEP;
            STEP=1;
            x=x+STEP;
        end
        return x*STEP;
    endfunction
    localparam int CAL = transform(1);
endpackage
module m;
    import scale::transform;
    localparam int BIAS=50, STEP=80;
    function automatic int add(input int x);
        return 90;
    endfunction
    int value;
    logic [7:0] direct, imported, folded, own;
    initial begin
        value=2;
        imported=transform(value);
        direct=scale::transform(value);
        folded=scale::CAL;
        own=add(value);
    end
endmodule"#;
    // ((x + 3) + 1) * 2. Neither the caller's add nor its constants apply.
    assert_eq!(
        execute(source, ["direct", "imported", "folded", "own"]),
        ["00001100", "00001100", "00001010", "01011010"]
    );
}

#[test]
fn a_static_package_function_has_one_store_for_every_import_and_instance() {
    let source = r#"package p;
        function int tally(input int n);
            int calls=0;
            calls=calls+n;
            return calls;
        endfunction
    endpackage
    module leaf;
        import p::tally;
        function automatic int wrap(input int n);
            return tally(n);
        endfunction
    endmodule
    module m;
        import p::*;
        leaf a(), b();
        logic [7:0] x,y,z,w;
        initial begin
            x=tally(3); y=p::tally(4);
            z=a.wrap(5); w=b.wrap(6);
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["x", "y", "z", "w"]),
        ["00000011", "00000111", "00001100", "00010010"]
    );
}

#[test]
fn a_package_cannot_capture_a_callers_variable_or_function() {
    for expr in ["missing", "missing(x)"] {
        let source = format!(
            "package p;
            function automatic int lookup(input int x); return {expr}; endfunction
        endpackage
        module m;
            int y;
            {}
            initial y=p::lookup(2);
        endmodule",
            if expr == "missing" {
                "int missing;"
            } else {
                "function automatic int missing(input int x); return 1; endfunction"
            }
        );
        let err = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .expect_err("illegal capture")
            .to_string();
        assert!(err.contains("missing") && err.contains("package"), "{err}");
    }
}

#[test]
fn named_casts_in_imported_parameters_and_functions_keep_the_declaring_type() {
    let source = r#"package p;
  parameter int W=7;
  typedef logic [W-1:0] data_t;
  typedef struct packed {logic valid; data_t data;} word_t;
  localparam word_t Data = '{valid:1,data:7'h22};
  localparam data_t Low=data_t'(Data);
  function automatic data_t low(input logic [7:0] raw);
      return data_t'(raw);
  endfunction
endpackage
module m;
  typedef logic [1:0] data_t;
  logic [6:0] a,b;
  initial begin
      a=p::Low;
      b=p::low(8'hf5);
  end
endmodule"#;
    assert_eq!(execute(source, ["a", "b"]), ["0100010", "1110101"]);
    let bad = source.replace("data_t'(Data)", "data_t");
    let err = VerilogACompiler::default()
        .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap_err()
        .to_string();
    assert!(err.contains("rather than a value"), "{err}");
}
