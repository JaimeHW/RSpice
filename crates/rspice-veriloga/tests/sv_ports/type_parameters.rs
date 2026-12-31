//! IEEE 1800-2017 6.20.3 and 23.10. A type argument denotes more than a width.
use super::*;

#[test]
fn ordered_and_named_arguments_keep_nominal_shape_and_storage_domain() {
    let plan = compile(
        "module leaf #(parameter type T=logic, type U=T, parameter int N=2)();
        T x=8'b1xz01011;
        U y='1;
        logic [7:0] w=$bits(U);
        logic [7:0] k=N;
    endmodule
    module top;
        leaf #(.T(logic signed[7:0])) a();
        leaf #(.T(byte unsigned)) b();
        leaf #(.N(4),.T(logic[7:0])) c();
        leaf #(byte unsigned,logic[0:7],int'(9)) d();
        leaf #(,bit [0:7],3) e();
    endmodule",
    )
    .unwrap();
    assert!(signal(&plan, "a.x").signed);
    assert!(signal(&plan, "a.y").signed);
    assert!(!signal(&plan, "b.y").signed);
    assert!(!signal(&plan, "c.x").signed);
    assert!(!signal(&plan, "c.x").kind.is_two_state());
    assert!(signal(&plan, "b.x").kind.is_two_state());
    assert_eq!(initial(&plan, "a.x"), "1xz01011");
    assert_eq!(initial(&plan, "b.x"), "10001011");
    assert_eq!(initial(&plan, "c.x"), "1xz01011");
    assert_eq!(initial(&plan, "d.k"), "00001001");
    assert_eq!(initial(&plan, "e.k"), "00000011");
    assert_eq!(signal(&plan, "d.y").bounds, Some((0, 7)));
    assert_eq!(signal(&plan, "e.x").width, 1);
    assert!(signal(&plan, "e.y").kind.is_two_state());
}

#[test]
fn imported_packed_parameters_keep_their_axes_through_generate_and_qualified_reads() {
    let p = compile(
        "package shapes;
            parameter int N=2;
            typedef logic [0:N-1][4:2] rows_t;
        endpackage
        package tables;
            import shapes::*;
            parameter rows_t Words={3'b101,3'b011};
        endpackage
        module leaf #(parameter int I=0)();
            import tables::*;
            if (Words[I][4]) begin: high
                logic [2:0] value=Words[I];
            end else begin: low
                logic [2:0] value=Words[I];
            end
        endmodule
        module top;
            leaf #(.I(0)) a();
            leaf #(.I(1)) b();
            logic [7:0] total=$bits(tables::Words);
            logic [7:0] count=$size(tables::Words);
            logic [7:0] width=$size(tables::Words,2);
            logic bitval=tables::Words[0][3];
        endmodule",
    )
    .unwrap();
    assert_eq!(initial(&p, "a.high.value"), "101");
    assert_eq!(initial(&p, "b.low.value"), "011");
    assert_eq!(initial(&p, "total"), "00000110");
    assert_eq!(initial(&p, "count"), "00000010");
    assert_eq!(initial(&p, "width"), "00000011");
    assert_eq!(initial(&p, "bitval"), "0");
}

#[test]
fn unused_packages_also_validate_packed_parameter_dimensions() {
    let source = |n| {
        format!(
            "package p;
            typedef bit [{n}:0][3:0] words_t;
            parameter words_t Table='0;
        endpackage
        module top; endmodule"
        )
    };
    compile(&source(2)).unwrap();
    let err = compile(&source(1_000_000)).unwrap_err().to_string();
    assert!(err.contains("width"), "{err}");
}

#[test]
fn packed_record_port_width_follows_the_active_type_and_row_count() {
    let p = compile(
        r#"module leaf #(parameter int W=4, N=2,
              type item_t = struct packed {logic en; logic [W-1:0] addr;}) (
    input item_t [N-1:0] table_i,
    input logic [$clog2(N)-1:0] sel,
    output logic [W-1:0] addr_o,
    output logic valid_o
);
    always_comb begin
        addr_o=table_i[sel].addr;
        valid_o=table_i[sel].en;
    end
endmodule
module top;
    typedef struct packed {logic en; logic [7:0] addr;} word_t;
    word_t [2:0] table_a;
    logic [1:0] sel;
    logic [7:0] addr;
    logic valid;
    leaf #(.W(8), .N(3),.item_t(word_t)) u(table_a,sel,addr,valid);
endmodule"#,
    )
    .unwrap();
    for name in ["table_a", "u.table_i"] {
        let s = signal(&p, name);
        assert_eq!(s.width, 27);
        assert!(s.sv_layout.is_none());
    }
    p.validate().unwrap();
}

#[test]
fn invalid_packed_record_array_shapes_and_member_accesses_are_refused() {
    for body in [
        "rec_t [1:0] a; initial a.en=1;",
        "rec_t [1:0] a; initial a[1].missing=1;",
        "rec_t [1:0] a; initial a='{'{1,0}};",
        "rec_t [1048575:0] a;",
        "rec_t [1:0][3:0] a;",
    ] {
        let src = format!(
            "module top; typedef struct packed {{logic en; logic [4:0] id;}} rec_t; {body} endmodule"
        );
        let err = compile(&src).expect_err(body).to_string();
        assert!(!err.contains("Internal error"), "{body}: {err}");
    }
}

#[test]
fn a_typed_value_parameter_converts_after_both_overrides_are_bound() {
    let plan = compile(
        "module leaf #(parameter type T=logic, parameter T P='1)();
        T x=P;
        logic [7:0] w=$bits(P);
    endmodule
    module top;
        leaf #(.T(logic[68:0]),.P(4)) a();
        leaf #(.T(bit [7:0])) b();
    endmodule",
    )
    .unwrap();
    assert_eq!(initial(&plan, "a.w"), "01000101");
    assert_eq!(initial(&plan, "a.x"), format!("{}100", "0".repeat(66)));
    assert_eq!(initial(&plan, "b.w"), "00001000");
    assert_eq!(initial(&plan, "b.x"), "11111111");
}

#[test]
fn generated_conditions_compare_the_converted_value_after_type_substitution() {
    let plan = compile(
        "module leaf #(type T=logic[7:0], parameter T P=256)();
            if (P>0) begin : yes T q='1; end
            else begin : no T q='0; end
        endmodule
        module top;
            leaf a();
            leaf #(.T(logic[8:0]), .P(512)) b();
            leaf #(.T(logic[8:0]), .P(513)) c();
            leaf #(.T(logic signed[8:0]), .P(256)) d();
            leaf #(.T(logic[8:0])) e();
        endmodule",
    )
    .unwrap();
    assert_eq!(initial(&plan, "a.no.q"), "00000000");
    assert_eq!(initial(&plan, "b.no.q"), "000000000");
    assert_eq!(initial(&plan, "c.yes.q"), "111111111");
    assert_eq!(initial(&plan, "d.no.q"), "000000000");
    assert_eq!(initial(&plan, "e.yes.q"), "111111111");
}

#[test]
fn forwarded_types_and_genvar_ranges_choose_their_own_generate_branch() {
    let plan = compile(
        "module leaf #(parameter type T=logic[4:0])();
        if($bits(T)>6) begin : wide
            T data='1;
        end else begin : narrow
            T data='0;
        end
    endmodule
    module parent #(type U=int, parameter int W=2)();
        leaf #(.T(U)) forwarded();
        for (genvar i=0;i<W;i++) begin : rows
            leaf #(.T(logic signed [i+5:0])) u();
        end
    endmodule
    module top;
        parent #(.W(3), .U(bit [68:0])) a();
        parent #(.U(logic[0:2]), .W(1)) b();
    endmodule",
    )
    .unwrap();
    assert_eq!(initial(&plan, "a.forwarded.wide.data"), "1".repeat(69));
    assert_eq!(initial(&plan, "b.forwarded.narrow.data"), "000");
    assert_eq!(initial(&plan, "a.rows[0].u.narrow.data"), "000000");
    assert_eq!(initial(&plan, "a.rows[1].u.wide.data"), "1111111");
    assert_eq!(initial(&plan, "a.rows[2].u.wide.data"), "11111111");
    assert!(signal(&plan, "b.rows[0].u.narrow.data").signed);
    assert_eq!(plan.signals.len(), 6);
}

#[test]
fn package_and_local_types_keep_member_layouts_and_enum_identity() {
    let plan = compile(
        "package cfg;
        typedef enum logic [2:0] {IDLE=1,LOST=3'b1zx} state_t;
        typedef struct packed {logic tag; logic[0:1] value;} word_t;
    endpackage
    module cell_t #(type T=logic)(); T data; endmodule
    module top;
        typedef logic signed [1:3] signed_t;
        cell_t #(.T(cfg::word_t)) a();
        cell_t #(.T(cfg::state_t)) b();
        cell_t #(.T(signed_t)) c();
    endmodule",
    )
    .unwrap();
    let a = signal(&plan, "a.data").sv_layout.as_ref().unwrap();
    let b = signal(&plan, "b.data").sv_layout.as_ref().unwrap();
    assert_eq!(a.fields[1].range, Some((0, 1)));
    assert_eq!(b.enumerations[0][1].bits, "1zx");
    let c = signal(&plan, "c.data");
    assert_eq!(c.bounds, Some((1, 3)));
    assert!(c.signed && c.sv_layout.is_none());
}

#[test]
fn required_type_arguments_are_checked_only_on_active_instances() {
    let src = "module leaf #(type T)(); T q; endmodule
        module ctrl #(parameter int ENABLE=1)();
            if (ENABLE) begin : use_it leaf u(); end
        endmodule
        module top;
            ctrl #(.ENABLE(0)) dut();
            if (0) begin : unused leaf skipped(); end
        endmodule";
    compile(src).unwrap();
    let err = compile(&src.replace(".ENABLE(0)", ".ENABLE(1)")).unwrap_err();
    assert!(err.to_string().contains("needs a type"), "{err}");
}

#[test]
fn omitted_required_unknown_and_misplaced_type_arguments_are_rejected() {
    for (args, expected) in [
        ("", "needs a type"),
        ("#(.T())", "needs a type"),
        ("#(.T(no_such_type))", "unknown type"),
        ("#(.T(q))", "unknown type"),
        ("#(.T(7))", "data type"),
        ("#(.T(int),.T(int))", "duplicate"),
        ("#(int,bit)", "value parameter"),
        ("#(byte,1,5)", "too many"),
        ("#(.T(logic[q:0]))", "constant integer"),
    ] {
        let src = format!(
            "module leaf #(type T,parameter int N=1)();T x;endmodule
            module top; int q; leaf {args} u();endmodule"
        );
        let err = compile(&src).unwrap_err().to_string();
        assert!(
            err.to_ascii_lowercase().contains(expected),
            "{src} => {err}"
        );
    }
    for src in [
        "module top #(type T)(); T a; endmodule",
        "module top; localparam type T; endmodule",
        "module top #(parameter type T=logic,parameter T=0)(); endmodule",
        "module leaf #(parameter N=1)(); endmodule module top; leaf #(.N(int)) u();endmodule",
    ] {
        assert!(compile(src).is_err(), "{src}");
    }
}

#[test]
fn named_output_initializers_follow_the_resolved_type() {
    let plan = compile(
        "package data; typedef logic signed [4:0] delta; endpackage
         module leaf #(parameter type T=byte)(output data::delta q=-2, output T count=3);
         endmodule
         module top; leaf #(bit [2:0]) dut(); endmodule",
    )
    .unwrap();
    assert_eq!(initial(&plan, "dut.q"), "11110");
    assert!(signal(&plan, "dut.q").signed);
    assert_eq!(initial(&plan, "dut.count"), "011");
    assert!(signal(&plan, "dut.count").kind.is_two_state());

    for (decl, expected) in [
        ("nettype logic [3:0] value_t", "nettype output"),
        ("nettype real value_t", "nettype output"),
        (
            "typedef enum bit [1:0] {Idle, Ready} value_t",
            "assignment to enum",
        ),
    ] {
        let source = format!(
            "package data; {decl}; endpackage module top(output data::value_t q=2); endmodule"
        );
        let error = compile(&source).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn explicit_port_kinds_survive_named_type_binding() {
    for source in [
        "module top #(type T=logic signed [0:3])(
            input wire T a,b, input var T c,d,
            output var T q=-2, output wire T y, inout tri T z); endmodule",
        "module top(a,b,c,d,q,y,z); typedef logic signed [0:3] T;
            input wire T a,b; input var T c,d;
            output var T q=-2; output wire T y; inout tri T z; endmodule",
        "package p; typedef logic signed [0:3] T; endpackage
            module top import p::*; (input wire p::T a,b, input var T c,d,
            output var p::T q=-2, output wire T y, inout tri T z); endmodule",
    ] {
        let plan = compile(source).unwrap();
        for name in ["a", "b", "c", "d", "q", "y", "z"] {
            let s = signal(&plan, name);
            assert_eq!(s.bounds, Some((0, 3)));
            assert!(s.signed);
            assert_eq!(s.procedurally_assignable, matches!(name, "c" | "d" | "q"));
            assert_eq!(s.input_variable, matches!(name, "c" | "d"));
        }
        assert_eq!(initial(&plan, "q"), "1110");
    }

    let source = "module child #(type T=logic)(inout wand T x); endmodule
        module top; wand x; child u(.*); endmodule";
    compile(source).unwrap();
    assert!(compile(&source.replace("wand x", "wire x")).is_err());
    compile("module top(input wire thermal a); endmodule").unwrap();
}

#[test]
fn explicit_port_kinds_check_the_resolved_data_type_and_ownership() {
    let plan = compile(
        "module leaf #(type T=logic)(output var T q=8'b1x0z1010); endmodule
         module top; leaf #(bit signed [7:0]) a(); leaf #(logic signed [7:0]) b(); endmodule",
    )
    .unwrap();
    assert_eq!(initial(&plan, "a.q"), "10001010");
    assert_eq!(initial(&plan, "b.q"), "1x0z1010");
    for source in [
        "module top #(type T=logic)(input var T a); initial a=1; endmodule",
        "module top #(type T=logic)(output wire T a); initial a=1; endmodule",
        "module top #(type T=logic)(inout var T a); endmodule",
        "module top #(type T=bit)(input wire T a); endmodule",
        "module top #(type T=bit)(output wire T a); endmodule",
        "nettype logic net_t; module top(output var net_t a); endmodule",
        "nettype logic net_t; module top(input wire net_t a); endmodule",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
}

#[test]
fn net_port_kinds_use_active_type_arguments() {
    for kind in ["input wire", "output wire", "inout", "inout wire"] {
        let source = format!(
            "module leaf #(type T=bit)({kind} T a); endmodule
            module top; leaf #(logic [7:0]) u(); endmodule"
        );
        let plan = compile(&source).unwrap();
        assert_eq!(signal(&plan, "u.a").width, 8);
        for actual in ["", "#(bit [7:0])"] {
            let error = compile(&source.replace("#(logic [7:0])", actual)).unwrap_err();
            assert!(error.to_string().contains("four-state"), "{error}");
        }
    }
}

#[test]
fn same_width_record_specializations_retain_their_own_field_conversions() {
    for order in [
        "leaf #(A) a(); leaf #(B) b();",
        "leaf #(B) b(); leaf #(A) a();",
    ] {
        let src = format!(
            "module leaf #(type T=logic[7:0])();
                T x='{{4'bx1z0,4'bx1z0}};
             endmodule
             module top;
                typedef struct {{logic [3:0] hi; bit [3:0] lo;}} A;
                typedef struct {{bit [3:0] hi; logic [3:0] lo;}} B;
                {order}
             endmodule"
        );
        let plan = compile(&src).unwrap();
        assert_eq!(initial(&plan, "a.x"), "x1z00100");
        assert_eq!(initial(&plan, "b.x"), "0100x1z0");
    }
}

#[test]
fn vector_patterns_are_checked_on_the_active_type() {
    let source = r#"module leaf #(type T=logic[7:0])();
        T x='{1,0};
    endmodule
    module top; leaf #(logic [1:0]) u(); endmodule"#;
    let plan = compile(source).unwrap();
    assert_eq!(initial(&plan, "u.x"), "10");
    for instance in ["leaf u()", "leaf #(logic [2:0]) u()"] {
        let invalid = source.replace("leaf #(logic [1:0]) u()", instance);
        let error = compile(&invalid).unwrap_err().to_string();
        assert!(error.contains("assignment pattern needs"), "{error}");
    }
}

#[test]
fn packed_type_arguments_keep_each_axis_and_close_at_the_call_site() {
    let plan = compile(
        "module leaf #(type T=logic [0:1][3:0])();
            T x=T'(8'h3d);
            logic [7:0] width=$bits(T), dims=$dimensions(T), row_width=$bits(x[0]);
         endmodule
         module bank #(parameter int N=2);
            for(genvar i=1;i<=2;i++) begin: g
                leaf #(.T(bit [i:0][0:N-1])) lane();
            end
         endmodule
         module top;
            leaf a();
            leaf #(logic [3:0][1:0]) b();
            bank #(.N(5)) sub();
         endmodule",
    )
    .unwrap();
    for name in ["a", "b"] {
        assert_eq!(initial(&plan, &format!("{name}.x")), "00111101");
        assert_eq!(initial(&plan, &format!("{name}.width")), "00001000");
        assert_eq!(initial(&plan, &format!("{name}.dims")), "00000010");
    }
    assert_eq!(initial(&plan, "a.row_width"), "00000100");
    assert_eq!(initial(&plan, "b.row_width"), "00000010");
    assert_eq!(signal(&plan, "sub.g[1].lane.x").width, 10);
    assert_eq!(signal(&plan, "sub.g[2].lane.x").width, 15);
    assert_eq!(initial(&plan, "sub.g[1].lane.row_width"), "00000101");
}

#[test]
fn packed_members_use_specialized_type_dimensions_and_layout() {
    let source = "module leaf #(type T=logic)();
        typedef struct packed {T x; logic tag;} pair;
        pair p;
        initial p.x[0]='1;
    endmodule
    module top;
        leaf #(logic[1:0][3:0]) a();
        leaf #(logic[2:0][2:0]) b();
    endmodule";
    let plan = compile(source).unwrap();
    for (name, width) in [("a.p", 9), ("b.p", 10)] {
        let p = signal(&plan, name);
        assert_eq!(p.width, width);
        let fields = &p.sv_layout.as_ref().unwrap().fields;
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].offset, 1);
        assert_eq!(fields[0].range, Some((i64::from(width) - 2, 0)));
        assert_eq!(fields[1].offset, 0);
    }
}

#[test]
fn multidimensional_type_arguments_shape_value_parameters_and_local_defaults() {
    let source = "module leaf #(type T=logic, parameter T P='1)();
        localparam T FILL='{default:1};
        logic [7:0] all_bits=P;
        logic [7:0] filled=FILL;
        logic [3:0] first=P[$left(P)];
        logic [3:0] cols=$size(P,2);
    endmodule
    module top;
        leaf #(bit [1:0][3:0]) a();
        leaf #(.P('{1,2,3,0}), .T(logic [0:3][1:0])) b();
    endmodule";
    let plan = compile(source).unwrap();
    for (path, expected) in [
        ("a.all_bits", "11111111"),
        ("a.filled", "00010001"),
        ("a.first", "1111"),
        ("a.cols", "0100"),
        ("b.all_bits", "01101100"),
        ("b.filled", "01010101"),
        ("b.first", "0001"),
        ("b.cols", "0010"),
    ] {
        assert_eq!(initial(&plan, path), expected, "{path}");
    }
}

#[test]
fn packed_type_arguments_reject_invalid_bounds_and_atom_dimensions() {
    for (ty, expected) in [
        ("logic[1:0][q:0]", "constant integer bounds"),
        ("bit[999:0][999:0]", "vector width limit"),
        ("int[2:0][3:0]", "integer atoms"),
    ] {
        let source = format!(
            "module leaf #(type T=logic)(); endmodule
             module top; logic q; leaf #({ty}) u(); endmodule"
        );
        let error = compile(&source).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn selections_are_checked_against_active_type_arguments() {
    let source = "module leaf #(type T=logic)();
        T data;
        initial data[1]='1;
    endmodule
    module top;
        leaf #(bit [2:0][3:0]) a();
        leaf #(logic [0:1]) b();
        if (0) begin: unused leaf no_override(); end
    endmodule";
    let plan = compile(source).unwrap();
    assert_eq!(signal(&plan, "a.data").width, 12);
    assert_eq!(signal(&plan, "b.data").width, 2);

    for actual in ["", "#(logic)"] {
        let bad = source.replace("#(logic [0:1])", actual);
        let error = compile(&bad).unwrap_err().to_string();
        assert!(error.contains("scalar has no bits"), "{error}");
    }
    let bad = source.replace("data[1]", "missing[1]");
    assert!(compile(&bad).unwrap_err().to_string().contains("missing"));
}

#[test]
fn generated_packed_typedefs_keep_their_specialized_shapes() {
    let plan = compile(
        "module leaf #(parameter int N=3);
            typedef bit [1:0][N-1:0] tuple;
            for(genvar i=0;i<2;++i) begin:g
                tuple data='1;
                logic [7:0] w=$bits(data[i]), depth=$dimensions(data);
            end
         endmodule
         module top; leaf a(); leaf #(.N(5)) b(); endmodule",
    )
    .unwrap();
    for i in 0..2 {
        assert_eq!(initial(&plan, &format!("a.g[{i}].data")), "111111");
        assert_eq!(initial(&plan, &format!("b.g[{i}].data")), "1111111111");
        assert_eq!(initial(&plan, &format!("a.g[{i}].w")), "00000011");
        assert_eq!(initial(&plan, &format!("b.g[{i}].w")), "00000101");
        assert_eq!(initial(&plan, &format!("b.g[{i}].depth")), "00000010");
    }
}

#[test]
fn imported_fields_preserve_inner_packed_dimensions() {
    let src = "package p;
        typedef logic [1:0][3:0] lanes;
        typedef struct packed {lanes data;logic valid;} word_t;
    endpackage
    module top; p::word_t q; endmodule";
    let packed = compile(src).unwrap();
    assert_eq!(signal(&packed, "q").width, 9);
    let flat = compile(&src.replace("[1:0][3:0]", "[7:0]")).unwrap();
    assert_eq!(signal(&flat, "q").width, 9);
}

#[test]
fn a_named_data_type_does_not_override_an_explicit_net_kind() {
    let plan = compile(
        "module leaf #(type T=logic)(input wire T a, output wire T b);
        assign b=a;
    endmodule
    module top;
        typedef logic signed [7:0] data_t;
        tri1 data_t a;
        wire data_t b;
        leaf #(.T(data_t)) u(a,b);
    endmodule",
    )
    .unwrap();
    for name in ["a", "b"] {
        let s = signal(&plan, name);
        assert!(
            s.signed && !s.procedurally_assignable && s.width == 8,
            "{name}"
        );
    }
    for decl in [
        "typedef bit [7:0] t; wire t w;",
        "wire unknown_t w;",
        "nettype logic [7:0] t; wire t w;",
        "typedef logic [7:0] t; wire t w; initial w=0;",
    ] {
        assert!(
            compile(&format!("module top; {decl} endmodule")).is_err(),
            "{decl}"
        );
    }
    assert!(
        compile("typedef logic [3:0] t; module top(output wire t w); initial w=0; endmodule")
            .is_err()
    );
}

#[test]
fn record_inputs_keep_their_implicit_storage_but_cannot_use_an_explicit_wire() {
    let source = "typedef struct {real v; logic valid;} sample_t;
        module leaf(input sample_t data, output logic ok);
            assign ok=data.valid;
        endmodule
        module top;
            sample_t x;
            wire ok;
            leaf u(x,ok);
        endmodule";
    compile(source).unwrap();
    assert!(compile(&source.replace("input sample_t", "input wire sample_t")).is_err());
}

#[test]
fn type_overrides_supply_the_context_for_value_patterns() {
    for instance in [
        "leaf #(.T(logic [3:0])) u()",
        "leaf #(.V('{1,0,1,1}),.T(logic [3:0])) u()",
    ] {
        let src = format!(
            "module leaf #(type T=logic[7:0],parameter T V='{{1,0,1,1}})();
                 logic [3:0] result=V;
             endmodule
             module top; {instance}; endmodule"
        );
        assert_eq!(initial(&compile(&src).unwrap(), "u.result"), "1011");
        let wrong = src.replace(".T(logic [3:0])", ".T(logic [2:0])");
        assert!(compile(&wrong).is_err());
    }
}

#[test]
fn equal_width_type_overrides_do_not_share_signed_element_boundaries() {
    let plan = compile(
        "module leaf #(parameter type T=logic,parameter T P='1)();
            logic [7:0] result=P[0];
        endmodule
        module top;
            typedef logic signed [3:0] S;
            typedef logic [3:0] U;
            typedef S [1:0] pair;
            leaf #(.T(pair)) a();
            leaf #(.T(U[1:0])) b();
            leaf #(.T(S[1:0])) c();
        endmodule",
    )
    .unwrap();
    assert_eq!(initial(&plan, "a.result"), "11111111");
    assert_eq!(initial(&plan, "b.result"), "00001111");
    assert_eq!(initial(&plan, "c.result"), "11111111");
}
