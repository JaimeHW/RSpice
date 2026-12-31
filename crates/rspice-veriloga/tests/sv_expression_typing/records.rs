use super::*;

#[test]
fn waveform_layout_tracks_specialized_nested_ranges_and_unreferenced_enum_labels() {
    use rspice_veriloga_runtime::packed_word::PackedKind;
    let source = r#"package fsm;
        typedef enum logic [2:0] {IDLE=1, ACTIVE, ERROR=3'b1xz} state_t;
    endpackage
    module leaf #(parameter W=4)();
        import fsm::state_t;
        typedef struct packed {
            state_t current;
            logic signed [1:W] delta;
            state_t next;
        } parts_t;
        typedef union packed { parts_t fields; logic [W+5:0] raw; } payload_t;
        payload_t data;
        state_t state;
        logic [W+5:0] copy;
        initial begin data.raw='1; copy=data; end
    endmodule
    module m; leaf #(.W(65)) u(); endmodule"#;
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let plan = compiler
        .prepare_testbench_roots(&[("m.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap()
        .digital;
    let signal = |name: &str| plan.signals.iter().find(|s| s.name == name).unwrap();
    let data = signal("u.data");
    assert_eq!(data.width, 71);
    let layout = data.sv_layout.as_ref().unwrap();
    assert_eq!(layout.kind, PackedKind::Union);
    assert_eq!(layout.fields.len(), 5);
    let fields = &layout.fields;
    assert_eq!(fields[0].kind, PackedKind::Struct);
    assert_eq!(fields[1].parent, Some(0));
    assert_eq!(fields[1].offset, 68);
    assert_eq!(fields[1].kind, PackedKind::Enumeration(0));
    assert_eq!(fields[2].name, "delta");
    assert_eq!(fields[2].range, Some((1, 65)));
    assert_eq!(fields[2].offset, 3);
    assert!(fields[2].signed);
    assert_eq!(fields[3].kind, PackedKind::Enumeration(0));
    assert_eq!(fields[3].offset, 0);
    assert_eq!(fields[4].parent, None);
    assert_eq!(fields[4].range, Some((70, 0)));
    assert_eq!(fields[4].offset, 0);
    assert_eq!(layout.enumerations.len(), 1);
    let labels = &layout.enumerations[0];
    assert_eq!(labels.len(), 3);
    assert_eq!(labels[1].bits, "010");
    assert_eq!(labels[2].name, "ERROR");
    assert_eq!(labels[2].bits, "1xz");
    let state = signal("u.state").sv_layout.as_ref().unwrap();
    assert_eq!(state.kind, PackedKind::Enumeration(0));
    assert_eq!(state.enumerations, layout.enumerations);
    assert!(signal("u.copy").sv_layout.is_none());
    assert!(layout.validate(71).is_ok());
    let mut invalid = (**layout).clone();
    invalid.fields[2].offset = 0;
    assert!(invalid.validate(71).is_err());
    let mut invalid = (**layout).clone();
    invalid.enumerations[0][1].bits = "1010".into();
    assert!(invalid.validate(71).is_err());
}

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
fn nested_packed_field_patterns_keep_each_axis_and_coerce_binary_bits() {
    let source = r#"module m;
        typedef struct packed {
            logic [0:1][3:0] data;
            bit [1:3] code;
            logic [0:0] flag;
        } stamp;
        stamp r;
        logic [11:0] named, direct, partial, conditional;
        initial begin
            r='{data:'{1,5},code:'{1,'x,'z},flag:'{1}};
            named=r;
            r.data='{default:9};
            r.code='{1,0,1};
            r.flag='{0};
            direct=r;
            r.data[1]='{0,1,1,0};
            r.data[0]='{default:1};
            partial=r;
            r=1 ? '{'{1,5},'{0,1,0},1} : '0;
            conditional=r;
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["named", "direct", "partial", "conditional"]),
        [
            "000101011001",
            "100110011010",
            "111101101010",
            "000101010101"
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
        (
            "typedef logic [3:0] t; t r; initial r=t'{1,0,1};",
            "needs 4 elements",
        ),
        ("logic [3:0] r; initial r=4'('{1,0,1,1});", "size cast"),
        (
            "typedef struct packed {logic a;} t; t r='{a:'{1}};",
            "single bit",
        ),
        (
            "typedef struct packed {logic [1:0][3:0] a;} t; t r; initial r.a='{4};",
            "needs 2 elements",
        ),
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
            .expect_err("invalid record")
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
fn imported_unpacked_parameter_arrays_size_each_packed_struct_before_indexing() {
    let source = r#"package tables;
  parameter int N=2;
  typedef enum logic [1:0] {OFF, ON, TST} state_t;
  typedef struct packed {logic v; state_t mode; logic [3:0] attr;} cfg_t;
  parameter cfg_t Cfg[N]='{'{v:1, mode:ON, attr:1}, '{mode:TST, attr:'1, v:0}};
  parameter logic [7:0] Addr[5:4]='{8'h24,8'h42};
endpackage
module m;
  import tables::*;
  logic [6:0] first, second;
  logic [7:0] sum, check;
  logic [1:0] state;
  logic [3:0] field;
  logic [2:0] select_bits;
  initial begin
      int i=1, j=0;
      select_bits=0;
      first=Cfg[0];
      second=tables::Cfg[i];
      state=Cfg[0].mode;
      field=tables::Cfg[i].attr;
      select_bits[0]=Cfg[i].mode[j];
      j=4;
      select_bits[1]=Cfg[i].attr[j];
      i=2;
      select_bits[2]=Cfg[i].v;
      sum=Addr[5]+Addr[4];
      check={$bits(Cfg)==14,$size(Cfg)==2,$left(Cfg)==0,$right(Cfg)==1,
             $bits(Cfg[0])==7,$size(Addr)==2,$left(Addr)==5,$right(Addr)==4};
  end
endmodule"#;
    assert_eq!(
        execute(
            source,
            [
                "first",
                "second",
                "state",
                "field",
                "sum",
                "check",
                "select_bits"
            ]
        ),
        [
            "1010001", "0101111", "01", "1111", "01100110", "11111111", "xx0"
        ]
    );
}

#[test]
fn packed_struct_arrays_keep_row_direction_and_dynamic_member_bounds() {
    let source = r#"package p;
  typedef struct packed {logic en; logic [5:3] size; logic [1:0] low;} rec_t;
endpackage
module m;
  import p::*;
  rec_t [4:3] table_a;
  rec_t [3:4] table_b;
  logic [11:0] raw_a, raw_b;
  logic [5:0] selected;
  logic [7:0] check;
  logic [3:0] bad;
  initial begin
      int i=3;
      bad=0;
      table_a='0;
      table_b='0;
      table_a[4].en=1;
      table_a[i].size=5;
      table_a[i].low[0]=1;
      table_b[4].en=1;
      table_b[i].size=5;
      table_b[i].low[0]=1;
      selected={table_a[i].size, table_b[3].size};
      check={$bits(table_a)==12,$bits(table_a[3])==6,$size(table_b)==2,
             $left(table_a)==4,$right(table_b)==4,$left(table_a[i].size)==5,
             $bits(table_b[i].low)==2,table_a[4].en==table_b[4].en};
      i=5;
      table_a[i].size='1;
      bad[3:1]=table_b[i].size;
      bad[0]=table_a[i].en;
      raw_a=table_a;
      raw_b=table_b;
  end
endmodule"#;
    assert_eq!(
        execute(source, ["raw_a", "raw_b", "selected", "check", "bad"]),
        ["100000010101", "010101100000", "101101", "11111111", "xxxx"]
    );
}

#[test]
fn package_routines_size_and_select_nested_records_in_results_arguments_and_locals() {
    let source = r#"package p;
  localparam int W=3;
  typedef struct packed {logic [W-1:0] code; logic valid;} item_t;
  typedef struct packed {logic parity; item_t val;} word_t;
  function automatic word_t make_word(item_t packet);
    word_t result;
    result.val=packet;
    result.val.valid=!packet.valid;
    result.parity=^result.val.code;
    return result;
  endfunction
  function automatic item_t decode(input word_t raw);
    decode=raw.val;
    if (raw.parity !== ^raw.val.code) decode.valid=0;
  endfunction
endpackage
module m;
  import p::*;
  item_t item,replay;
  word_t raw;
  logic [4:0] made;
  logic [3:0] decoded,damaged;
  initial begin
      item=4'b1000;
      raw=make_word(item);
      made=raw;
      decoded=p::decode(raw);
      raw.parity=!raw.parity;
      replay=decode(raw);
      damaged=replay;
  end
endmodule"#;
    assert_eq!(
        execute(source, ["made", "decoded", "damaged"]),
        ["11001", "1001", "1000"]
    );
}

#[test]
fn package_routine_record_fields_retain_enum_identity_and_named_casts() {
    let source = r#"package p;
 typedef enum logic [1:0] {IDLE=0,GO=2} state_t;
 typedef struct packed {logic ok; state_t state;} packet_t;
 function automatic packet_t make(input state_t val);
     packet_t r;
     r.ok=1'b1;
     r.state=val;
     return r;
 endfunction
 function automatic state_t get(packet_t r);
    return r.state;
 endfunction
endpackage
module m;
 import p::*;
 state_t out;
 packet_t r;
 logic [1:0] bits;
 initial begin r=make(GO); out=get(r); bits=out; end
endmodule"#;
    assert_eq!(execute(source, ["bits"]), ["10"]);
    let bad = source.replace("r.state=val", "r.state=2'b10");
    let err = VerilogACompiler::default()
        .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap_err()
        .to_string();
    assert!(err.contains("enum"), "{err}");
    let patterns = r#"package p;
  typedef struct packed { logic flag; logic [1:3] data; } packet_t;
  function automatic packet_t build(input logic [2:0] data);
      packet_t result;
      result='{flag:1'b1,data:data};
      return result;
  endfunction
  function automatic int width(input packet_t obj);
      return $bits(obj.data);
  endfunction
endpackage
module m;
  logic [3:0] made;
  logic [7:0] w;
  initial begin
      made=p::build(5);
      w=p::width(made);
  end
endmodule"#;
    assert_eq!(execute(patterns, ["made", "w"]), ["1101", "00000011"]);
}

#[test]
fn explicit_pattern_types_supply_element_widths_before_the_outer_assignment() {
    let source = r#"package p;
        typedef logic [0:3] nib;
    endpackage
    module m;
        typedef bit [3:0] word_t;
        logic [7:0] direct, wrapped, repeated, builtins;
        initial begin
            direct={p::nib'{1,0,1,1},word_t'{1,'z,'x,0}};
            wrapped=p::nib'('{0,1,0,1});
            repeated=word_t'{2{1,0}};
            builtins=byte'{default:1} & int'('{default:1});
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["direct", "wrapped", "repeated", "builtins"]),
        ["10111000", "00000101", "00001010", "11111111"]
    );
}

#[test]
fn invalid_package_layouts_are_checked_even_if_not_imported() {
    for decl in [
        "typedef union packed {logic [6:0] a; logic [7:0] b;} u;",
        "typedef struct packed {logic a,b;} rec; localparam rec P='{a:1};",
        "typedef struct packed {logic a,b;} rec; localparam rec P[2]='{'{1,0},'{a:1}};",
        "typedef struct packed {logic a,b;} rec; localparam rec P[2]='{'{1,0}};",
        "typedef struct packed {logic a,b;} rec; localparam rec P[0]='{'{1,0}};",
        "typedef struct packed {logic a,b;} rec; function automatic rec f(rec r); return r.missing; endfunction",
        "typedef struct packed {logic a,b;} rec; function automatic rec f(rec r); return r[0].a; endfunction",
        "typedef struct packed {unknown member;} rec;",
        "typedef struct packed {logic [999:0][999:0] big;} rec;",
        "typedef union packed {logic [1:0][3:0] a;logic [8:0] b;} u;",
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

#[test]
fn choices_retain_matching_field_types_and_check_unevaluated_indices() {
    let source = r#"module m;
        typedef struct packed {
            bit signed [7:4] value;
            logic [6:6] one;
            bit [1:0][7:4] rows;
        } packet_t;
        typedef struct {bit signed [7:4] value; logic [6:6] one;} record_t;
        packet_t p, packets[0:1]; record_t r;
        bit signed [7:4] x; logic signed [7:4] y;
        logic [6:6] single; bit [1:0][7:4] rows;
        int i;
        localparam int LEFT=$left(i?p.value:x);
        logic [12:0] checks;
        initial begin
            i=1;
            checks={LEFT===7,$right(i?r.value:x)===4,$left(i?x:packets[i++].value)===7,
                $left(i?p.value:y)===3,$left(i?r.value:y)===3,
                $left(i?~r.value:(i?p.value:x))===7,$left(i?unsigned'(p.value):x)===3,
                $dimensions(i?p.one:r.one)===1,$right(i?r.one:single)===6,
                $dimensions(i?p.rows:rows)===2,$left(i?packets[i++].rows:rows,2)===7,
                $left(i?p.value:r.value)===7,i===1};
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["1111111111111"]);
    let bad = source.replace("packets[i++].value", "packets[missing].value");
    assert!(
        VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .is_err()
    );
}

#[test]
fn named_fields_keep_declared_bounds_and_scalar_rank_in_queries() {
    let source = r#"module m;
        typedef struct packed {
            logic [15:8] f;
            logic signed [-2:2] a;
            logic [3:3] one;
            bit flag;
        } s_t;
        s_t s;
        s_t slots[2];
        localparam LEFT=$left(s.f), RIGHT=$right(s.f);
        logic [9:0] checks;
        int calls, dim;
        function automatic int row(); calls=calls+1; return 0; endfunction
        initial begin
            calls=0; dim=1; checks=0;
            checks[9]=LEFT==15 && RIGHT==8 && $left(s.f)==15 && $right(s.f)==8;
            checks[8]=$size(s.f)==8 && $low(s.f)==8 && $high(s.f)==15 && $increment(s.f)==1;
            checks[7]=$left(s.a,dim)==-2 && $right(s.a,dim)==2 && $increment(s.a)==-1;
            checks[6]=$low(s.a)==-2 && $high(s.a)==2 && $size(s.a)==5;
            checks[5]=$bits(s.a)==5 && $dimensions(s.a)==1 && $unpacked_dimensions(s.a)==0;
            checks[4]=$dimensions(s.flag)==0 && $dimensions(s.one)==1 && $left(s.one)==3;
            checks[3]=$bits(s.f[dim])==1 && $dimensions(s.f[dim])==0;
            checks[2]=$bits(slots[row()].f)==8 && $left(slots[row()].a)==-2;
            checks[1]=$right(slots[row()].one)==3 && $unpacked_dimensions(slots[row()].f)==0;
            checks[0]=calls==0;
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["1111111111"]);
}

#[test]
fn indexed_member_parts_clip_the_read_and_write_in_field_coordinates() {
    let source = r#"module m;
        typedef struct packed {logic [7:0] head; logic [80:16] field; logic [7:0] tail;} packet_t;
        packet_t slots[2];
        integer j;
        int count;
        logic [7:0] saved, word_after, clipped;
        logic [15:0] guards;
        logic [3:0] unknown;
        function automatic int index(); count=count+1; return 69; endfunction
        initial begin
            slots[0]='1; slots[1]='0; count=0;
            slots[1].head=8'h5a; slots[1].tail=8'ha5;
            j=14; slots[1].field[j+:4]=4'b10xz;
            j=82; slots[1].field[j-:4]=4'bzx01;
            clipped={slots[1].field[j-:4],slots[1].field[17:14]};
            slots[1].field[index()+:8]=8'b01zx1001;
            saved=slots[1].field[index()+:8];
            slots[1].field[index()+:8]^=8'hff;
            j='x; slots[1].field[j+:4]='1;
            unknown=slots[1].field[j-:4];
            j=76; word_after=slots[1].field[j-:8];
            guards={slots[1].head,slots[1].tail};
        end
    endmodule"#;
    let [old, new, clipped, guards, unknown, count] = execute(
        source,
        [
            "saved",
            "word_after",
            "clipped",
            "guards",
            "unknown",
            "count",
        ],
    );
    assert_eq!(old, "01zx1001");
    assert_eq!(new, "10xx0110");
    assert_eq!(clipped, "xx0110xx");
    assert_eq!(guards, "0101101010100101");
    assert_eq!(unknown, "xxxx");
    assert_eq!(count, format!("{:032b}", 3));
}

#[test]
fn ascending_member_parts_clip_at_offset_zero_and_wider_than_the_field() {
    let source = r#"module m;
        typedef struct packed {logic [3:0] guard; logic [4:9] data;} r_t;
        r_t r;
        int j;
        logic [7:0] edges, wide_read;
        initial begin
            r='0; r.guard=4'b1010;
            j=2; r.data[j+:4]=4'b0110;
            j=11; r.data[j-:4]=4'b0101;
            edges={r.data[2+:4],r.data[j-:4]};
            j=3; wide_read=r.data[j+:8];
            r.data[3:10]=8'b011z1x01;
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["edges", "wide_read", "r"]),
        ["xx1001xx", "x100001x", "101011z1x0"]
    );
}

#[test]
fn member_subscripts_respect_both_guards_across_a_word() {
    let source = r#"module m;
        typedef struct packed {logic hi; logic [64:0] field; logic lo;} packet_t;
        packet_t pkt;
        integer i;
        logic [6:0] observed;
        initial begin
            pkt='0; observed='0;
            i=64; pkt.field[i]=1; observed[6]=pkt.field[i];
            i=63; pkt.field[i]^=1; observed[5]=pkt.field[i];
            i=-1; pkt.field[i]=1; observed[4]=pkt.field[i];
            i=65; pkt.field[i]=1; observed[3]=pkt.field[i];
            i='x; pkt.field[i]=1; observed[2]=pkt.field[i];
            i='z; pkt.field[i]=1; observed[1]=pkt.field[i];
            pkt.field[65]=1; observed[0]=pkt.field[-1];
        end
    endmodule"#;
    let [observed, pkt] = execute(source, ["observed", "pkt"]);
    assert_eq!(observed, "11xxxxx");
    assert_eq!(pkt, format!("011{}", "0".repeat(64)));
}

#[test]
fn nested_union_member_updates_evaluate_both_subscripts_once() {
    let source = r#"module m;
        typedef struct packed {logic hi; logic [4:9] field; logic lo;} packet_t;
        typedef union packed {packet_t p; logic [7:0] raw;} view_t;
        view_t slots[2];
        int r, c;
        logic [7:0] before_write, after_write, calls;
        logic [2:0] observed;
        function automatic int row(); r=r+1; return 1; endfunction
        function automatic int col(); c=c+1; return 4; endfunction
        initial begin
            r=0; c=0; slots[0]='1; slots[1]='0; observed='0;
            slots[row()].p.field[col()]^=1;
            before_write=slots[1].raw;
            observed[2]=slots[row()].p.field[col()];
            slots[r-1].p.field[c+7]=1;
            slots[r-1].p.field[c+8]=1;
            slots[r-1].p.field[c+1]=1;
            observed[1]=slots[r-1].p.field[c+8];
            observed[0]=slots[r-1].p.field[c+1];
            after_write=slots[1].raw; calls={r[3:0],c[3:0]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["before_write", "after_write", "observed", "calls"]),
        ["01000000", "01000010", "1xx", "00100010"]
    );
}

#[test]
fn signed_member_updates_and_inout_keep_the_element_type_and_capture_indices_once() {
    let source = r#"module m;
        typedef struct packed {logic tag; logic signed [3:0] delta;} pair_t;
        pair_t slots[2];
        logic [7:0] pre, old, arg, saved, calls;
        function automatic int pick();
            calls=calls+1;
            return 1;
        endfunction
        function automatic logic [7:0] bump(inout logic signed [7:0] value);
            bump=value;
            value=value+2;
        endfunction
        initial begin
            calls=0; slots[1]='0; slots[1].delta=-3;
            pre=++slots[pick()].delta;
            old=slots[pick()].delta++;
            arg=bump(slots[pick()].delta);
            saved=slots[1].delta;
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["pre", "old", "arg", "saved", "calls"]),
        ["11111110", "11111110", "11111111", "00000001", "00000011"]
    );
}

#[test]
fn output_copies_and_steps_keep_member_state_conversions() {
    let source = r#"module m;
        typedef struct packed {bit signed [0:3] field;} inner_t;
        typedef struct packed {logic tag; inner_t data;} packet_t;
        typedef struct {logic tag; bit signed [3:0] field;} record_t;
        packet_t pkt;
        record_t rec;
        logic [7:0] pre, packed_value, record_value;
        logic old;
        task automatic put(output logic [3:0] value);
            value=4'b1xz1;
        endtask
        initial begin
            pkt='x; rec='{1'b0,4'b0000};
            pre=++pkt.data.field;
            put(pkt.data.field);
            packed_value=pkt.data.field;
            old=pkt.data.field[1]++;
            put(rec.field);
            record_value=rec.field;
            rec.field++;
            rec.field+=1;
        end
    endmodule"#;
    assert_eq!(
        execute(
            source,
            ["pre", "packed_value", "record_value", "old", "pkt", "rec"]
        ),
        ["00000001", "11111001", "11111001", "0", "x1101", "01011"]
    );
}

#[test]
fn real_member_steps_and_copy_back_convert_only_at_the_record_boundary() {
    let source = r#"module m;
        typedef struct {logic tag; real v; logic signed [3:0] d;} pair_t;
        pair_t q;
        logic [63:0] old, updated, copied, converted;
        logic [7:0] arg, signed_field;
        logic tag;
        task automatic bump(inout real n); n=n+4.0; endtask
        task automatic to_field(output real n); n=-2.5; endtask
        function automatic logic [7:0] shift(inout logic signed [7:0] n);
            shift=n; n=n-4;
        endfunction
        initial begin
            q='{1'b1,-3.5,4'd2};
            old=$realtobits(q.v++);
            updated=$realtobits(++q.v);
            bump(q.v);
            copied=$realtobits(q.v);
            arg=shift(q.v);
            converted=$realtobits(q.v);
            to_field(q.d); signed_field=q.d;
            tag=q.tag;
        end
    endmodule"#;
    let [old, updated, copied, converted, arg, signed_field, tag] = execute(
        source,
        [
            "old",
            "updated",
            "copied",
            "converted",
            "arg",
            "signed_field",
            "tag",
        ],
    );
    let bits = |n: f64| format!("{:064b}", n.to_bits());
    assert_eq!(
        [old, updated, copied, converted],
        [-3.5, -1.5, 2.5, -1.0].map(bits)
    );
    assert_eq!([arg, signed_field, tag], ["00000011", "11111101", "1"]);
}

#[test]
fn record_patterns_use_member_types_even_with_a_packed_storage_range() {
    let source = r#"module m;
        typedef struct {real voltage; logic [1:0] state; bit valid;} sample_t;
        nettype sample_t bus_t;
        bus_t a='{valid:1'bz, voltage:1.25, state:2'bxz}, b, c;
        assign b='{-0.5,2'b10,1};
        if (1) begin : gen
            assign c=sample_t'{voltage:1.75, state:2'b01, valid:1};
        end
        logic [3:0] v='{1,0,1,1};
    endmodule"#;
    let plan = VerilogACompiler::default()
        .prepare_testbench_roots(&[("m.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap()
        .digital;
    for name in ["a", "b", "c"] {
        let net = plan.signals.iter().find(|s| s.name == name).unwrap();
        let layout = net.sv_layout.as_ref().unwrap();
        assert_eq!(layout.fields.len(), 3);
        assert!(layout.validate(67).is_ok());
    }
    let v = plan.signals.iter().find(|s| s.name == "v").unwrap();
    assert!(
        matches!(&v.initial_value, Some(DigitalInitialValue::FourState(x)) if x.spelling()=="1011")
    );
}

#[test]
fn whole_record_queries_do_not_expose_the_private_storage_vector() {
    let src = r#"module m;
        typedef struct {logic [3:0] tag; bit [64:0] data;} word_t;
        word_t q;
        localparam N=$bits(q);
        logic [7:0] object_size, type_size;
        initial begin object_size=N; type_size=$bits(word_t); end
    endmodule"#;
    assert_eq!(execute(src, ["object_size", "type_size"]), ["01000101"; 2]);
    for query in [
        "$dimensions(word_t)",
        "$size(q)",
        "$bits(mixed_t)",
        "$bits(v)",
        "$dimensions(v.x)",
    ] {
        let source = format!(
            "module m;
            typedef struct {{logic flag;}} word_t; word_t q;
            typedef struct {{logic flag;real x;}} mixed_t; mixed_t v;
            logic [7:0] w; initial w={query}; endmodule"
        );
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{query}"
        );
    }
}

#[test]
fn unpacked_member_queries_retain_declared_indices_and_singleton_axes() {
    let src = r#"module m;
        typedef struct {logic flag; logic signed [6:3] d; bit [-4:-1] b; logic [5:5] single; real r;} record_t;
        record_t q;
        logic [7:0] left, right, low, step, single, ranks, size, bits;
        localparam L=$right(q.d);
        integer dim;
        initial begin
            dim=1;
            left=$left(q.d,dim++);
            right=L;
            low=$low(q.b);
            step=$increment(q.b);
            single=$left(q.single);
            ranks=$dimensions(q.flag)+2*$dimensions(q.single);
            size=$size(q.b,dim);
            bits=$bits(q.d)+$bits(q.r);
        end
    endmodule"#;
    assert_eq!(
        execute(
            src,
            [
                "left", "right", "low", "step", "single", "ranks", "size", "bits"
            ]
        ),
        [
            "00000110", "00000011", "11111100", "11111111", "00000101", "00000010", "xxxxxxxx",
            "01000100"
        ]
    );
}

#[test]
fn unpacked_integral_members_round_real_assignments_at_the_declared_width() {
    let source = r#"module m;
        typedef struct {logic h; logic signed [39:0] narrow; bit signed [79:0] wide; logic l;} t;
        t q;
        logic [39:0] narrow;
        logic [79:0] positive, negative;
        logic [7:0] half, sum, binary;
        logic [1:0] tag;
        initial begin
            q='{1'b1,-2147483648.5,36893488147419103232.0,1'b0};
            narrow=q.narrow; positive=q.wide;
            q.wide=-18446744073709555712.0; negative=q.wide;
            q.narrow=-0.5; half=q.narrow;
            q.narrow+=3.5; sum=q.narrow;
            q.wide=4'sb1x1z; binary=q.wide;
            tag={q.h,q.l};
        end
    endmodule"#;
    let [narrow, positive, negative, half, sum, binary, tag] = execute(
        source,
        [
            "narrow", "positive", "negative", "half", "sum", "binary", "tag",
        ],
    );
    assert_eq!(narrow, format!("{:040b}", (1u64 << 40) - 2_147_483_649));
    assert_eq!(positive, format!("{:080b}", 1u128 << 65));
    assert_eq!(
        negative,
        format!("{:080b}", (1u128 << 80) - (1u128 << 64) - 4096)
    );
    assert_eq!(
        [half, sum, binary, tag],
        ["11111111", "00000011", "11111010", "10"]
    );
}

#[test]
fn real_member_storage_is_hidden_from_concatenations_and_explicit_conversions() {
    for statement in [
        "put({q.v,q.tag});",
        "put({q.tag,{q.v}});",
        "{q.v,q.tag}='0;",
        "bits={q.v,q.tag};",
        "put($bitstoreal(bits[63:0]));",
    ] {
        let src = format!(
            "module m; typedef struct {{logic tag; real v;}} t;
            t q; logic [64:0] bits; task automatic put(output logic [64:0] arg); arg=2; endtask
            initial begin {statement} end endmodule"
        );
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), src)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{statement}"
        );
    }
}

#[test]
fn explicit_casts_of_members_still_cannot_be_written() {
    for statement in ["v=++signed'(q.d);", "put(bit'(q.d));", "put(4'(q.d));"] {
        let src = format!(
            "module m; typedef struct packed {{logic signed [3:0] d;}} t;
            t q; logic[3:0] v; task automatic put(output logic[3:0] arg); arg=2; endtask
            initial begin {statement} end endmodule"
        );
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), src)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{statement}"
        );
    }
}

#[test]
fn two_state_member_bit_selects_convert_on_read_and_write() {
    let source = r#"module m;
        typedef struct packed {logic hi; bit [7:4] field; logic lo;} packet_t;
        packet_t pkt;
        integer i;
        logic [2:0] observed;
        initial begin
            pkt='x; observed='0;
            i=7; observed[2]=pkt.field[i]; pkt.field[i]^=1;
            i=4; pkt.field[i]='z; observed[1]=pkt.field[i];
            i=3; pkt.field[i]=1; observed[0]=pkt.field[i];
        end
    endmodule"#;
    assert_eq!(execute(source, ["observed", "pkt"]), ["000", "x1xx0x"]);
}

#[test]
fn packed_array_members_retain_declared_dimensions_and_element_signs() {
    let source = r#"package cells;
        localparam K=4;
        typedef logic signed [K-1:0] word_t;
    endpackage
    package memory;
        localparam K=3;
        typedef struct packed {
            cells::word_t [K-1:0] data;
            logic signed [1:0][3:0] raw;
            logic [2:3][7:4][3:1] cube;
            logic valid;
        } packet_t;
    endpackage
    module m;
        memory::packet_t p;
        int i,j;
        logic [11:0] checks;
        initial begin
            p='0; i=2; j=6;
            p.data[i]=4'hf; p.raw[1]=4'hf;
            p.cube[3][j][3:2]=2'b11; p.cube[i][5]=3'b100;
            checks={
                $bits(p)==45, $size(p.data)==3, $size(p.data,2)==4,
                p.data[i]<0, p.raw[1]>0, p.raw<0, $bits(p.cube[3][4])==3,
                $dimensions(p.cube)==3, $left(p.cube)==2,
                $left(p.cube[i])==7, $right(p.cube[i][j])==1,
                p.cube==24'h020180};
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["111111111111"]);
}

#[test]
fn packed_array_member_selections_clip_without_touching_adjacent_fields() {
    let source = r#"module m;
        typedef struct packed {
            logic [3:0] head;
            logic [1:0][3:0] lanes;
            logic [3:0] tail;
        } word_t;
        word_t slots[2];
        integer r, c;
        logic [7:0] high, unknown;
        logic [2:0] inner;
        logic [15:0] data, untouched;
        initial begin
            slots[0]='1; slots[1]='{head:9, lanes:8'h12, tail:8};
            r=0; c=2;
            slots[1].lanes[r]=4'hf;
            slots[1].lanes[r][c+:3]='0;
            inner=slots[1].lanes[r][c+:3];
            r=1; slots[1].lanes[r+:2]=8'hde;
            high=slots[1].lanes[r+:2];
            r=-1; slots[1].lanes[r]='0;
            r=2; slots[1].lanes[r]='1;
            r='x; slots[1].lanes[r][c]='1;
            unknown={slots[1].lanes[r],slots[1].lanes[-1]};
            data=slots[1]; untouched=slots[0];
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["data", "untouched", "inner", "high", "unknown"]),
        [
            "1001111000111000",
            "1111111111111111",
            "x00",
            "xxxx1110",
            "xxxxxxxx"
        ]
    );
}

#[test]
fn packed_part_queries_retain_the_sliced_axis_and_unevaluated_indices() {
    let source = r#"module m;
        typedef struct packed {logic [2:5][7:5] a; logic [5:2][1:0] b;} t;
        t p;
        logic [3:0][6:2][3:0] data;
        int calls;
        function automatic int index(); calls=calls+1; return 3; endfunction
        localparam W=$size(p.a[3:4]), D=$dimensions(p.b[3+:2]), L=$left(p.b[3+:2]);
        logic [11:0] checks;
        initial begin
            calls=0;
            checks={
                W==2, D==2, L==4, $right(p.b[3+:2])==3, $left(p.a[3:4])==3,
                $size(p.a[3:4],2)==3, $left(p.b[index()+:2])==3,
                $right(p.b[index()-:2])==4, $dimensions(data[0][4:3])==2,
                $left(data[0][4:3],2)==3, $size(data[0][index()+:3])==3, calls==0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["111111111111"]);
}

#[test]
fn anonymous_packed_structs_and_unions_resolve_nested_named_members() {
    let source = r#"module m;
        typedef enum bit [15:0] {IDLE,RUN} state_t;
        struct packed {
            struct packed {
                union packed {logic [31:0] word; logic [7:0][3:0] lanes;} data;
                state_t state;
            } payload;
            int counter;
        } packet, copy;
        logic [6:0] checks;
        initial begin
            packet='0; copy='x;
            packet.payload.data.lanes[2]=4'bz1x0;
            packet.payload.state=RUN;
            copy.payload=packet.payload;
            checks={
                $bits(packet)==80, $bits(packet.payload)==48,
                $bits(packet.payload.data)==32, $bits(packet.payload.state)==16,
                $bits(packet.payload.data.lanes[1:0])==8,
                copy.payload.state==RUN, copy.payload.data.word[11:8]===4'bz1x0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["1111111"]);
}

#[test]
fn excessive_inline_packed_nesting_stops_in_the_parser() {
    let src = format!(
        "module m; {} logic bit_value; {} endmodule",
        "struct packed {".repeat(64),
        "} inner;".repeat(64),
    );
    let err = VerilogACompiler::default()
        .prepare_testbench_roots(&[("deep.sv".into(), src)], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap_err()
        .to_string();
    assert!(err.contains("aggregate nesting"), "{err}");
}
