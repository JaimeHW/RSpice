use super::*;

#[test]
fn struct_patterns_size_each_field_and_keep_the_whole_vector_four_state() {
    let source = r#"module m;
    typedef struct packed {
        logic signed [3:0] delta;
        bit [2:0] tag;
        logic stop;
    } status_t;
    status_t status;
    logic [7:0] named, extended, defaults, positional, full;
    logic [2:0] binary;
    initial begin
        status='{stop:1, tag:3'b1zx, delta:-3};
        named=status;
        extended=status.delta;
        status='{delta:2, default:'1};
        defaults=status;
        status='{-1,2,1'bz};
        positional=status;
        status='x;
        full=status;
        binary=status.tag;
    end
endmodule"#;
    assert_eq!(
        execute(
            source,
            [
                "named",
                "extended",
                "defaults",
                "positional",
                "full",
                "binary"
            ]
        ),
        [
            "11011001", "11111101", "00101111", "1111010z", "xxxxxxxx", "000"
        ]
    );
}
#[test]
fn packed_union_members_are_views_of_one_four_state_object() {
    let source = r#"package bus;
    typedef struct packed {
        logic signed [3:0] delta;
        logic [0:3] flags;
    } parts_t;
    typedef union packed {
        parts_t fields;
        logic [7:0] raw;
    } payload_t;
endpackage
module m;
    bus::payload_t data;
    logic [7:0] first, extended, second;
    logic [2:0] sub;
    initial begin
        data.raw=8'b101001xz;
        first=data.fields;
        sub=data.fields.flags[1:3];
        extended=data.fields.delta;
        data.fields.flags[0]=1;
        data.fields.delta[3:2]=2'b01;
        second=data.raw;
    end
endmodule"#;
    assert_eq!(
        execute(source, ["first", "extended", "second", "sub"]),
        ["101001xz", "11111010", "011011xz", "1xz"]
    );
}
#[test]
fn struct_layout_is_specialized_before_slicing_an_instance() {
    let source = r#"module leaf #(parameter int W=4)();
    typedef struct packed { logic carry; logic [W-1:0] word; } packet_t;
    packet_t data='{carry:1'b1,word:'0};
    logic [W:0] result;
    initial begin data.word='1; data.carry=0; result=data; end
endmodule
module m; leaf #(.W(65)) u(); endmodule"#;
    assert_eq!(
        execute(source, ["u.result"]),
        [format!("0{}", "1".repeat(65))]
    );
}
#[test]
fn package_constant_arrays_of_structs_keep_order_beyond_two_words() {
    let source = r#"package init_values;
    typedef struct packed { int unsigned a, b; } pair_t;
    localparam pair_t [2:0] EXAMPLES = '{
        '{a:32'd12, b:32'd13},
        '{b:32'd15, a:32'd14},
        '{a:32'd16, b:32'd17}
    };
endpackage
module m;
    logic [191:0] flat;
    initial flat=init_values::EXAMPLES;
endmodule"#;
    let expected: String = (12..=17).map(|v| format!("{v:032b}")).collect();
    assert_eq!(execute(source, ["flat"]), [expected]);
}
#[test]
fn named_struct_parameters_support_member_reads_and_initialization() {
    let source = r#"module m;
   typedef struct packed {logic [3:0] hi; logic [3:0] lo;} byte_t;
   localparam byte_t RESET='{lo:1, hi:12};
   byte_t sig=RESET;
   logic [3:0] saved;
   initial begin
       saved=RESET.hi;
       sig.lo=4'ha;
   end
endmodule"#;
    assert_eq!(execute(source, ["saved", "sig"]), ["1100", "11001010"]);
}

#[test]
fn malformed_record_declarations_and_patterns_are_rejected() {
    for (decl, message) in [
        ("logic[3:0] q; initial q='{x:2};", "struct destination"),
        ("localparam logic[3:0] X='{y:1};", "struct destination"),
        ("logic [7:0] plain='{field:1};", "struct destination"),
        ("typedef struct packed {logic a,a;} t;", "duplicate"),
        ("typedef union packed {int a; logic b;} t;", "width"),
        (
            "typedef struct packed {bit a,b;} t; t r='{a:1,a:2};",
            "duplicate",
        ),
        ("typedef struct packed {bit a,b;} t; t r='{a:1};", "missing"),
        (
            "typedef struct packed {bit a,b;} t; t r='{d:0,default:1};",
            "unknown",
        ),
        (
            "typedef struct packed {bit a,b;} t; t r; initial r.d=1;",
            "no packed member",
        ),
    ] {
        let source = format!("module m; {decl} endmodule");
        let error = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .err()
            .expect("invalid record")
            .to_string();
        assert!(error.contains(message), "{decl}: {error}");
    }
}

#[test]
fn scoped_parameter_rows_and_typed_patterns_keep_declared_index_order() {
    let source = r#"package sp;
        typedef struct packed {logic [2:0] id; logic enable;} rec_t;
        localparam rec_t [5:6] TABLE='{'{id:1,enable:0},'{id:6,enable:1}};
    endpackage
    module m;
        logic [3:0] left, right, cast_value;
        logic [2:0] first;
        initial begin
            left=sp::TABLE[5];
            right=sp::TABLE[6];
            first=sp::TABLE[5].id;
            cast_value=sp::rec_t'{enable:1,id:4};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["left", "right", "first", "cast_value"]),
        ["0010", "1101", "001", "1001"]
    );
}

#[test]
fn invalid_package_layouts_are_checked_even_if_not_imported() {
    for decl in [
        "typedef union packed {logic [6:0] a; logic [7:0] b;} u;",
        "typedef struct packed {logic a,b;} rec; localparam rec P='{a:1};",
        "typedef struct packed {unknown member;} rec;",
    ] {
        let source = format!("package p; {decl} endpackage module m; endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{decl}"
        );
    }
}
