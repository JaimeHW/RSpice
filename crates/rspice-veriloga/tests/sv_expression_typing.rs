//! IEEE 1800-2017 11.6–11.8. Compare independently specified bit strings
//! with typed local parameters, live signals and function results.
#[path = "sv_expression_typing/arguments.rs"]
mod arguments;
#[path = "sv_expression_typing/packages.rs"]
mod packages;
#[path = "sv_expression_typing/packed_dimensions.rs"]
mod packed_dimensions;
#[path = "sv_expression_typing/queries.rs"]
mod queries;
#[path = "sv_expression_typing/records.rs"]
mod records;
#[path = "sv_expression_typing/shortreal.rs"]
mod shortreal;
#[path = "sv_expression_typing/updates.rs"]
mod updates;

use rspice_veriloga::{
    CompilerOptions, VerilogACompiler,
    ast::SourceLanguage::SystemVerilog,
    canonical_ir::{
        DigitalClock,
        digital::{DigitalInitialValue, DigitalProcessKind},
        digital_eval::{
            DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalProcessOutcome,
            DigitalRealDrive, start,
        },
        digital_value::FourStateValue,
        ids::{DigitalAnalogProbeId, DigitalSignalId},
    },
};

// An unwritten signal must never satisfy an all-X expectation.
struct Signals(Vec<Option<FourStateValue>>);

impl DigitalEnvironment for Signals {
    fn read_clock(&self) -> Option<DigitalClock> {
        None
    }
    fn read_signal(&self, id: DigitalSignalId) -> Option<FourStateValue> {
        self.0[usize::from(id)].clone()
    }
    fn write_signal(&mut self, id: DigitalSignalId, value: FourStateValue) {
        self.0[usize::from(id)] = Some(value);
    }
    fn defer_update(&mut self, _: DigitalDeferredUpdate) {
        unreachable!()
    }
    fn drive_signal(&mut self, _: DigitalDrive) {
        unreachable!()
    }
    fn write_real_signal(&mut self, _: DigitalSignalId, _: f64) {
        unreachable!()
    }
    fn read_real_signal(&self, _: DigitalSignalId) -> Option<f64> {
        None
    }
    fn read_analog_potential(&self, _: DigitalAnalogProbeId) -> Option<f64> {
        None
    }
    fn drive_real_signal(&mut self, _: DigitalRealDrive) {
        unreachable!()
    }
}

fn check(lhs: &str, rhs: &str, expression: &str, expected: &str) {
    // Operands have the declared width and sign of their binary literals.
    let range = |value: &str| {
        let (width, digits) = value.split_once('\'').unwrap();
        let sign = if digits.starts_with('s') {
            "signed "
        } else {
            ""
        };
        format!("{sign}[{}:0]", width.parse::<usize>().unwrap() - 1)
    };
    let (left, right) = (range(lhs), range(rhs));
    let result = format!("[{}:0]", expected.len() - 1);
    let rewrite = |l: &str, r: &str| expression.replace("lhs", l).replace("rhs", r);
    let folded = rewrite("L", "R");
    let function = rewrite("a", "b");
    let source = format!(
        "module m;
        localparam {left} L={lhs};
        localparam {right} R={rhs};
        function {result} calc(input {left} a, input {right} b);
            calc = {function};
        endfunction
        localparam {result} FOLDED={folded};
        localparam {result} BY_FN=calc(L,R);
        logic {result} initialized={folded};
        logic {left} lhs;
        reg {right} rhs;
        logic {result} constant_result, constant_call, live, called;
        initial begin
            lhs={lhs}; rhs={rhs};
            constant_result=FOLDED; constant_call=BY_FN;
            live={expression}; called=calc(lhs,rhs);
        end endmodule"
    );
    let outputs = [
        "constant_result",
        "constant_call",
        "initialized",
        "live",
        "called",
    ];
    assert_eq!(execute(&source, outputs), [expected; 5], "{source}");
}

fn execute<const N: usize>(source: &str, outputs: [&str; N]) -> [String; N] {
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let plan = compiler
        .prepare_testbench_roots(&[("m.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap_or_else(|error| panic!("{error}\n{source}"))
        .digital;
    let mut signals = Signals(
        plan.signals
            .iter()
            .map(|s| match &s.initial_value {
                Some(DigitalInitialValue::FourState(value)) => Some(value.clone()),
                _ => None,
            })
            .collect(),
    );
    let (startup, procedures): (Vec<_>, Vec<_>) = plan
        .processes
        .iter()
        .partition(|p| p.kind == DigitalProcessKind::StaticInitializer);
    for process in startup {
        assert!(matches!(
            start(&plan, process, &mut signals).unwrap(),
            DigitalProcessOutcome::Finished
        ));
    }
    assert_eq!(procedures.len(), 1);
    assert!(matches!(
        start(&plan, procedures[0], &mut signals).unwrap(),
        DigitalProcessOutcome::Finished
    ));
    outputs.map(|name| {
        let id = plan.signals.iter().find(|s| s.name == name).unwrap().id;
        signals.0[usize::from(id)]
            .as_ref()
            .unwrap_or_else(|| panic!("{name} was not written"))
            .spelling()
    })
}

const WIDTHS: [usize; 11] = [1, 7, 8, 31, 32, 33, 53, 63, 64, 65, 129];

#[test]
fn for_variables_require_a_data_type_even_with_var() {
    for decl in ["var logic [3:0]", "var idx_t", "idx_t", "var reg [3:0]"] {
        let source = format!(
            "module m;
             typedef logic [3:0] nibble_t;
             typedef nibble_t idx_t;
             var [7:0] observed;
             if (1) begin : g
                 initial begin
                     observed=0;
                     for ({decl} k=0; k<2; k++)
                         observed={{observed[3:0], k}};
                 end
             end
             endmodule"
        );
        assert_eq!(execute(&source, ["observed"]), ["00000001"], "{decl}");
    }
    for decl in ["var", "var [3:0]", "var signed", "int j=1, var [3:0]"] {
        let source = format!("module m; initial for({decl} k=0; k<2; k++); endmodule");
        let error = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("explicit data type") && error.contains("for loop"),
            "{decl}: {error}"
        );
    }
}

#[test]
fn widening_non_ansi_outputs_uses_signing_from_either_declaration() {
    for declarations in [
        "output signed x; output y,z; reg x,z; reg signed y;",
        "reg x,z; reg signed y; output signed x; output y,z;",
    ] {
        let source = format!(
            "module m(x,y,z);
             {declarations}
             logic [1:0] a,b,c;
             initial begin x=1; y=1; z=1; a=x; b=y; c=z; end
             endmodule"
        );
        assert_eq!(execute(&source, ["a", "b", "c"]), ["11", "11", "01"]);
    }
}

#[test]
fn hierarchical_reads_keep_the_merged_output_sign() {
    let source = "module child(x,y,z);
        output signed x;
        output y,z;
        reg x=1'b1, z=1'b1;
        reg signed y=1'b1;
    endmodule
    module m;
        child u();
        logic [1:0] a,b,c;
        initial begin a=u.x; b=u.y; c=u.z; end
    endmodule";
    assert_eq!(execute(source, ["a", "b", "c"]), ["11", "11", "01"]);
}

#[test]
fn specialized_child_keeps_the_operand_types_and_product_width() {
    let source = "module leaf #(parameter W=4) ();
        logic signed [W-1:0] a;
        reg [W-1:0] b;
        logic [2*W-1:0] product;
        logic [1:0] negative;
        initial begin
            a=-2; b=131;
            product=a*b;
            negative={a<0,b<0};
        end endmodule
        module m; leaf #(.W(8)) u(); endmodule";
    assert_eq!(
        execute(source, ["u.a", "u.b", "u.product", "u.negative"]),
        ["11111110", "10000011", "1000000111111010", "10"]
    );
}

#[test]
fn signed_widening_copies_both_planes_across_word_boundaries() {
    for sign in ['0', '1', 'x', 'z'] {
        let source = format!(
            "module m;
            logic signed [4:0] a;
            logic signed [64:0] b;
            logic [128:0] c;
            initial begin a=5'b{sign}01xz; b=a; c=b; end
            endmodule"
        );
        let [b, c] = execute(&source, ["b", "c"]);
        let expected = |n| format!("{}01xz", sign.to_string().repeat(n));
        assert_eq!(b, expected(61));
        assert_eq!(c, expected(125));
    }
}

#[test]
fn wide_replication_reuses_the_sampled_pattern_including_unknowns() {
    let source = "module m;
        logic [3:0] calls;
        logic [131:0] y;
        logic [128:0] z;
        function automatic logic [1:0] sample_val(input logic [1:0] a);
            calls++;
            sample_val=a;
        endfunction
        initial begin
            calls=0;
            y={33{sample_val(2'b01),sample_val(2'bxz)}};
            z={{0{sample_val(2'b00)}},{129{1'bz}}};
        end
        endmodule";
    let [calls, y, z] = execute(source, ["calls", "y", "z"]);
    assert_eq!(calls, "0011");
    assert_eq!(y, "01xz".repeat(33));
    assert_eq!(z, "z".repeat(129));
}

#[test]
fn signed_returns_extend_after_truncation_and_reals_round_once() {
    let source = "module m;
        function signed [6:0] f(input integer n);
            f = n * 2;
        endfunction
        localparam integer N = -2;
        localparam integer CMP = N < 0;
        localparam [15:0] RETURNED = f(N);
        integer x;
        reg [15:0] folded, live;
        logic [7:0] flag, from_real = -2.5, mixed;
        initial begin
            x=N; folded=RETURNED; live=f(x);
            flag=CMP; mixed=x + 0.5;
        end endmodule";
    // The result -4 first occupies seven bits. Conversion to an unsigned
    // destination sign-extends it. -2.5 and -1.5 round away from zero.
    assert_eq!(
        execute(source, ["folded", "live", "flag", "from_real", "mixed"]),
        [
            "1111111111111100",
            "1111111111111100",
            "00000001",
            "11111101",
            "11111110"
        ]
    );
}

#[test]
fn signedness_is_determined_by_the_operands_before_extension() {
    // Mixed signs zero-extend both operands. 254 * 131 = 33274.
    check("8'shfe", "8'h83", "lhs * rhs", "1000000111111010");
    check("8'shfe", "8'sh83", "lhs * rhs", "0000000011111010");
    check("8'shfe", "8'h83", "lhs < rhs", "0");
    check("8'shfe", "8'h83", "lhs > rhs", "1");
    check("8'shfe", "8'h83", "lhs * $signed(rhs)", "0000000011111010");
    check("8'sh80", "8'h7f", "lhs < rhs", "0");
    check("8'sh80", "8'h7f", "lhs < $signed(rhs)", "1");
}

#[test]
fn context_reaches_carries_and_left_shift_operands() {
    for width in WIDTHS {
        let ones = format!("{width}'b{}", "1".repeat(width));
        let carry = format!("1{}", "0".repeat(width));
        check(&ones, "1'b1", "lhs + rhs", &carry);
        check(
            &format!("{width}'b1{}", "0".repeat(width - 1)),
            "1'b1",
            "lhs << rhs",
            &carry,
        );
        if width >= 3 {
            // An unsigned multiplier makes 3 * (2^(W-1) + 1) a positive
            // W+1 bit value. The odd low bit detects rounding via binary64.
            let distant = format!("{width}'sb1{}1", "0".repeat(width - 2));
            check(
                &distant,
                "2'b11",
                "lhs * rhs",
                &format!("11{}11", "0".repeat(width - 3)),
            );
            check(
                &distant,
                "1'b0",
                "lhs",
                &format!("{}1", "0".repeat(width - 2)),
            );
        }
    }
}

#[test]
fn arithmetic_shift_uses_the_left_sign_and_a_self_determined_count() {
    for width in WIDTHS {
        let negative = format!("{width}'sb{}", "1".repeat(width));
        check(&negative, "8'd200", "lhs >>> rhs", &"1".repeat(width + 1));
        check(&negative, "8'd200", "lhs >> rhs", &"0".repeat(width + 1));
    }
}

#[test]
fn fills_and_concatenations_receive_different_contexts() {
    for width in WIDTHS {
        check("1'b0", "1'b1", "'1", &"1".repeat(width));
        check("1'b0", "1'b1", "'z", &"z".repeat(width));
        check("1'b0", "1'b1", "'x", &"x".repeat(width));
        check("1'b1", "1'b1", "lhs & '0", &"0".repeat(width));
        check(
            "1'b0",
            "1'b1",
            "{lhs,'1}",
            &format!("{}1", "0".repeat(width - 1)),
        );
    }
}

#[test]
fn unknowns_merge_equal_bits_and_case_equality_distinguishes_z() {
    // IEEE 1800-2017 Table 11-20. Two Z bits merge to X.
    check("4'b1x0z", "4'b110z", "1'bx ? lhs : rhs", "1x0x");
    check("4'b1x0z", "4'b110z", "lhs == rhs", "x");
    check("4'b1x0z", "4'b110z", "lhs === rhs", "0");
    check("4'b1x0z", "4'b1x0z", "lhs === rhs", "1");
    check("4'b1x0z", "4'b1x0x", "lhs !== rhs", "1");
    check("4'b1x0z", "4'b010z", "lhs == rhs", "0");
}

#[test]
fn casts_supply_inner_width_and_determine_outer_signedness() {
    check("8'hff", "8'h01", "int'(lhs + rhs)", "0000000100000000");
    check("8'hff", "8'h01", "byte'(lhs + rhs)", "0000000000000000");
    check("8'hff", "16'h01", "byte'(lhs) + rhs", "0000000100000000");
    check("8'hff", "16'sh01", "byte'(lhs) + rhs", "0000000000000000");
    check("8'hff", "1'b0", "int'(lhs)", "0000000011111111");
    check("8'shff", "1'b0", "int'(lhs)", "1111111111111111");
    check("4'sbx111", "1'b0", "int'(lhs)", "00000111");
    check("4'sbz111", "1'b0", "integer'(lhs)", "zzzzz111");
    check("4'b1011", "1'b0", "signed'(lhs)", "11111011");
    check("4'sb1011", "1'b0", "unsigned'(lhs)", "00001011");
    check("4'b1011", "1'b0", "3' /* size */ (lhs)", "00000011");
    check("4'sb1011", "1'b0", "(1 + 2)'(lhs)", "00000011");
    check("4'sb1101", "1'b0", "3'(lhs)", "11111101");
    check("4'b11xz", "1'b0", "logic'(lhs)", "000z");
    check("4'b11xz", "1'b0", "bit'(lhs)", "0000");
    check("4'b11x1", "1'b0", "logic signed'(lhs)", "1111");
    check("8'b1x1z0011", "1'b0", "byte unsigned'(lhs)", "000010100011");
    check("8'shff", "1'b0", "byte signed'(lhs)", "111111111111");
    check("1'b1", "1'b0", "byte'('1)", "1111111111111111");
    check("1'b1", "1'b0", "bit'('1)", "00000001");
    check("1'b1", "1'b0", "129'('1)", &"1".repeat(129));
    check(
        "1'b1",
        "1'b0",
        "longint'(lhs << 35)",
        &format!("{:064b}", 1u64 << 35),
    );
}

#[test]
fn invalid_casts_fail_before_a_process_can_run() {
    for expr in [
        "0'(1)",
        "(-1)'(1)",
        "4294967296'(1)",
        "32'bx'(1)",
        "runtime_size'(1)",
        "(2.0)'(1)",
        "signed'(1.5)",
        "4'(1.5)",
        "int signed unsigned'(1)",
        "byte'(1, 2)",
        "bit'()",
        "real'()",
        "realtime'(1, 2)",
        "real signed'(1)",
        "realtime unsigned'(1)",
        "real'(arr)",
    ] {
        let source =
            format!("module m; integer runtime_size, r; real arr[2]; initial r={expr}; endmodule");
        let compiler = VerilogACompiler::default();
        assert!(
            compiler
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{expr}"
        );
    }
}

#[test]
fn enum_literals_and_aliases_keep_nominal_identity_and_four_state_values() {
    let source = r#"package fsm;
        typedef enum logic [2:0] {IDLE=1, ACTIVE, ERROR=3'b1xz} state_t;
    endpackage
    module m;
        import fsm::state_t;
        import fsm::ACTIVE;
        typedef state_t alias_t;
        alias_t state=fsm::IDLE;
        state_t saved;
        enum {ZERO, ONE, TWO, THREE} count;
        typedef enum logic signed [2:0] {NEG=-2, NEXT, REST} sign_t;
        sign_t signed_state;
        logic [7:0] copied;
        logic [8:0] transitions='0;
        logic [3:0] result;
        initial begin
            begin : nested
                int state;
                state=42;
            end
            transitions[8:6]=state;
            saved=ACTIVE;
            state=1 ? saved : fsm::IDLE;
            transitions[5:3]=state;
            state=fsm::ERROR;
            transitions[2:0]=state;
            count=TWO;
            signed_state=NEXT;
            copied=signed_state;
            saved=alias_t'(7);
            result={$bits(count)==32, saved===7, count==2, signed_state<0};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["copied", "transitions", "result"]),
        ["11111111", "0010101xz", "1111"]
    );
}

#[test]
fn enum_methods_preserve_declaration_order_type_and_encoding_without_reading_the_object() {
    let source = r#"package fsm;
    typedef enum logic [3:0] {P=4'b1xz0,Q=4'b0010,R=4'bz11z} phase_t;
endpackage
module m;
    typedef enum logic signed [3:0] {A=-6,B=2,C=1} state_t;
    typedef state_t alias_t;
    alias_t s;
    state_t v=s.last;
    fsm::phase_t y;
    logic [1:0] mem[s.num()];
    logic [8:0] result;
    initial begin
        int A;
        A=8;
        s=s.first();
        y=y.last();
        mem[2]=s.num();
        result={$size(mem)==3,mem[2]==3,$bits(s.num())==32,$bits(s.first())==4,
                s<0,s===-6,v===1,y===4'bz11z,y.first()===4'b1xz0};
    end
endmodule"#;
    assert_eq!(execute(source, ["result"]), ["111111111"]);
}

#[test]
fn enum_steps_wrap_in_declaration_order_and_return_the_same_enum_type() {
    let source = r#"module m;
        typedef enum logic [2:0] {A=1,B=2,C=3} dense;
        typedef enum logic signed [3:0] {P=-5,Q=6,R=-2,S=0} sparse;
        dense a,b;
        sparse p,q;
        logic [12:0] result;
        initial begin
            a=A; b=a.next(); p=P; q=p.prev(2);
            result={b==B,b.prev(2)==C,a.prev==C,C.next==A,
                    a.next(0)==A,a.next(-1)==A,a.next(64'h1_00000001)==B,
                    q==R,q.prev()==Q,q.next(2)==P,q.next(2)<0,
                    p.next(32'hxxxxxxx2)==R,$bits(p.prev())==4};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111111111"]);
}

#[test]
fn enum_steps_match_x_and_z_exactly_and_invalid_values_use_the_type_default() {
    let source = r#"package pkg;
        typedef enum logic [2:0] {A=3'bxz1,B=3'bzzz,C=3'bx10} t;
    endpackage
    module m;
        typedef enum bit [2:0] {P=1,Q=2} u;
        pkg::t a,b; u x;
        logic [6:0] result;
        initial begin
            a=pkg::A; b=a.next();
            x=u'(7);
            result={b===3'bzzz,b.next===3'bx10,b.prev(2)===3'bx10,
                    a.prev()===3'bx10,x.next()==0,x.prev(0)==0,
                    b.next(0)===3'bzzz};
            a=pkg::t'(7);
            result[0] = result[0] && a.next()===3'bxxx;
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111"]);
}

#[test]
fn packed_enum_fields_keep_identity_through_reads_writes_and_patterns() {
    let source = |body: &str| {
        format!(
            "module m;
         typedef enum logic [1:0] {{IDLE,SEND}} mode_t;
         typedef mode_t alias_t;
         typedef enum logic [1:0] {{STOP,GO}} other_t;
         typedef struct packed {{logic ready; alias_t state;}} payload_t;
         typedef struct packed {{payload_t payload; logic valid;}} frame_t;
         frame_t src,dst;
         mode_t sampled;
         logic [7:0] observed;
         {body}
         endmodule"
        )
    };
    let good = source(
        "initial begin
            observed=0;
            dst=0;
            src='{'{1'b0,SEND},1'b1};
            dst.payload.state=src.payload.state;
            sampled=dst.payload.state;
            observed[7:6]=sampled;
            dst.payload.state=mode_t'(3);
            observed[5:4]=dst.payload.state;
            dst.payload.state[0]=0;
            observed[3:2]=dst.payload.state;
            dst.payload.state=(src.valid ? SEND : IDLE);
            observed[1:0]=dst.payload.state;
        end",
    );
    assert_eq!(execute(&good, ["observed"]), ["01111001"]);
    let generated = source(
        "if (1) begin : g
             frame_t packet;
             initial begin
                 packet=0;
                 packet.payload.state=SEND;
                 sampled=packet.payload.state;
                 observed=sampled;
             end
         end",
    );
    assert_eq!(execute(&generated, ["observed"]), ["00000001"]);
    for body in [
        "initial dst.payload.state=3;",
        "initial dst.payload.state<=GO;",
        "initial dst.payload.state=1 ? SEND : 1;",
        "initial dst.payload='{1'b0,3};",
        "initial dst.payload='{state:GO,ready:1};",
        "assign dst.payload.state=0;",
        "if (1) begin : g frame_t packet; initial packet.payload.state=3; end",
        "other_t other; initial other=src.payload.state;",
        "task t(output int x); x=1; endtask initial t(dst.payload.state);",
    ] {
        let error = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source(body))], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("same enum type"), "{body}: {error}");
    }
}

#[test]
fn repeated_member_sites_bind_to_each_generated_storage_symbol() {
    let source = "module m;
        typedef enum logic [1:0] {IDLE,SEND} mode_t;
        typedef struct packed {mode_t state;} frame_t;
        for (genvar i=0; i<3; i++) begin : g
            frame_t packet;
            mode_t sampled;
            initial begin
                packet.state=SEND;
                sampled=packet.state;
            end
        end
    endmodule";
    let compiler = VerilogACompiler::default();
    let plan = compiler
        .prepare_testbench_roots(
            &[("generated.sv".into(), source.into())],
            SystemVerilog,
            None,
        )
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap()
        .digital;
    assert_eq!(plan.processes.len(), 3);
}

#[test]
fn implicit_two_state_member_coercion_does_not_erase_an_enum_check() {
    let good = "module m;
        typedef enum bit signed [2:0] {NEG=-1, POS=1} sign_t;
        typedef struct packed {logic ready; sign_t state;} frame_t;
        frame_t packet;
        sign_t sampled;
        logic [7:0] observed;
        initial begin
            packet=0;
            packet.state=NEG;
            sampled=packet.state;
            observed=sampled;
        end
    endmodule";
    assert_eq!(execute(good, ["observed"]), ["11111111"]);
    let bad = good.replace("state=NEG", "state=3");
    let error = VerilogACompiler::default()
        .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("state") && error.contains("same enum type"),
        "{error}"
    );
}

#[test]
fn nested_packed_enum_methods_preserve_field_types_and_ignore_neighbor_bits() {
    let source = r#"module m;
        typedef enum logic [3:0] {A=4,B=1,C=7} t;
        typedef enum bit [2:0] {Y=5,Z=2} u;
        struct packed {logic next; struct packed {t e; u f;} s; logic z;} r;
        t a; u b;
        logic [7:0] result;
        initial begin
            r='1; r.s.e=A; r.s.f=Z;
            a=r.s.e.prev; b=r.s.f.next();
            result={a==C,b==Y,r.s.e.first==A,r.s.f.last()==Z,
                $bits(r.s.e.next)==4,$bits(r.s.f.prev())==3,$bits(r.s.f.num)==32,
                r.next && r.z};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111"]);
}

#[test]
fn non_ansi_formals_keep_their_typedefs_when_locals_are_compacted() {
    for ports in ["input x; state_t x;", "state_t x; input x;"] {
        let source = format!(
            "module m;
             typedef enum integer {{COLD, WARM}} state_t;
             typedef logic signed [3:0] word_t;
             logic [7:0] observed;
             task inspect;
                 {ports}
                 input y;
                 word_t y, copy;
                 state_t z;
                 begin
                     copy=y;
                     z=x;
                     observed={{observed[3:0], $bits(x)==32, z==WARM, copy<0, $bits(copy)==4}};
                 end
             endtask
             initial begin
                 observed=0;
                 inspect(WARM, -2);
                 inspect(COLD, 2);
             end
             endmodule"
        );
        assert_eq!(execute(&source, ["observed"]), ["11111001"]);
    }
}

#[test]
fn named_enum_formals_and_results_keep_nominal_identity() {
    let source = "module m;
        typedef enum logic signed [2:0] {IDLE, VALID=-2} mode_t;
        typedef mode_t alias_t;
        function automatic mode_t echo;
            input value;
            alias_t value;
            return value;
        endfunction
        function automatic logic [7:0] sign(input mode_t value);
            sign=value;
        endfunction
        mode_t next;
        logic [7:0] observed;
        initial begin
            next=echo(VALID);
            observed=sign(next);
        end
    endmodule";
    assert_eq!(execute(source, ["observed"]), ["11111110"]);
}

#[test]
fn enum_routine_type_errors_are_diagnosed_before_execution() {
    for (body, expected) in [
        ("task t; input a; e a; a=3; endtask", "same enum"),
        (
            "task t; input a; e a; endtask initial t(3);",
            "Argument 1 of `t`",
        ),
        ("task t(input e a); endtask initial t(C);", "same enum"),
        ("task t(input e a=C); endtask", "same enum"),
        (
            "task t; input a; e a; endtask initial begin int A; t(A); end",
            "same enum",
        ),
        (
            "task t; input a; e a; f other; other=a; endtask",
            "same enum",
        ),
        (
            "task t(output e x); x=B; endtask f a; initial t(a);",
            "same enum",
        ),
        ("function e t(); return D; endfunction", "same enum"),
        ("function e t(); t=C; endfunction", "same enum"),
        ("task t; input a; e a; logic a; endtask", "Duplicate symbol"),
        ("task t; input a; e a; e a; endtask", "Duplicate symbol"),
        ("task t; input e a; logic a; endtask", "Duplicate symbol"),
        ("task t(input a); e a; endtask", "Duplicate symbol"),
        ("task t; input reg a; e a; endtask", "Duplicate symbol"),
        (
            "task t; input [31:0] a; e a; endtask",
            "incompatible packed dimensions",
        ),
        (
            "task t; e a; input [31:0] a; endtask",
            "incompatible packed dimensions",
        ),
        ("task t(); input a; e a; endtask", "ANSI routine"),
        ("task t; input a; missing_t a; endtask", "visible data type"),
    ] {
        let source = format!(
            "module m; typedef enum integer {{A,B}} e; typedef enum integer {{C,D}} f;
             {body} endmodule"
        );
        let error = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{body}: {error}");
    }
}

#[test]
fn enum_definition_and_assignment_errors_do_not_disappear_on_truncation() {
    let reject = |source: &str, expected: &str| {
        let error = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source.into())], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{source}: {error}");
    };
    for (values, reason) in [
        ("logic [1:0]{A=1,B=1}", "duplicates"),
        ("logic [1:0]{A=3,B}", "overflows"),
        ("logic signed [1:0]{A=1,B}", "overflows"),
        ("logic [2:0]{A=8}", "outside"),
        ("logic [2:0]{A=-1}", "outside"),
        ("logic [2:0]{A=2'b11}", "sized literal"),
        ("logic [2:0]{A=1.5}", "integral"),
        ("logic [1:0]{A='x,B}", "X or Z"),
        ("bit [1:0]{A=2'b0z}", "two-state"),
        ("logic [1:0]{A=2'bxz,B=2'bxz}", "duplicates"),
    ] {
        reject(
            &format!("module m; typedef enum {values} e; endmodule"),
            reason,
        );
        reject(
            &format!("package p; typedef enum {values} e; endpackage module m; endmodule"),
            reason,
        );
    }
    for (body, message) in [
        ("initial $display(a.num(1));", "take no arguments"),
        ("initial a=a.prev(1,2);", "at most one argument"),
        ("initial a.next=B;", "not assignable"),
        ("initial $display(a[0].num());", "individual enum value"),
        ("e mem[2]; initial mem[1]=1;", "assignment to enum"),
        (
            "typedef e entries[2]; entries mem; initial mem[1]<=0;",
            "assignment to enum",
        ),
        ("e mem[2][2]; initial mem[1][0]=0;", "assignment to enum"),
        ("e mem[2]; initial a=mem[1][0];", "assignment to enum"),
        (
            "e mem[2][2]; initial $display(mem[0].prev());",
            "individual enum value",
        ),
        ("initial begin int a; $display(a.num()); end", "hides enum"),
        (
            "if(1) begin : g logic a; initial $display(a.num()); end",
            "not a module instance",
        ),
        (
            "e mem[2]; initial $display(mem.first());",
            "individual enum value",
        ),
    ] {
        reject(
            &format!("module m; typedef enum logic {{A,B}} e; e a; {body} endmodule"),
            message,
        );
    }
    for write in [
        "initial a=0;",
        "initial a=C;",
        "initial a<=b;",
        "initial a=b.first();",
        "initial a=b.next();",
        "f mem[2]; initial a=mem[0];",
        "e mem[2]; initial mem[1]=b;",
        "e mem[2][2]; initial mem[1][0]<=b.prev();",
        "e x=b.last();",
        "assign a=b;",
        "initial a=1?A:C;",
        "e x=C;",
        "initial begin : nested int A; a=A; end",
    ] {
        reject(
            &format!(
                "module m; typedef enum logic {{A,B}} e; typedef enum logic {{C,D}} f; e a; f b; {write} endmodule"
            ),
            "same enum",
        );
    }
}

#[test]
fn named_casts_resolve_before_size_casts_without_evaluating_a_type() {
    let source = r#"package types;
        localparam int W=5;
        typedef bit signed [W-1:0] code_t;
        typedef logic [0:W-1] raw_t;
    endpackage
    module m;
        import types::code_t;
        localparam int W=9;
        typedef logic signed [W-1:0] wide_t;
        localparam logic [7:0] saved=code_t'(5'b1xz01);
        logic signed [4:0] x;
        logic [7:0] a,b,c,d,e,f;
        logic [W-1:0] g;
        initial begin
            x=5'b1xz01;
            a=saved;
            b=code_t'(x);
            c=types::raw_t'(x);
            d=code_t'(8'hee);
            e=code_t'(3.75);
            f=5'(8'hee);
            g=wide_t'(8'hff+1'b1);
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["a", "b", "c", "d", "e", "f", "g"]),
        [
            "11110001",
            "11110001",
            "0001xz01",
            "00001110",
            "00000100",
            "00001110",
            "100000000"
        ]
    );
}

#[test]
fn bitstoreal_preserves_argument_signedness_at_the_pattern_width() {
    check(
        "64'sh8020_0000_0000_0000",
        "63'sh4010_0000_0000_0000",
        "{
            $bitstoreal(lhs >>> 1) == -4.0,
            $bitstoreal(lhs >> 1) == 4.0,
            $realtobits($bitstoreal(lhs + int'(-1))) == 64'h801f_ffff_ffff_ffff,
            $bitstoreal(63'(lhs >> 1)) == -4.0,
            $bitstoreal(rhs) == -4.0,
            $bitstoreal($unsigned(rhs)) == 4.0
        }",
        "111111",
    );
}

#[test]
fn real_casts_in_constants_apply_the_same_width_and_sign_as_live_values() {
    let source = "module m;
    localparam real U = real'(32'hffffffff);
    localparam real S = real'(8'shff);
    localparam real WRAP = real'(8'hff + 8'd1);
    localparam real WIDE = realtime'(96'h10_0000_0001);
    localparam real R = real'(3)/2;
    localparam real TIE = real'(65'd9007199254740995);
    logic [5:0] ok;
    initial ok={U==4294967295.0,S==-1.0,WRAP==0.0,WIDE==68719476737.0,R==1.5,
                TIE==9007199254740996.0};
endmodule";
    assert_eq!(execute(source, ["ok"]), ["111111"]);
}

#[test]
fn integral_casts_round_real_operands_at_the_target_width() {
    check("1'b0", "1'b0", "byte'(-2.5)", "11111101");
    check("1'b0", "1'b0", "bit'(3.5)", "0");
    check(
        "1'b0",
        "1'b0",
        "longint'(3e9)",
        &format!("{:064b}", 3_000_000_000u64),
    );
}

#[test]
fn wildcard_patterns_mask_only_the_right_hand_unknowns() {
    for width in WIDTHS {
        let pad = "0".repeat(width - 1);
        let unknown = format!("{width}'bz{pad}");
        let pattern = format!("{width}'bx{pad}");
        let known = format!("{width}'b1{pad}");
        check(
            &unknown,
            &pattern,
            "{lhs ==? rhs, lhs !=? rhs, lhs inside {rhs}}",
            "101",
        );
        check(
            &unknown,
            &known,
            "{lhs ==? rhs, lhs !=? rhs, lhs inside {rhs}}",
            "xxx",
        );
    }
    check("2'bx0", "2'b11", "{lhs==?rhs,lhs!=?rhs,rhs==?lhs}", "010");
    check(
        "4'b01xz",
        "4'b0100",
        "{lhs inside {rhs,4'b01??},lhs inside {rhs,4'b11??}}",
        "1x",
    );
    check(
        "4'shf",
        "8'shff",
        "{lhs==?rhs, lhs inside {rhs, 32'd9}}",
        "10",
    );
}

#[test]
fn membership_sizes_all_operands_and_compares_inclusive_bounds() {
    check(
        "4'shf",
        "4'sh1",
        "{lhs inside {[-2:rhs]}, lhs inside {[-2:rhs], 32'd9}}",
        "10",
    );
    check(
        "4'd8",
        "4'd11",
        "{lhs+rhs inside {8'h13}, 8'h13 inside {lhs+rhs}}",
        "11",
    );
    check(
        "4'd3",
        "4'd3",
        "{lhs inside {[$:rhs]}, lhs inside {[rhs:$]}, lhs inside {[rhs:rhs]}}",
        "111",
    );
    check(
        "4'd5",
        "4'd7",
        "{lhs inside {[rhs:lhs]}, lhs inside {[4:rhs]}, lhs inside {[4:4]}}",
        "010",
    );
    check(
        "1'bx",
        "1'b1",
        "{lhs inside {[0:rhs]}, lhs inside {rhs,'x}}",
        "x1",
    );
    check(
        "1'b0",
        "1'b0",
        "{1.5 inside {[1.0:2.0]}, 2.0 inside {2,3.5}}",
        "11",
    );
}

#[test]
fn membership_short_circuits_and_case_inside_treats_unknown_as_no_match() {
    let source = r#"module m;
        logic [7:0] calls;
        logic [1:0] a, b, c;
        function automatic [3:0] probe(input [3:0] n);
            begin calls=calls+1; probe=n; end
        endfunction
        initial begin
            calls=0;
            a=probe(5) inside {probe(2), [probe(4):probe(6)], probe(5)};
            unique case (probe(9)) inside
                [0:7], 4'b11??: b=0;
                4'b10??: b=2;
                default: b=1;
            endcase
            priority case (4'b1x00) inside
                4'b1100: c=1;
                4'b1?00: c=3;
                probe(3): c=2;
            endcase
        end endmodule"#;
    assert_eq!(
        execute(source, ["calls", "a", "b", "c"]),
        ["00000101", "01", "10", "11"]
    );
}

#[test]
fn malformed_memberships_and_nonintegral_wildcard_operands_are_rejected() {
    for expression in [
        "a inside {}",
        "a inside {1,}",
        "a inside {[$:$]}",
        "a inside {[1]}",
        "a inside {[:1]}",
        "1.0 ==? a",
        "a !=? 3.0",
    ] {
        let source = format!("module m; logic a,b; initial b={expression}; endmodule");
        let compiler = VerilogACompiler::default();
        assert!(
            compiler
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{expression}"
        );
    }
}

#[test]
fn static_const_initialization_uses_the_stored_width_state_and_signedness() {
    let source = r#"module m;
    const var logic signed [2:0] a=6;
    const integer b=2*a, c=b-1;
    const bit [3:0] d=4'b1xz1;
    const logic [128:0] w={1'b1,128'h5}, v=w+4;
    const logic [1:4] x=4'b1x01;
    logic [2:0] y=x[1:3];
    logic [5:0] result;
    initial begin
        int a;
        a=8;
        result={a==8,b==-4,c==-5,d==9,v[128],v[31:0]==9};
    end
endmodule"#;
    assert_eq!(execute(source, ["result", "y"]), ["111111", "1x0"]);
}

#[test]
fn unsigned_and_unknown_indices_cannot_alias_negative_or_low_addresses() {
    let source = r#"module m;
    logic [3:0] mem[-2:2];
    logic [2:-2] bits;
    logic [31:0] u;
    logic [64:0] big;
    logic [13:0] reads;
    logic [9:0] stored;
    initial begin
        mem[-2]=5;
        mem[1]=8;
        bits='1;
        u=-2;
        big={1'b1,64'd1};
        reads={mem[u],mem[$signed(u)],mem[big],bits[u],bits[$signed(u)]};
        mem[u]=0;
        bits[u]=0;
        mem[big]=0;
        big[64]=1'bx;
        mem[big]=0;
        bits[big]=0;
        stored={mem[-2],mem[1],bits[-2],bits[1]};
    end
endmodule"#;
    assert_eq!(
        execute(source, ["reads", "stored"]),
        ["xxxx0101xxxxx1", "0101100011"]
    );
}

#[test]
fn membership_searches_all_unpacked_dimensions_and_local_frame_arrays() {
    let source = r#"module m;
        logic [3:0] data[-2:0];
        logic [3:0] matrix[2][2];
        logic signed [3:0] numbers[1:-1];
        logic [8:0] result;
        logic [1:0] arm;
        function automatic f(input [3:0] key);
            logic [3:0] words[3];
            begin
                words[0]=2; words[1]=3; words[2]=4'b10??;
                f=key inside {words};
            end
        endfunction
        initial begin
            data[-2]=8; data[-1]=2; data[0]=4'b1?01;
            numbers[1]=1; numbers[0]=0; numbers[-1]=-1;
            matrix[0][0]=1; matrix[0][1]=2; matrix[1][0]=4; matrix[1][1]=7;
            result={4'h9 inside {data}, 4'h6 inside {data},
                    4'bx000 inside {data}, 4'bx000 inside {data,'x},
                    4'd7 inside {3, matrix}, f(11), f(1),
                    8'shff inside {numbers}, 8'hff inside {numbers}};
            case (4'b1101) inside
                data: arm=2;
                default: arm=3;
            endcase
        end endmodule"#;
    assert_eq!(execute(source, ["result", "arm"]), ["10x111010", "10"]);
}

#[test]
fn array_membership_emits_one_loop_independent_of_array_length() {
    let size = |len| {
        let source = format!(
            "module m; logic [7:0] key, data[{len}]; logic match;
             initial match=key inside {{data}}; endmodule"
        );
        let compiled = VerilogACompiler::default()
            .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .unwrap();
        let function = &compiled.digital.processes[0].function;
        (function.blocks.len(), function.values.len())
    };
    assert_eq!(size(2), size(1024));
}

#[test]
fn unpacked_membership_is_only_legal_for_individual_set_items() {
    for expr in ["data inside {1}", "2 inside {[data:5]}", "2 ==? data"] {
        let source = format!("module m; logic [7:0] data[3]; logic q; initial q={expr}; endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{expr}"
        );
    }
}
