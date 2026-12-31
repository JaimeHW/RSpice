//! Executing digital processes, from Verilog-AMS source.
//!
//! Every fixture here is compiled by the real front end and executed by the
//! real interpreter. Nothing builds IR by hand: a hand-built process would test
//! the interpreter against whatever shape the test author imagined, and the
//! shapes that matter are the ones the lowering actually emits. A test that
//! passes here pins the whole pipeline — parser, analyzer, digital lowering,
//! interpreter — against a clause of IEEE 1364-2005.
//!
//! Each test names the clause it pins. Where the standard and the lowering
//! could both plausibly be read two ways, the test says which reading is being
//! frozen and why.

use rspice_veriloga::canonical_ir::digital::{
    CanonicalDigitalPlan, CfgDigitalProcess, DigitalDriverId, DigitalEdge, DigitalProcessKind,
    DigitalSchedulingRegion, DigitalSensitivityOrigin, DigitalSystemCall, DigitalSystemCallId,
    DigitalValueClass,
};
use rspice_veriloga::canonical_ir::digital_eval::{
    DigitalDeferredUpdate, DigitalDrive, DigitalEnvironment, DigitalEvalError,
    DigitalFunctionOutcome, DigitalProcessOutcome, DigitalRealDrive, DigitalResumeState,
    DigitalScalar, DigitalSuspension, DigitalTaskControl, DigitalTaskOutcome, DigitalUpdate,
    DigitalWaitRequest, any_term_is_satisfied, apply_deferred, classify_edge, resume, start,
};
use rspice_veriloga::canonical_ir::digital_evaluator::{DigitalEvaluator, DigitalEvaluatorScratch};
use rspice_veriloga::canonical_ir::digital_value::FourStateValue;
use rspice_veriloga::canonical_ir::ids::{DigitalAnalogProbeId, DigitalSignalId};
use rspice_veriloga::four_state::FourStateBit;
use rspice_veriloga::{CompilerOptions, VerilogACompiler};
use std::collections::BTreeMap;

#[path = "digital_process_execution/array_ports.rs"]
mod array_ports;
#[path = "digital_process_execution/checkpoint.rs"]
mod checkpoint;
#[path = "digital_process_execution/interfaces.rs"]
mod interfaces;
#[path = "digital_process_execution/overrides.rs"]
mod overrides;
#[path = "digital_process_execution/routines.rs"]
mod routines;
#[path = "digital_process_execution/systemverilog.rs"]
mod systemverilog;

// ===========================================================================
// Harness
// ===========================================================================

fn digital_module(section: &str) -> String {
    format!(
        "module dut(p, n);\n\
         \x20   inout p, n;\n\
         \x20   electrical p, n;\n\
         \x20   real gain;\n\
         {section}\n\
         \x20   analog I(p, n) <+ gain * V(p, n);\n\
         endmodule\n"
    )
}

fn parse_value(spelling: &str) -> FourStateValue {
    let bits: Vec<FourStateBit> = spelling
        .chars()
        .map(|character| match character {
            '0' => FourStateBit::Zero,
            '1' => FourStateBit::One,
            'x' => FourStateBit::Unknown,
            'z' => FourStateBit::HighImpedance,
            other => panic!("not a four-state digit: {other}"),
        })
        .collect();
    FourStateValue::from_bits_msb_first(&bits)
}

#[test]
fn packed_array_elements_preserve_selected_bits_and_deferred_targets() {
    let mut h = Harness::from_source(
        r#"
module packed_arrays;
 reg signed [7:0] memory[-2:-1]; reg [0:7] ascending[4:5];
 integer codes[1:2], word, bit; real real_bit;
 reg [7:0] clipped[0:0]; reg [-1:-8] far[0:0]; reg [3:0] far_read; reg [15:0] widened; reg [3:0] part, asc_part, clipped_part; reg known, unknown, invalid, sign_bit, real_known;
 initial begin
   memory[-2]=8'h81; memory[-1]=8'bx10z0011;
   ascending[4]=8'h90; ascending[5]=0; codes[1]=-1;
   widened=memory[-2][7:4]; asc_part=ascending[4][0:3]; part=memory[-1][3:0];
   clipped[0]=255; clipped[0][9:6]=4'b1000; clipped_part=clipped[0][9:6];
   clipped[0][99]=1; clipped[0][1'bx]=1; clipped[99][0]=0;
   far[0]=255; far_read=far[0][(9223372036854774784+1023):(9223372036854774784+1020)];
   far[0][(9223372036854774784+1023):(9223372036854774784+1020)]=0;
   known=memory[-1][1]; unknown=memory[-1][7]; invalid=memory[99][0];
   sign_bit=codes[1][31]; real_bit=1.5; ascending[5][real_bit]=1; real_known=ascending[5][real_bit];
   word=-2; bit=1;
   memory[word][bit] <= #5 1'b1;
   memory[word][7:4] <= #5 4'h3;
   memory[-2][3:0]=4'hc;
   word=-1; bit=6;
   memory[word][bit] = #7 1'b0;
 end
endmodule
"#,
    );
    let DigitalProcessOutcome::Suspended(wait) = h.start(0) else {
        panic!("blocking wait");
    };
    assert_eq!(
        h.get("widened"),
        "0000000000001000",
        "part selections of signed elements are unsigned"
    );
    assert_eq!(h.get("part"), "0011");
    assert_eq!(h.get("asc_part"), "1001");
    assert_eq!(h.get("clipped[0]"), "00111111");
    assert_eq!(h.get("clipped_part"), "xx00");
    assert_eq!(h.get("far[0]"), "11111111");
    assert_eq!(h.get("far_read"), "xxxx");
    assert_eq!(h.get("known"), "1");
    assert_eq!(h.get("unknown"), "x");
    assert_eq!(h.get("invalid"), "x");
    assert_eq!(h.get("sign_bit"), "1");
    assert_eq!(h.get("real_known"), "1");
    assert_eq!(h.get("ascending[5]"), "00100000");
    assert_eq!(h.get("memory[-2]"), "10001100");
    assert_eq!(h.store.deferred.len(), 2);
    h.set("word", &format!("{:032b}", -2i32 as u32));
    h.set("bit", &format!("{:032b}", 2));
    expect_finished(h.resume(0, wait.resume_state()));
    assert_eq!(
        h.get("memory[-2]"),
        "10001000",
        "blocking target evaluated after wait"
    );
    let deferred = std::mem::take(&mut h.store.deferred);
    for update in &deferred {
        apply_deferred(&h.plan, &mut h.store, &update.clone()).unwrap();
    }
    assert_eq!(
        h.get("memory[-2]"),
        "00111010",
        "captured NBA selects merge into current storage"
    );
    assert_eq!(h.get("memory[-1]"), "x10z0011");
}

#[test]
fn packed_array_elements_link_and_validate_selectors() {
    let source = r#"
module child(out); output out; wire out;
 reg [7:0] memory[0:1]; integer word, bit;
 initial begin word=0; bit=2; memory[0]=0; memory[1]=0; memory[word][bit]<=1; end
 assign out=memory[word][bit];
endmodule
module top; wire a,b; child u1(a); child u2(b); endmodule
"#;
    let mut h = Harness::from_module(source, Some("top"));
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let initial: Vec<_> = h
        .plan
        .processes
        .iter()
        .enumerate()
        .filter(|(_, p)| p.kind == DigitalProcessKind::Initial)
        .map(|(i, _)| i)
        .collect();
    for process in initial {
        expect_finished(h.start(process));
    }
    assert_eq!(h.store.deferred.len(), 2);
    let updates = std::mem::take(&mut h.store.deferred);
    assert_ne!(updates[0].target.signal, updates[1].target.signal);
    for update in updates {
        apply_deferred(&h.plan, &mut h.store, &update).unwrap();
    }
    for prefix in ["u1", "u2"] {
        assert_eq!(h.get(&format!("{prefix}.memory[0]")), "00000100");
        assert_eq!(h.get(&format!("{prefix}.memory[1]")), "00000000");
        let reads = ["memory[0]", "memory[1]", "word", "bit"]
            .map(|name| h.signal(&format!("{prefix}.{name}")));
        assert!(
            h.plan
                .processes
                .iter()
                .any(|p| p.static_sensitivity.as_ref().is_some_and(|s| reads
                    .iter()
                    .all(|id| s.terms.iter().any(|t| t.signal == *id))))
        );
    }
    use rspice_veriloga::canonical_ir::{CfgValueKind, digital::DigitalArrayWriteSelect};
    let mut malformed = h.plan.clone();
    let select = malformed
        .processes
        .iter_mut()
        .flat_map(|p| p.function.values.iter_mut())
        .find_map(|v| match &mut v.kind {
            CfgValueKind::DigitalArrayNonblockingWrite { select, .. } => Some(select),
            _ => None,
        })
        .unwrap();
    *select = DigitalArrayWriteSelect::Part {
        msb: i64::MAX,
        lsb: i64::MIN,
    };
    let errors = malformed.validate().unwrap_err();
    assert!(format!("{errors:?}").contains("width or direction"));
    for body in [
        "real a[0:1]; initial a[0][0]=1;",
        "reg [7:0] a[0:1]; initial a[0][0:3]=1;",
        "reg [7:0] a[0:1]; integer n; initial a[0][n:0]=1;",
        "reg [7:0] a[0:1]; initial a[0][9223372036854775807:-9223372036854775808]=1;",
    ] {
        assert!(
            VerilogACompiler::new(CompilerOptions::default())
                .compile_canonical_ir_module(&format!("module bad; {body} endmodule"), None)
                .is_err(),
            "accepted {body}"
        );
    }
}

#[test]
fn unpacked_arrays_execute_typed_elements_and_assignment_timing() {
    let mut h = Harness::from_source(
        r#"
module arrays;
 reg signed [7:0] memory[-2:-1]; integer codes[3:4], index;
 real levels[4:3], sample; reg signed [15:0] widened; reg ok;
 initial begin
   memory[-2]=-7; memory[-1]=10; codes[3]=-3; codes[4]=5;
   levels[3]=1.25; levels[4]=-2.5;
   widened=memory[-2]; sample=levels[3.5];
   ok=(memory[-2]<0) && (codes[3]<0) && (levels[4]<0);
   index=-2; memory[index] <= #5 8'h4a;
   index=-1; memory[index] = #7 8'h23;
 end
endmodule
"#,
    );
    let DigitalProcessOutcome::Suspended(wait) = h.start(0) else {
        panic!("blocking delay")
    };
    assert_eq!(h.get("widened"), "1111111111111001");
    assert_eq!(h.get_real("sample"), -2.5);
    assert_eq!(h.get("ok"), "1");
    assert_eq!(h.store.deferred.len(), 1);
    assert_eq!(h.store.deferred[0].target.signal, h.signal("memory[-2]"));
    // IEEE 1364 9.2.1 evaluates the blocking target when the process resumes.
    h.set("index", &format!("{:032b}", -2i32 as u32));
    expect_finished(h.resume(0, wait.resume_state()));
    assert_eq!(h.get("memory[-2]"), "00100011");
    assert_eq!(h.get("memory[-1]"), "00001010");
    // The NBA target and value were captured before that change of address.
    let update = h.store.deferred.pop().unwrap();
    apply_deferred(&h.plan, &mut h.store, &update).unwrap();
    assert_eq!(h.get("memory[-2]"), "01001010");
    assert_eq!(h.get("memory[-1]"), "00001010");
}

#[test]
fn unpacked_arrays_keep_instance_initializers_and_all_cell_dependencies() {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let source = r#"
module child(out);
 output [7:0] out; wire [7:0] out;
 parameter integer VALUE=-3;
 reg signed [7:0] memory[2:1]='{VALUE,8'h12};
 integer index=1, codes[-2:-1]='{VALUE,5}; real levels[4:3]='{1.25,2.5};
 assign out=memory[index];
 initial begin codes[-2]=VALUE; levels[4]=VALUE; #1 index=2; end
endmodule
module top;
 parameter integer VALUE=19;
 wire [7:0] a,b;
 child u1(a);
 child u2(b);
endmodule
"#;
    let h = Harness::from_module(source, Some("top"));
    let initial = |name: &str| {
        h.plan
            .signal(h.signal(name))
            .unwrap()
            .initial_value
            .as_ref()
            .unwrap()
    };
    assert_eq!(
        initial("u1.memory[2]"),
        &DigitalInitialValue::FourState(FourStateValue::from_u64(8, 253))
    );
    assert_eq!(
        initial("u2.memory[2]"),
        &DigitalInitialValue::FourState(FourStateValue::from_u64(8, 253))
    );
    assert_eq!(
        initial("u1.memory[1]"),
        &DigitalInitialValue::FourState(FourStateValue::from_u64(8, 18))
    );
    assert_eq!(initial("u1.levels[4]"), &DigitalInitialValue::Real(1.25));
    assert_eq!(initial("u1.levels[3]"), &DigitalInitialValue::Real(2.5));
    assert_eq!(h.plan.arrays.len(), 6);
    for prefix in ["u1", "u2"] {
        let cells = [
            h.signal(&format!("{prefix}.memory[1]")),
            h.signal(&format!("{prefix}.memory[2]")),
        ];
        let index = h.signal(&format!("{prefix}.index"));
        assert!(h.plan.processes.iter().any(|process| {
            process.static_sensitivity.as_ref().is_some_and(|s| {
                cells
                    .iter()
                    .chain([&index])
                    .all(|signal| s.terms.iter().any(|term| term.signal == *signal))
            })
        }));
    }
    h.plan.validate().unwrap();
}

#[test]
fn unpacked_arrays_refuse_unlowered_shapes_and_whole_array_values() {
    for body in [
        "reg [7:0] a[1:2], b; initial b=a;",
        "reg [7:0] a[1:2]; initial a=1;",
        "real a[1:2], b; initial begin a[1]=0; b=a; end",
        "reg a[1:2][1:2]; initial a[1]=0;",
        "reg [7:0] a[1:2]='{1}; initial a[1]=0;",
        "reg [7:0] a[1:2]; initial a[1:2]=0;",
        "reg [7:0] a[1:2]; initial @(a);",
    ] {
        let source = format!("module refused; {body} endmodule");
        assert!(
            VerilogACompiler::new(CompilerOptions::default())
                .compile_canonical_ir_module(&source, None)
                .is_err(),
            "accepted {body}"
        );
    }
}

#[test]
fn digital_parameters_are_values_in_arithmetic_selects_and_local_scopes() {
    let mut harness = Harness::from_source(
        "module parameters;
        parameter WIDTH=8; localparam NEXT=WIDTH+1; parameter integer NEG=-2;
        reg [7:0] bits, sum; reg selected, negative; reg [39:0] packed;
        reg [63:0] extended; reg [31:0] shadow, module_value;
        initial begin
            bits=8'b10000000; selected=bits[WIDTH-1]; sum=NEXT+3;
            negative=NEG<0; extended=NEG; packed={8'ha5,WIDTH};
            begin : inner integer WIDTH; WIDTH=3; shadow=WIDTH; module_value=NEXT; end
        end endmodule",
    );
    let outcome = harness.start(0);
    assert!(
        matches!(outcome, DigitalProcessOutcome::Finished),
        "{outcome:?}"
    );
    assert_eq!(harness.get("selected"), "1");
    assert_eq!(harness.get("sum"), "00001100");
    assert_eq!(harness.get("negative"), "1");
    assert_eq!(harness.get("extended"), format!("{:064b}", u64::MAX - 1));
    assert_eq!(
        harness.get("packed"),
        format!("{:040b}", (0xa5_u64 << 32) | 8)
    );
    assert_eq!(harness.get("shadow"), format!("{:032b}", 3));
    assert_eq!(harness.get("module_value"), format!("{:032b}", 9));
}

#[test]
fn digital_parameters_keep_literal_width_signedness_and_exact_bits() {
    let mut harness = Harness::from_source(
        "module parameters;
        parameter U=8'hff; parameter S=8'shff;
        parameter LARGE=64'h0020000000000000+1;
        parameter WRAPPED=(4'd15*4'd15)/4'd3;
        reg [15:0] packed; reg [63:0] signed_value, exact; reg [3:0] wrapped;
        initial begin packed={U,S}; signed_value=S; exact=LARGE; wrapped=WRAPPED; end
        endmodule",
    );
    assert!(matches!(harness.start(0), DigitalProcessOutcome::Finished));
    assert_eq!(harness.get("packed"), "1111111111111111");
    assert_eq!(harness.get("signed_value"), "1".repeat(64));
    assert_eq!(
        harness.get("exact"),
        format!("{:064b}", 9_007_199_254_740_993_u64)
    );
    assert_eq!(harness.get("wrapped"), "0000");
}

#[test]
fn digital_untyped_parameters_infer_the_expression_domain() {
    let mut harness = Harness::from_source(
        "module parameters;
        parameter GAIN=0.25; localparam HALF=2.0*GAIN; parameter COUNT=3;
        real answer; reg [7:0] rounded;
        initial begin answer=HALF*COUNT; rounded=GAIN+0.5; end endmodule",
    );
    assert!(matches!(harness.start(0), DigitalProcessOutcome::Finished));
    assert_eq!(harness.get_real("answer"), 1.5);
    assert_eq!(harness.get("rounded"), "00000001");
}

#[test]
fn digital_parameters_resolve_initializers_and_event_expression_operands() {
    let mut harness = Harness::from_source(
        "module parameters; parameter INIT=7; parameter OFFSET=2;
        parameter WIDTH=8; parameter BIAS=3; reg [7:0] d, captured; reg done;
        initial begin : scope
            integer value=INIT; reg [WIDTH-1:0] local_bits=BIAS;
            captured=value+local_bits;
            @(d+OFFSET) done=1;
        end endmodule",
    );
    harness.set("d", "00000000");
    let suspension = expect_suspended(harness.start(0));
    assert_eq!(harness.get("captured"), "00001010");
    harness.set("d", "00000001");
    expect_finished(harness.resume(0, suspension.resume_state()));
    assert_eq!(harness.get("done"), "1");
}

#[test]
fn digital_real_parameter_conversions_follow_integral_expression_widths() {
    let mut harness = Harness::from_source(
        "module parameters; parameter U=8'hff;
        parameter real R=(4'd15*4'd15)/4'd3;
        parameter real S=8'shff;
        parameter real FROM=U;
        real r,s,copied; initial begin r=R; s=S; copied=FROM; end endmodule",
    );
    expect_finished(harness.start(0));
    assert_eq!(harness.get_real("r"), 0.0);
    assert_eq!(harness.get_real("s"), -1.0);
    assert_eq!(harness.get_real("copied"), 255.0);
}

#[test]
fn digital_parameter_math_and_time_queries_use_the_declaring_module() {
    let mut harness = Harness::from_source(
        "`timescale 10ps/1fs
        module parameters;
        parameter real SQUARE=sqrt((4'd15*4'd15)+4'd3);
        parameter real SELECTED=1 ? SQUARE : ln(-1.0);
        parameter UNIT=$simparam(\"timeUnit\");
        parameter PRECISION=$simparam(\"timePrecision\");
        real square, chosen, unit, precision;
        initial begin square=SQUARE; chosen=SELECTED; unit=UNIT; precision=PRECISION; end
        endmodule",
    );
    expect_finished(harness.start(0));
    assert_eq!(harness.get_real("square"), 2.0);
    assert_eq!(harness.get_real("chosen"), 2.0);
    assert_eq!(harness.get_real("unit"), 1e-11);
    assert_eq!(harness.get_real("precision"), 1e-15);
}

/// Verilog-AMS LRM 2.4 section 4.3.2: in a digital module's constant
/// expressions too, `log` is the decimal logarithm and `ln` the natural one.
#[test]
fn digital_parameter_log_is_the_decimal_logarithm() {
    let mut harness = Harness::from_source(
        "module parameters;
        parameter real X=1.0e-3;
        parameter real DECADES=log(X);
        parameter real NATURAL=ln(X);
        real decades, natural;
        initial begin decades=DECADES; natural=NATURAL; end
        endmodule",
    );
    expect_finished(harness.start(0));
    assert_eq!(harness.get_real("decades"), 1.0e-3_f64.log10());
    assert_eq!(harness.get_real("decades"), -3.0);
    assert_eq!(harness.get_real("natural"), 1.0e-3_f64.ln());
}

#[test]
fn digital_parameter_failures_retain_the_name_and_shadowed_defaults_are_unused() {
    for value in ["inf", "ln(-1.0)", "$realtime"] {
        let source = format!(
            "module parameters; parameter real BAD={value}; real seen; initial seen=BAD; endmodule"
        );
        let error = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&source)
            .expect_err("a nonfinite or runtime-dependent parameter must be refused")
            .to_string();
        assert!(error.contains("BAD"), "{error}");
    }
    let mut harness = Harness::from_source(
        "module parameters; parameter BAD=1.0/0.0; reg [31:0] seen;
        initial begin : scope integer BAD=3; seen=BAD; end endmodule",
    );
    expect_finished(harness.start(0));
    assert_eq!(harness.get("seen"), format!("{:032b}", 3));
}

#[test]
fn digital_instance_parameter_values_keep_the_child_scope() {
    let mut design = Design::new(
        "module child(q); output [7:0] q; parameter WIDTH=3; assign q=WIDTH+1; endmodule
        module top; parameter WIDTH=9; wire [7:0] a,b;
        child instance1(a); assign b=WIDTH+1; endmodule",
        "top",
    );
    design.start_all();
    design.settle();
    assert_eq!(design.get("a"), "00000100");
    assert_eq!(design.get("b"), "00001010");
}

#[test]
fn realtime_rounds_after_converting_large_ticks_to_module_units() {
    use rspice_veriloga::canonical_ir::DigitalClock;
    for (power, unit) in [
        "1fs", "10fs", "100fs", "1ps", "10ps", "100ps", "1ns", "10ns", "100ns", "1us", "10us",
        "100us", "1ms", "10ms", "100ms", "1s", "10s", "100s",
    ]
    .into_iter()
    .enumerate()
    {
        let mut h = Harness::from_source(&format!(
            "`timescale {unit}/1fs\nmodule wide; real rt; initial rt=$realtime; endmodule"
        ));
        for tick in [
            (1_u64 << 53) - 1,
            (1 << 53) + 1,
            (1 << 53) + 3,
            10_000_000_000_000_001,
            (1 << 63) + 513,
            u64::MAX,
        ] {
            h.store.clock = Some(DigitalClock {
                tick,
                absolute_seconds: format!("{tick}e-15").parse().unwrap(),
            });
            assert!(matches!(h.start(0), DigitalProcessOutcome::Finished));
            let exact = format!("{tick}e-{power}").parse::<f64>().unwrap();
            assert_eq!(h.get_real("rt"), exact, "{tick} fs in {unit}");
        }
    }
}

#[test]
fn digital_clock_queries_preserve_integer_bits_rounding_and_resume_time() {
    use rspice_veriloga::canonical_ir::{CfgValueKind, CfgValueType, DigitalClock};
    let source = "`timescale 10ns/1ps\nmodule clocked;
        reg [63:0] t; reg [31:0] st; reg [127:0] wide; real rt, at;
        initial begin
            t=$time; st=$stime; wide=$time+1; rt=$realtime; at=$abstime;
            #0;
            t=$time; st=$stime; wide=$time+1; rt=$realtime; at=$abstime;
        end endmodule";
    let mut harness = Harness::from_source(source);
    assert!(matches!(
        start(
            &harness.plan,
            &harness.plan.processes[0],
            &mut harness.store
        ),
        Err(DigitalEvalError::ClockUnavailable)
    ));
    harness.store.clock = Some(DigitalClock {
        tick: 14_999,
        absolute_seconds: 14.999e-9,
    });
    let suspension = expect_suspended(harness.start(0));
    assert_eq!(harness.get("t"), format!("{:064b}", 1));
    assert_eq!(harness.get_real("rt"), 1.4999);
    assert_eq!(harness.get_real("at"), 14.999e-9);
    harness.store.clock = Some(DigitalClock {
        tick: 15_000,
        absolute_seconds: 15e-9,
    });
    assert!(matches!(
        harness.resume(0, suspension.resume_state()),
        DigitalProcessOutcome::Finished
    ));
    assert_eq!(harness.get("t"), format!("{:064b}", 2));
    assert_eq!(harness.get("st"), format!("{:032b}", 2));
    assert_eq!(harness.get("wide"), format!("{:0128b}", 3));
    assert_eq!(harness.get_real("rt"), 1.5);
    assert_eq!(harness.get_real("at"), 15e-9);

    // Above the exact f64 integer range, and the specified low-32-bit $stime
    // wraparound. A widened enclosing expression must not widen $stime itself.
    for (tick, low) in [
        (4_294_967_301_u64, 5_u64),
        (9_007_199_254_740_993, 1),
        (u64::MAX, u32::MAX as u64),
    ] {
        let mut wide = Harness::from_source(
            "`timescale 1fs/1fs\nmodule wide; reg [127:0] t, st; initial begin t=$time+128'd1; st=$stime+128'd1; end endmodule",
        );
        wide.store.clock = Some(DigitalClock {
            tick,
            absolute_seconds: tick as f64 * 1e-15,
        });
        assert!(matches!(wide.start(0), DigitalProcessOutcome::Finished));
        assert_eq!(wide.get("t"), format!("{:0128b}", u128::from(tick) + 1));
        assert_eq!(wide.get("st"), format!("{:0128b}", u128::from(low) + 1));
    }
    let mut altered = harness.plan.clone();
    let value = altered.processes[0]
        .function
        .values
        .iter_mut()
        .find(|value| matches!(value.kind, CfgValueKind::DigitalTime { .. }))
        .unwrap();
    value.value_type = CfgValueType::FourState { width: 7 };
    assert!(altered.validate().is_err());
    for function in ["$time", "$stime", "$realtime", "$abstime"] {
        let source = format!("module bad; reg [63:0] q; initial q={function}(1); endmodule");
        assert!(
            VerilogACompiler::default()
                .compile_canonical_ir_module(&source, None)
                .is_err(),
            "{function}"
        );
    }
}

/// A signal store, a nonblocking-update queue, and one slot per driver: the
/// smallest thing that satisfies [`DigitalEnvironment`], and a stand-in for the
/// event kernel's own.
struct Store {
    clock: Option<rspice_veriloga::canonical_ir::DigitalClock>,
    values: Vec<FourStateValue>,
    /// The value of every real net, in the same signal space. A four-state
    /// signal's slot is never read; keeping one table per signal id rather than
    /// a map means a signal has exactly one place its value can be.
    reals: Vec<f64>,
    deferred: Vec<DigitalDeferredUpdate>,
    /// The latest contribution of each driver, which is what a resolver
    /// combines. Kept per driver rather than written into the net, because a
    /// net with two drivers has two contributions and storing one over the
    /// other is the bug the driver identity exists to prevent.
    driven: BTreeMap<DigitalDriverId, DigitalDrive>,
    /// The same, for a real net's drivers.
    driven_reals: BTreeMap<DigitalDriverId, DigitalRealDrive>,
    /// The continuous-domain potential each of the plan's probes reads
    /// (Verilog-AMS LRM 2.4 section 7.3.3), in probe id order.
    ///
    /// `None` until a test samples one in, so that a fixture which forgets to
    /// supply an analog solution is refused by the interpreter rather than
    /// passing against a fabricated zero — the same discipline the real store
    /// applies.
    analog: Vec<Option<f64>>,
    /// The plan's system-call sites, so the store can answer a call the way
    /// its kind says: halt on `$finish`, one output per declared output.
    sites: Vec<DigitalSystemCall>,
    /// Every system call the interpreter made, with its evaluated operands.
    calls: Vec<(DigitalSystemCallId, Vec<DigitalScalar>)>,
}

#[test]
fn digital_clock_queries_compose_with_wide_signed_arithmetic_and_shifts() {
    let mut harness = Harness::from_source(
        "`timescale 1fs/1fs\nmodule wide;
        reg signed [128:0] a,b,d,m,product,fill;
        reg [128:0] u,square,shifted,empty,invalid,unsized_value,decimal_value;
        reg lt,gt,bad; reg [256:0] count;
        initial begin
            a=-129'd7; b=129'd2; d=a/b; m=a%b; product=a*b;
            u=$time+(129'd1<<64); square=u*u;
            count=257'd1; shifted=u<<count;
            count=257'd1<<200; empty=u>>count; fill=a>>>count;
            invalid=u/129'd0; lt=(a<b); gt=(square>u); bad=(129'bx<u);
            unsized_value='h100000000000000000000000000000001;
            decimal_value=129'd340282366920938463463374607431768211457;
        end endmodule",
    );
    harness.store.clock = Some(rspice_veriloga::canonical_ir::DigitalClock {
        tick: 1,
        absolute_seconds: 1e-15,
    });
    assert!(matches!(harness.start(0), DigitalProcessOutcome::Finished));
    assert_eq!(harness.get("u"), format!("{:0129b}", (1u128 << 64) + 1));
    assert_eq!(
        harness.get("square"),
        format!("1{:0128b}", (1u128 << 65) + 1)
    );
    assert_eq!(
        harness.get("shifted"),
        format!("{:0129b}", (1u128 << 65) + 2)
    );
    assert_eq!(harness.get("d"), format!("{}01", "1".repeat(127)));
    assert_eq!(harness.get("m"), "1".repeat(129));
    assert_eq!(harness.get("product"), format!("{}0010", "1".repeat(125)));
    assert_eq!(harness.get("empty"), "0".repeat(129));
    assert_eq!(harness.get("fill"), "1".repeat(129));
    assert_eq!(harness.get("invalid"), "x".repeat(129));
    assert_eq!(harness.get("lt"), "1");
    assert_eq!(harness.get("gt"), "1");
    assert_eq!(harness.get("bad"), "x");
    assert_eq!(
        harness.get("unsized_value"),
        format!("1{}1", "0".repeat(127))
    );
    assert_eq!(harness.get("decimal_value"), harness.get("unsized_value"));
}

impl DigitalEnvironment for Store {
    fn read_clock(&self) -> Option<rspice_veriloga::canonical_ir::DigitalClock> {
        self.clock
    }
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        self.values.get(usize::from(signal)).cloned()
    }

    fn write_signal(&mut self, signal: DigitalSignalId, value: FourStateValue) {
        self.values[usize::from(signal)] = value;
    }

    fn defer_update(&mut self, update: DigitalDeferredUpdate) {
        self.deferred.push(update);
    }

    fn drive_signal(&mut self, drive: DigitalDrive) {
        self.driven.insert(drive.driver, drive);
    }

    fn write_real_signal(&mut self, signal: DigitalSignalId, value: f64) {
        self.reals[usize::from(signal)] = value;
    }

    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        self.reals.get(usize::from(signal)).copied()
    }

    fn drive_real_signal(&mut self, drive: DigitalRealDrive) {
        self.driven_reals.insert(drive.driver, drive);
    }

    fn read_analog_variable(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.read_analog_potential(probe)
    }

    fn read_analog_flow(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.read_analog_potential(probe)
    }

    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.analog.get(usize::from(probe)).copied().flatten()
    }

    /// Records the call; halts where the kind halts; answers output `n` with
    /// the 32-bit value `100 + n`.
    fn system_task(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalTaskOutcome, DigitalEvalError> {
        self.calls.push((site, args.to_vec()));
        let call = &self.sites[site.index()];
        Ok(DigitalTaskOutcome {
            control: if call.kind.halts() {
                DigitalTaskControl::Halt
            } else {
                DigitalTaskControl::Continue
            },
            outputs: scripted_outputs(call),
        })
    }

    /// Records the call and answers 42 (or 0.5 for a real result).
    fn system_function(
        &mut self,
        site: DigitalSystemCallId,
        args: &[DigitalScalar],
    ) -> Result<DigitalFunctionOutcome, DigitalEvalError> {
        self.calls.push((site, args.to_vec()));
        let call = &self.sites[site.index()];
        let value = match call.result {
            Some(DigitalValueClass::FourState { width, .. }) => {
                DigitalScalar::FourState(FourStateValue::from_u64(width, 42))
            }
            Some(DigitalValueClass::Real) => DigitalScalar::Real(0.5),
            None => panic!("a function site declares its result"),
        };
        Ok(DigitalFunctionOutcome {
            value,
            outputs: scripted_outputs(call),
        })
    }
}

fn scripted_outputs(call: &DigitalSystemCall) -> Vec<DigitalScalar> {
    (0..call.outputs)
        .map(|index| DigitalScalar::FourState(FourStateValue::from_u64(32, 100 + u64::from(index))))
        .collect()
}

struct Harness {
    plan: CanonicalDigitalPlan,
    store: Store,
}

impl Harness {
    fn new(section: &str) -> Self {
        Self::from_source(&digital_module(section))
    }

    /// A fixture written as a whole module, with no analog block in it.
    ///
    /// The ownership rule for a module-level `real` (see the `digital_lower`
    /// module documentation) moves one into the discrete domain only in a
    /// module that declares no analog block, so a fixture about real *state*
    /// cannot be built with [`digital_module`], which declares one.
    fn rnm(source: &str) -> Self {
        Self::from_source(source)
    }

    fn from_source(source: &str) -> Self {
        Self::from_module(source, None)
    }

    fn from_module(source: &str, module: Option<&str>) -> Self {
        let plan = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir_module(source, module)
            .expect("fixture must lower to canonical IR")
            .digital;
        Self::from_plan(plan)
    }

    fn from_plan(plan: CanonicalDigitalPlan) -> Self {
        // IEEE 1364-2005 section 4.2.2: a `reg` that nothing has written holds
        // `x`. Starting the store anywhere else would let a test pass because
        // of an initial value the language does not promise.
        let values = plan
            .signals
            .iter()
            .map(|signal| FourStateValue::splat(signal.width, FourStateBit::Unknown))
            .collect();
        // Verilog-AMS LRM 2.4 section 3.7: a `wreal` starts at zero, not at
        // `z`, and that is stated as the *net's* initial value rather than as
        // an absence of drivers.
        let reals = vec![0.0; plan.signals.len()];
        let analog = vec![None; plan.analog_probes.len()];
        let sites = plan.system_calls.clone();
        Self {
            plan,
            store: Store {
                clock: None,
                values,
                reals,
                deferred: Vec::new(),
                driven: BTreeMap::new(),
                driven_reals: BTreeMap::new(),
                analog,
                sites,
                calls: Vec::new(),
            },
        }
    }

    /// The id of the probe a spelling names, as
    /// [`DigitalAnalogProbe::spelling`] renders it.
    fn probe(&self, spelling: &str) -> DigitalAnalogProbeId {
        self.plan
            .analog_probes
            .iter()
            .find(|probe| probe.spelling() == spelling)
            .unwrap_or_else(|| panic!("no analog probe spelled {spelling}"))
            .id
    }

    /// Publish one analog solution's value for a probe.
    fn set_analog(&mut self, spelling: &str, value: f64) {
        let id = self.probe(spelling);
        self.store.analog[usize::from(id)] = Some(value);
    }

    fn signal(&self, name: &str) -> DigitalSignalId {
        self.plan
            .signals
            .iter()
            .find(|signal| signal.name == name)
            .unwrap_or_else(|| panic!("no signal named {name}"))
            .id
    }

    fn set(&mut self, name: &str, spelling: &str) {
        let id = self.signal(name);
        let value = parse_value(spelling);
        assert_eq!(
            value.width(),
            self.plan.signal(id).expect("declared").width,
            "fixture drives `{name}` at the wrong width"
        );
        self.store.values[usize::from(id)] = value;
    }

    fn get(&self, name: &str) -> String {
        let id = self.signal(name);
        self.store.values[usize::from(id)].spelling()
    }

    fn process(&self, index: usize) -> &CfgDigitalProcess {
        &self.plan.processes[index]
    }

    fn start(&mut self, index: usize) -> DigitalProcessOutcome {
        start(&self.plan, &self.plan.processes[index], &mut self.store)
            .expect("the process must run")
    }

    fn resume(&mut self, index: usize, state: &DigitalResumeState) -> DigitalProcessOutcome {
        resume(
            &self.plan,
            &self.plan.processes[index],
            state,
            &mut self.store,
        )
        .expect("the process must resume")
    }

    /// Run the only process to its first stop.
    fn run(&mut self) -> DigitalProcessOutcome {
        assert_eq!(
            self.plan.processes.len(),
            1,
            "fixture must have exactly one process"
        );
        self.start(0)
    }

    /// Drain the nonblocking region, in the order the updates were scheduled.
    fn flush_nonblocking(&mut self) {
        let (updates, delayed): (Vec<_>, Vec<_>) = std::mem::take(&mut self.store.deferred)
            .into_iter()
            .partition(|update| matches!(update.wait, None | Some(DigitalWaitRequest::Delay(0))));
        self.store.deferred = delayed;
        for update in &updates {
            assert_eq!(update.region, DigitalSchedulingRegion::NonBlockingAssign);
            apply_deferred(&self.plan, &mut self.store, update).expect("update must apply");
        }
    }

    fn deferred_count(&self) -> usize {
        self.store.deferred.len()
    }

    /// Settle the nets every driver contributed to.
    ///
    /// Resolution proper is the kernel's — combining two drivers of one net is
    /// a table over the whole net — so this stand-in refuses to guess: a net
    /// with one driver resolves to that driver's contribution, and a net with
    /// two is a fixture this harness will not pretend to run.
    fn resolve_drivers(&mut self) {
        let drives: Vec<DigitalDrive> = self.store.driven.values().cloned().collect();
        for drive in drives {
            publish_single_driver(&self.plan, &mut self.store, &drive);
        }
    }

    fn drive_count(&self) -> usize {
        self.store.driven.len()
    }

    /// Force a real net from outside, as a stimulus generator would.
    fn set_real(&mut self, name: &str, value: f64) {
        let id = self.signal(name);
        assert!(
            self.plan.signal(id).expect("declared").kind.is_real(),
            "`{name}` is not a real net"
        );
        self.store.reals[usize::from(id)] = value;
    }

    fn get_real(&self, name: &str) -> f64 {
        self.store.reals[usize::from(self.signal(name))]
    }

    /// Settle the single-driver real nets every driver contributed to.
    ///
    /// The same stand-in `resolve_drivers` is, and refusing for the same
    /// reason: Verilog-AMS LRM 2.4 section 6.5.3 gives a `wreal` one driver,
    /// and combining several is the kernel's fold rather than this harness's.
    fn resolve_real_drivers(&mut self) {
        let drives: Vec<DigitalRealDrive> = self.store.driven_reals.values().cloned().collect();
        for drive in drives {
            let count = self.plan.drivers_of(drive.driver.signal).count();
            assert_eq!(
                count, 1,
                "multi-driver resolution belongs to the kernel; signal {:?} has {count} drivers",
                drive.driver.signal
            );
            self.store.reals[usize::from(drive.driver.signal)] = drive.value;
        }
    }
}

/// The compiler fixtures only support one driver per net. Publish that
/// contribution over Z; a net drive is never a procedural/deferred variable
/// write. Multi-driver resolution is exercised by the core's real store.
fn publish_single_driver(plan: &CanonicalDigitalPlan, store: &mut Store, drive: &DigitalDrive) {
    let signal = plan.signal(drive.driver.signal).unwrap();
    assert!(!signal.procedurally_assignable && !signal.kind.is_real());
    assert_eq!(
        plan.drivers_of(signal.id).count(),
        1,
        "multi-driver resolution belongs to the kernel"
    );
    assert_eq!(drive.target.signal, signal.id);
    let low = i128::from(drive.target.select.low_position(signal.declared_range()));
    let mut contribution = FourStateValue::splat(signal.width, FourStateBit::HighImpedance);
    for bit in 0..signal.width {
        let offset = i128::from(bit) - low;
        if (0..i128::from(drive.value.width())).contains(&offset) {
            contribution.set_bit(bit, drive.value.bit(offset as u32));
        }
    }
    store.values[usize::from(signal.id)] = contribution;
}

fn expect_finished(outcome: DigitalProcessOutcome) {
    assert!(
        matches!(outcome, DigitalProcessOutcome::Finished),
        "expected the process to finish, got {outcome:?}"
    );
}

fn expect_suspended(outcome: DigitalProcessOutcome) -> DigitalSuspension {
    match outcome {
        DigitalProcessOutcome::Suspended(suspension) => suspension,
        outcome => panic!("expected the process to suspend, got {outcome:?}"),
    }
}

// ===========================================================================
// Nonblocking assignment (IEEE 1364-2005 sections 9.2.2, 11.4.1)
// ===========================================================================

/// The canonical statement of what a nonblocking assignment is: both right-hand
/// sides are evaluated where they are written, and neither update is visible
/// until the region drains, so the two values cross.
///
/// This is the test that would fail if the interpreter applied a `<=` where it
/// appeared, and no amount of ordinary logic would notice the difference.
#[test]
fn nonblocking_assignments_in_one_slot_swap() {
    let mut harness = Harness::new(
        "    reg a, b;\n\
     \x20   initial begin a <= b; b <= a; end",
    );
    harness.set("a", "0");
    harness.set("b", "1");

    expect_finished(harness.run());

    // Nothing has landed yet: the process is over and both signals still hold
    // what they held before it ran.
    assert_eq!(harness.get("a"), "0");
    assert_eq!(harness.get("b"), "1");
    assert_eq!(harness.deferred_count(), 2);

    harness.flush_nonblocking();
    assert_eq!(harness.get("a"), "1");
    assert_eq!(harness.get("b"), "0");
}

/// Section 9.2.1: a blocking assignment takes effect before the next statement,
/// so the second statement reads the value the first one wrote.
#[test]
fn blocking_assignments_are_visible_to_the_next_statement() {
    let mut harness = Harness::new(
        "    reg a, b, c;\n\
     \x20   initial begin a = b; c = a; end",
    );
    harness.set("a", "0");
    harness.set("b", "1");
    harness.set("c", "0");

    expect_finished(harness.run());

    assert_eq!(harness.get("a"), "1");
    assert_eq!(harness.get("c"), "1", "`c` read the new `a`");
    assert_eq!(harness.deferred_count(), 0, "no update was deferred");
}

/// The same two statements with `<=` produce a different, observable answer:
/// `c` reads the *old* `a`. This is the pair that makes the distinction a
/// semantic one rather than a spelling.
#[test]
fn the_nonblocking_form_of_the_same_pair_reads_the_old_value() {
    let mut harness = Harness::new(
        "    reg a, b, c;\n\
     \x20   initial begin a <= b; c <= a; end",
    );
    harness.set("a", "0");
    harness.set("b", "1");
    harness.set("c", "0");

    expect_finished(harness.run());
    harness.flush_nonblocking();

    assert_eq!(harness.get("a"), "1");
    assert_eq!(
        harness.get("c"),
        "0",
        "`c` read the `a` from before the slot"
    );
}

/// Section 11.4.1 applies the update to the *left-hand side*, not to a snapshot
/// of the whole signal. Two nonblocking writes to different bits of one signal
/// in one slot therefore both survive; a deferred update that carried a whole
/// value would lose the first.
#[test]
fn two_nonblocking_bit_writes_to_one_signal_both_land() {
    let mut harness = Harness::new(
        "    reg [1:0] q;\n\
     \x20   initial begin q[0] <= 1'b1; q[1] <= 1'b1; end",
    );
    harness.set("q", "00");

    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "00");

    harness.flush_nonblocking();
    assert_eq!(harness.get("q"), "11");
}

// ===========================================================================
// Assignment-context width (IEEE 1364-2005 section 5.2.1)
// ===========================================================================

/// Section 5.2.1: a narrow right-hand side is zero-extended at the assignment.
///
/// Zero-extended, specifically — the leading `1` of `10xz` does not propagate,
/// and neither would a leading `x`. That is the section 3.5.1 literal-padding
/// rule, which applies to source text and not to assignments, and confusing the
/// two is the whole reason this test names both.
#[test]
fn a_narrow_value_zero_fills_into_a_wider_register() {
    let mut harness = Harness::new(
        "    reg [3:0] narrow;\n\
     \x20   reg [7:0] wide;\n\
     \x20   initial wide = narrow;",
    );
    harness.set("narrow", "10xz");
    harness.set("wide", "11111111");

    expect_finished(harness.run());
    assert_eq!(harness.get("wide"), "000010xz");
}

/// Section 5.2.1: a wide right-hand side is truncated from the left, keeping
/// the least significant bits.
#[test]
fn a_wide_value_truncates_from_the_left_into_a_narrower_register() {
    let mut harness = Harness::new(
        "    reg [3:0] narrow;\n\
     \x20   reg [7:0] wide;\n\
     \x20   initial narrow = wide;",
    );
    harness.set("wide", "10xz0011");
    harness.set("narrow", "1111");

    expect_finished(harness.run());
    assert_eq!(harness.get("narrow"), "0011");
}

/// The resize is the *target's* width, not the signal's: assigning to one bit
/// of a register resizes the right-hand side to one bit and leaves every other
/// bit of the register alone.
#[test]
fn a_bit_select_target_resizes_to_one_bit_and_leaves_the_rest() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
     \x20   reg [3:0] source;\n\
     \x20   initial q[2] = source;",
    );
    harness.set("q", "0000");
    harness.set("source", "1011");

    expect_finished(harness.run());
    // The low bit of `source` is the one bit that fits, and it lands at 2.
    assert_eq!(harness.get("q"), "0100");
}

/// A part-select target takes the width the select names, and the same
/// zero-fill rule inside it.
#[test]
fn a_part_select_target_resizes_to_the_selected_width() {
    let mut harness = Harness::new(
        "    reg [7:0] q;\n\
     \x20   reg [1:0] source;\n\
     \x20   initial q[5:2] = source;",
    );
    harness.set("q", "00000000");
    harness.set("source", "11");

    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "00001100");
}

/// The assignment context of a concatenation target is the *whole* left-hand
/// side, so a narrow right-hand side zero-extends across it and the top
/// element gets a 0 rather than the `x` that slicing an unresized value yields.
///
/// One bit into `{carry, sum}` is the smallest case that tells the two
/// readings apart, and the reading being frozen is section 5.2.1's: the width
/// of the assignment is the sum of the target's parts.
#[test]
fn a_narrow_value_zero_fills_across_a_concatenation_target() {
    let mut harness = Harness::new(
        "    reg carry, sum, src;\n\
     \x20   initial {carry, sum} = src;",
    );
    harness.set("src", "1");
    harness.set("carry", "x");
    harness.set("sum", "x");

    expect_finished(harness.run());
    assert_eq!(harness.get("carry"), "0", "the extension is zero, not `x`");
    assert_eq!(harness.get("sum"), "1");
}

/// The same target with an unsized literal, which section 3.5.1 gives 32 bits.
/// It reaches the right answer through truncation rather than extension, which
/// is why it cannot stand in for the test above — a lowering that never
/// extends still passes this one.
#[test]
fn an_unsized_literal_into_a_concatenation_target_truncates_to_it() {
    let mut harness = Harness::new(
        "    reg carry, sum;\n\
     \x20   initial {carry, sum} = 1;",
    );
    harness.set("carry", "x");
    harness.set("sum", "x");

    expect_finished(harness.run());
    assert_eq!(harness.get("carry"), "0");
    assert_eq!(harness.get("sum"), "1");
}

/// And the other direction: a wide right-hand side is truncated from the left
/// across the concatenation, keeping the least significant bits, which are then
/// distributed over the elements from the most significant end down.
#[test]
fn a_wide_value_truncates_from_the_left_into_a_concatenation_target() {
    let mut harness = Harness::new(
        "    reg [1:0] hi, lo;\n\
     \x20   reg [7:0] src;\n\
     \x20   initial {hi, lo} = src;",
    );
    harness.set("src", "1011xz01");
    harness.set("hi", "11");
    harness.set("lo", "11");

    expect_finished(harness.run());
    // The low four bits are `xz01`; `hi` takes the upper pair of those.
    assert_eq!(harness.get("hi"), "xz");
    assert_eq!(harness.get("lo"), "01");
}

/// Extension across a concatenation is the same in the nonblocking form, which
/// resizes when the statement runs rather than when the update lands.
#[test]
fn a_concatenation_target_extends_the_same_way_nonblocking() {
    let mut harness = Harness::new(
        "    reg [1:0] hi;\n\
     \x20   reg lo, src;\n\
     \x20   initial {hi, lo} <= src;",
    );
    harness.set("src", "1");
    harness.set("hi", "11");
    harness.set("lo", "0");

    expect_finished(harness.run());
    assert_eq!(harness.get("hi"), "11", "nothing has landed yet");

    harness.flush_nonblocking();
    assert_eq!(harness.get("hi"), "00");
    assert_eq!(harness.get("lo"), "1");
}

// ===========================================================================
// Context-determined expression width (IEEE 1364-2005 section 5.4.1)
// ===========================================================================
//
// Section 5.2.1's resize, above, is the *last* step. Section 5.4.1 is the one
// before it, and the two are easy to confuse into a wrong answer: the
// assignment's left-hand side is part of the expression's context, so the
// operands of a context-determined operator are extended to the width of the
// largest expression *including the target* and the operation is performed at
// that width. Computing at the operand width and widening afterwards loses the
// bits the wider target was written to hold — which is a wrong number rather
// than a refused one, and is what every test in this section pins.

/// The headline case. `4'b1111 * 4'b1111` is 225, which needs eight bits; the
/// target has eight, so section 5.4.1 makes the multiplication eight bits wide
/// and the answer is `8'b11100001`.
///
/// Multiplying at the operand width first gives `225 mod 16 = 1`, then widens
/// that to `8'b00000001`. The two readings differ in every bit above the
/// bottom nibble, which is what makes this the clearest statement of the rule.
#[test]
fn a_product_is_computed_at_the_width_of_its_assignment_target() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b;\n\
     \x20   reg [7:0] product;\n\
     \x20   initial product = a * b;",
    );
    harness.set("a", "1111");
    harness.set("b", "1111");

    expect_finished(harness.run());
    // 15 * 15 = 225 = 0xE1.
    assert_eq!(harness.get("product"), "11100001");
}

/// One bit of target beyond the operands is enough: `15 + 15 = 30` needs five,
/// and a five-bit target gives the addition five bits, so the carry survives.
#[test]
fn an_addition_keeps_the_carry_the_wider_target_has_room_for() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b;\n\
     \x20   reg [4:0] product;\n\
     \x20   initial product = a + b;",
    );
    harness.set("a", "1111");
    harness.set("b", "1111");

    expect_finished(harness.run());
    // 15 + 15 = 30 = 5'b11110. Adding at four bits gives 14, then zero-extends
    // to `5'b01110` — the dropped carry.
    assert_eq!(harness.get("product"), "11110");
}

/// Table 5-22 gives `<<` a result the size of its *left* operand, and the left
/// operand is context-determined. So an eight-bit target makes `a` eight bits
/// before the shift, and a bit shifted past bit 3 is still there.
///
/// The right operand is self-determined and takes no part in this; the shift
/// count is a number of positions, not a value being combined.
#[test]
fn a_left_shift_happens_at_the_target_width_not_the_operand_width() {
    let mut harness = Harness::new(
        "    reg [3:0] a;\n\
     \x20   reg [7:0] product;\n\
     \x20   initial product = a << 5;",
    );
    harness.set("a", "0001");

    expect_finished(harness.run());
    // Bit 0 moves to bit 5. Shifting a four-bit `a` first shifts every bit out
    // and leaves `4'b0000`, which widens to zero.
    assert_eq!(harness.get("product"), "00100000");
}

/// The classic pin on the other side of the rule: section 5.4.1 makes *every*
/// operand of a concatenation self-determined, so the outer context does not
/// reach into one. `b + c` inside `{a, b + c}` is four bits wide whatever the
/// target is, and the sum wraps.
///
/// This is the test that fails if "context" is implemented as a width pushed
/// down the whole tree rather than one stopped at the operators that stop it.
#[test]
fn a_concatenation_operand_is_self_determined_and_wraps() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b, c;\n\
     \x20   reg [15:0] product;\n\
     \x20   initial product = {a, b + c};",
    );
    harness.set("a", "1010");
    harness.set("b", "1111");
    harness.set("c", "0001");

    expect_finished(harness.run());
    // `b + c` is `16 mod 16 = 0` at four bits. The concatenation is eight bits
    // wide, and section 5.2.1 zero-extends it into the sixteen-bit target.
    assert_eq!(harness.get("product"), "0000000010100000");
}

/// A comparison's operands form their own context: they are sized to each
/// other and to nothing else, and the one-bit result is self-determined.
///
/// `a == b` with a four-bit `a` and an eight-bit `b` compares them at eight
/// bits — so a `b` whose high nibble is set is *not* equal to any `a` — and a
/// sixteen-bit target changes neither the comparison nor the width of its
/// answer.
#[test]
fn a_comparison_sizes_its_operands_to_each_other_only() {
    let mut harness = Harness::new(
        "    reg [3:0] a;\n\
     \x20   reg [7:0] b;\n\
     \x20   reg [15:0] product;\n\
     \x20   initial product = a == b;",
    );
    harness.set("a", "1111");
    harness.set("b", "00001111");

    expect_finished(harness.run());
    assert_eq!(
        harness.get("product"),
        "0000000000000001",
        "equal at eight bits"
    );

    harness.set("b", "10001111");
    expect_finished(harness.run());
    assert_eq!(
        harness.get("product"),
        "0000000000000000",
        "the high nibble of `b` is part of the comparison"
    );
}

/// Section 5.4.1: an unsized literal is at least 32 bits, and takes the context
/// size when the context is larger.
///
/// `1 << 35` is the smallest expression that tells the two readings apart. The
/// literal is the shift's left operand, which is context-determined, so a
/// 40-bit target makes it forty bits and bit 0 survives its journey to bit 35.
/// A literal frozen at thirty-two bits shifts every bit out and leaves zero.
#[test]
fn an_unsized_literal_takes_a_context_wider_than_thirty_two_bits() {
    let mut harness = Harness::new(
        "    reg [39:0] product;\n\
     \x20   initial product = 1 << 35;",
    );

    expect_finished(harness.run());
    let mut expected = String::from("0000");
    expected.push('1');
    expected.push_str(&"0".repeat(35));
    assert_eq!(expected.len(), 40);
    assert_eq!(
        harness.get("product"),
        expected,
        "bit 35 is set and nothing else"
    );
}

/// A concatenation's operands are self-determined, and its width is theirs,
/// so section 5.1.14 allows no unsized literal among them: `{a, 1}` has no
/// width to run with, and is refused at the literal.
#[test]
fn an_unsized_literal_in_a_concatenation_is_refused() {
    let error = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(&digital_module(
            "    reg [3:0] a;\n\
         \x20   reg [35:0] product;\n\
         \x20   initial product = {a, 1};",
        ))
        .expect_err("an unsized concatenation operand must be refused")
        .to_string();
    assert!(
        error.contains("The unsized constant `1`") && error.contains("section 5.1.14"),
        "{error}"
    );
}

/// Table 5-22 gives `~i` the size of `i`, and makes `i` context-determined.
/// So `~(a == b)` in an eight-bit target is a comparison producing one bit,
/// zero-extended to eight, and *then* inverted — `8'b11111110`, not the
/// `8'b00000000` that inverting one bit and widening afterwards gives.
///
/// The distinction is invisible for a wide operand and total for a narrow one,
/// which is why the operand here is a comparison rather than a register.
#[test]
fn a_bitwise_not_inverts_at_the_context_width() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b;\n\
     \x20   reg [7:0] product;\n\
     \x20   initial product = ~(a == b);",
    );
    harness.set("a", "0110");
    harness.set("b", "0110");

    expect_finished(harness.run());
    assert_eq!(harness.get("product"), "11111110");
}

/// Both arms of `?:` are context-determined and the condition is not. The
/// selected arm is therefore computed at the target's width, which is the same
/// rule as the bare operator — a conditional does not become a place where the
/// context is dropped.
#[test]
fn both_arms_of_a_conditional_take_the_context_width() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b;\n\
     \x20   reg sel;\n\
     \x20   reg [7:0] product;\n\
     \x20   initial product = sel ? a * b : a + b;",
    );
    harness.set("a", "1111");
    harness.set("b", "1111");
    harness.set("sel", "1");

    expect_finished(harness.run());
    assert_eq!(harness.get("product"), "11100001", "225 at eight bits");

    harness.set("sel", "0");
    expect_finished(harness.run());
    assert_eq!(harness.get("product"), "00011110", "30 at eight bits");
}

/// A continuous assignment carries the same context as a procedural one: the
/// driver's target is its left-hand side, and section 5.4.1 does not
/// distinguish the two forms.
#[test]
fn a_continuous_assignment_sizes_its_expression_to_the_driven_net() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b;\n\
     \x20   wire [7:0] product;\n\
     \x20   assign product = a * b;",
    );
    harness.set("a", "1111");
    harness.set("b", "1111");

    // The driver evaluates before it waits, so the contribution is already
    // published when the process suspends on its operands.
    expect_suspended(harness.start(0));
    harness.resolve_drivers();
    assert_eq!(harness.get("product"), "11100001");
}

/// A narrower target still truncates, which is section 5.2.1's step surviving
/// underneath section 5.4.1's. The expression is sized to the *largest* of the
/// operands and the target, so a two-bit target does not shrink a four-bit
/// addition — it takes the low two bits of it.
#[test]
fn a_narrower_target_truncates_a_wider_expression() {
    let mut harness = Harness::new(
        "    reg [3:0] a, b;\n\
     \x20   reg [1:0] product;\n\
     \x20   initial product = a + b;",
    );
    harness.set("a", "1111");
    harness.set("b", "0011");

    expect_finished(harness.run());
    // 15 + 3 = 18, which is `4'b0010` at four bits; the low two bits are `10`.
    assert_eq!(harness.get("product"), "10");
}

// ===========================================================================
// Unknown propagation (IEEE 1364-2005 section 4.1)
// ===========================================================================

/// Every lowered operator class, against the section 4.1 tables, on one pair of
/// operands chosen so that each of `0`, `1`, `x` and `z` meets each of the
/// others.
///
/// The expected spellings are written out rather than computed from the shared
/// tables. Computing them would check that the interpreter calls the table it
/// calls, which is not in doubt; writing them out checks that it calls the
/// right one, and that the value reached the write at the right width.
#[test]
fn unknown_bits_propagate_through_every_wide_operator() {
    // l = 1100, r = 1x0z: the column pairs are 1&1, 1&x, 0&0, 0&z.
    let cases = [
        // Section 4.1.9, bitwise.
        ("l & r", "1x00"),
        // `1|x` is 1 because 1 controls OR; `0|z` is x because 0 does not.
        ("l | r", "110x"),
        ("l ^ r", "0x0x"),
        ("~r", "0x1x"),
        // Section 4.1.5: one unknown bit makes the whole result unknown, at the
        // operand width rather than one bit.
        ("l + r", "xxxx"),
        ("l - r", "xxxx"),
        ("l * r", "xxxx"),
        // Section 4.1.12: an unknown shift *count* poisons everything, while an
        // unknown bit in the shifted value merely moves.
        ("l << r", "xxxx"),
        ("r << 4'b0001", "x0z0"),
        ("r >> 4'b0001", "01x0"),
        // Section 4.1.14 and 4.2.1.
        ("{l[3:2], r[1:0]}", "110z"),
    ];
    for (expression, expected) in cases {
        let mut harness = Harness::new(&format!(
            "    reg [3:0] l, r, y;\n\
         \x20   initial y = {expression};"
        ));
        harness.set("l", "1100");
        harness.set("r", "1x0z");
        harness.set("y", "0000");
        expect_finished(harness.run());
        assert_eq!(harness.get("y"), expected, "`{expression}`");
    }
}

/// The operator classes whose result is one bit, section 4.1.6 through 4.1.8.
#[test]
fn unknown_bits_propagate_through_every_scalar_operator() {
    let cases = [
        // Section 4.1.7: `==` is unknown if *either* operand has an unknown
        // bit, even though the known bits already disagree. This is the rule
        // that makes `==` useless for detecting `x`.
        ("l == r", "x"),
        ("l != r", "x"),
        // Section 4.1.6, relational.
        ("l < r", "x"),
        ("l >= r", "x"),
        // Section 4.1.8: a logical operator works on truth values, and both `l`
        // and `r` have a `1` in them, so both are true whatever else they hold.
        // An unknown bit does not make a value ambiguous when a `1` settles it.
        ("l && r", "1"),
        ("l || r", "1"),
        ("!l", "0"),
        // `u4` is the ambiguous one: unknown bits and no `1` to settle them, so
        // its truth value is `x`. The controlling values still dominate — `x &&
        // 0` is 0 because 0 controls AND — but `x || 0` stays unknown.
        ("z4 && u4", "0"),
        ("z4 || u4", "x"),
        ("u4 && l", "x"),
        ("!u4", "x"),
        ("!z4", "1"),
    ];
    for (expression, expected) in cases {
        let mut harness = Harness::new(&format!(
            "    reg [3:0] l, r, z4, u4;\n\
         \x20   reg y;\n\
         \x20   initial y = {expression};"
        ));
        harness.set("l", "1100");
        harness.set("r", "1x0z");
        harness.set("z4", "0000");
        harness.set("u4", "00x0");
        harness.set("y", "0");
        expect_finished(harness.run());
        assert_eq!(harness.get("y"), expected, "`{expression}`");
    }
}

/// Section 4.1.13: a conditional *expression* with an ambiguous condition
/// evaluates both arms and merges them, keeping the bits they agree on.
///
/// Distinct from the conditional *statement*, which takes the else branch — the
/// standard treats the two differently and the next test pins the other half.
#[test]
fn a_conditional_expression_merges_its_arms_when_the_condition_is_unknown() {
    let mut harness = Harness::new(
        "    reg c;\n\
     \x20   reg [3:0] a, b, y;\n\
     \x20   initial y = c ? a : b;",
    );
    harness.set("a", "1100");
    harness.set("b", "1010");
    harness.set("y", "0000");

    harness.set("c", "1");
    expect_finished(harness.run());
    assert_eq!(harness.get("y"), "1100");

    harness.set("c", "0");
    expect_finished(harness.run());
    assert_eq!(harness.get("y"), "1010");

    // Neither arm is chosen: bit 3 is 1 in both and bit 0 is 0 in both, so
    // those survive; the two middle bits disagree and become `x`.
    harness.set("c", "x");
    expect_finished(harness.run());
    assert_eq!(harness.get("y"), "1xx0");
}

// ===========================================================================
// Conditional statements (IEEE 1364-2005 section 9.4)
// ===========================================================================

/// Section 9.4: the first statement runs only if the condition is true, where
/// true means a nonzero *known* value. A condition that is `x` or `z` is not
/// true, so the `else` runs — the same path a plain zero takes.
///
/// This is the reading being frozen. The lowering emits a plain
/// `CfgTerminator::Branch` and says nothing about ambiguous conditions, so the
/// choice is the interpreter's to make and this is where it is written down.
#[test]
fn an_ambiguous_condition_takes_the_else_branch() {
    for (condition, expected) in [("1", "1"), ("0", "0"), ("x", "0"), ("z", "0")] {
        let mut harness = Harness::new(
            "    reg c, y;\n\
         \x20   initial if (c) y = 1'b1; else y = 1'b0;",
        );
        harness.set("c", condition);
        harness.set("y", "x");
        expect_finished(harness.run());
        assert_eq!(harness.get("y"), expected, "condition `{condition}`");
    }
}

/// A wide condition is reduced by its truth value, section 4.1.8: any `1` makes
/// it true, all `0` makes it false, and an unknown bit with no `1` to settle it
/// leaves it ambiguous — which section 9.4 then sends to the `else`.
#[test]
fn a_wide_condition_is_reduced_by_its_truth_value() {
    for (condition, expected) in [
        ("0010", "1"),
        ("0000", "0"),
        ("00x0", "0"),
        ("00z0", "0"),
        // A `1` settles the question even beside an unknown bit.
        ("10x0", "1"),
    ] {
        let mut harness = Harness::new(
            "    reg [3:0] c;\n\
         \x20   reg y;\n\
         \x20   initial if (c) y = 1'b1; else y = 1'b0;",
        );
        harness.set("c", condition);
        harness.set("y", "x");
        expect_finished(harness.run());
        assert_eq!(harness.get("y"), expected, "condition `{condition}`");
    }
}

/// A `case` selects by equality, so section 4.1.7's rule reaches it: a selector
/// with an unknown bit matches no item and falls to the default, because every
/// comparison it makes is `x` and section 9.4 sends every one of those to the
/// else.
///
/// The chain is what the lowering emits — `case` becomes a branch chain — so
/// this also pins that the chain terminates where the author's `default` is.
#[test]
fn a_case_selector_with_an_unknown_bit_falls_to_the_default() {
    for (selector, expected) in [("00", "1"), ("01", "0"), ("10", "x"), ("0x", "x")] {
        let mut harness = Harness::new(
            "    reg [1:0] sel;\n\
         \x20   reg q;\n\
         \x20   always @* case (sel) 2'b00: q = 1'b1; 2'b01: q = 1'b0; \
             default: q = 1'bx; endcase",
        );
        harness.set("sel", selector);
        harness.set("q", "0");

        // The process opens with `@*`, so it suspends before its body; the body
        // runs on the resumption the sensitivity would have caused.
        let suspension = expect_suspended(harness.run());
        let state = suspension.resume_state().clone();
        expect_suspended(harness.resume(0, &state));

        assert_eq!(harness.get("q"), expected, "selector `{selector}`");
    }
}

/// Section 9.5: a `case` item is matched bit by bit *including* `x` and `z`,
/// which is an identity comparison and not `==`.
///
/// The distinction is invisible until a label carries an unknown digit: `==`
/// makes every comparison against an `x` unknown, so `2'bx0` would match
/// nothing and fall to the default. The standard matches it against a selector
/// of `x0` and no other.
#[test]
fn a_case_item_matches_unknown_digits_by_identity() {
    for (selector, expected) in [("x0", "1"), ("00", "0"), ("10", "0"), ("xx", "0")] {
        let mut harness = Harness::new(
            "    reg [1:0] sel;\n\
         \x20   reg q;\n\
         \x20   initial case (sel) 2'bx0: q = 1'b1; default: q = 1'b0; endcase",
        );
        harness.set("sel", selector);
        harness.set("q", "x");
        expect_finished(harness.run());
        assert_eq!(harness.get("q"), expected, "selector `{selector}`");
    }
}

/// Section 9.5.1: `casez` ignores the positions where either operand holds `z`
/// — `?` in a literal is `z` — and compares the rest by identity.
///
/// "Either operand" is the part that is easy to get wrong: a `z` in the
/// *selector* is a don't-care too, not a value that fails to match. Both
/// directions are covered here.
#[test]
fn casez_ignores_high_impedance_positions_in_either_operand() {
    for (selector, expected) in [
        // The label is `1?`, so bit 0 is ignored and bit 1 must be 1.
        ("10", "1"),
        ("11", "1"),
        ("1x", "1"),
        ("1z", "1"),
        ("00", "0"),
        // An `x` in the selector is *not* a don't-care for `casez`.
        ("x0", "0"),
        // A `z` in the selector is, so this matches the `1?` arm at bit 1.
        ("z1", "1"),
    ] {
        let mut harness = Harness::new(
            "    reg [1:0] sel;\n\
         \x20   reg q;\n\
         \x20   initial casez (sel) 2'b1?: q = 1'b1; default: q = 1'b0; endcase",
        );
        harness.set("sel", selector);
        harness.set("q", "x");
        expect_finished(harness.run());
        assert_eq!(harness.get("q"), expected, "casez selector `{selector}`");
    }
}

/// Section 9.5.1: `casex` ignores `x` as well, which is the whole difference
/// between the two forms. The same selectors that `casez` rejects for holding
/// an `x` are matched here.
#[test]
fn casex_ignores_unknown_positions_as_well() {
    for (selector, expected) in [("10", "1"), ("x0", "1"), ("z0", "1"), ("00", "0")] {
        let mut harness = Harness::new(
            "    reg [1:0] sel;\n\
         \x20   reg q;\n\
         \x20   initial casex (sel) 2'b1?: q = 1'b1; default: q = 1'b0; endcase",
        );
        harness.set("sel", selector);
        harness.set("q", "x");
        expect_finished(harness.run());
        assert_eq!(harness.get("q"), expected, "casex selector `{selector}`");
    }
}

/// A match test yields a bit, never an unknown one, so an arm is taken or it is
/// not. This is what makes `casez` usable for decoding a bus that holds `x`
/// where `==` is not.
#[test]
fn a_wildcard_arm_is_taken_even_when_the_selector_is_all_unknown() {
    let mut harness = Harness::new(
        "    reg [1:0] sel;\n\
     \x20   reg q;\n\
     \x20   initial casex (sel) 2'b??: q = 1'b1; default: q = 1'b0; endcase",
    );
    harness.set("sel", "xx");
    harness.set("q", "0");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1");
}

// ===========================================================================
// Process-local variables and loops (IEEE 1364-2005 sections 9.6, 9.8.1)
// ===========================================================================

/// A variable declared inside the process is the process's own: it merges
/// through block parameters rather than through the signal store, and nothing
/// outside the process can see it.
#[test]
fn a_process_local_carries_a_value_between_statements() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
     \x20   initial begin : work\n\
     \x20       integer i;\n\
     \x20       i = 4'b0011;\n\
     \x20       i = i + 1;\n\
     \x20       q = i;\n\
     \x20   end",
    );
    harness.set("q", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "0100");
}

/// A static local initializer runs at process startup, and a local with none
/// starts at `x` (IEEE 1364-2005 section 4.2.2).
#[test]
fn a_process_local_starts_at_its_initializer_or_at_unknown() {
    let mut harness = Harness::new(
        "    reg [3:0] initialized, bare;\n\
     \x20   initial begin : work\n\
     \x20       reg [3:0] a = 4'b1010;\n\
     \x20       reg [3:0] b;\n\
     \x20       initialized = a;\n\
     \x20       bare = b;\n\
     \x20   end",
    );
    harness.set("initialized", "0000");
    harness.set("bare", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("initialized"), "1010");
    assert_eq!(harness.get("bare"), "xxxx");
}

/// Section 9.8.1: a name declared in a block shadows a module signal of the
/// same name for the extent of the block. The signal keeps its value, which is
/// how the test tells the two apart.
#[test]
fn a_process_local_shadows_a_module_signal_of_the_same_name() {
    let mut harness = Harness::new(
        "    reg [3:0] shared, observed;\n\
     \x20   initial begin : work\n\
     \x20       reg [3:0] shared;\n\
     \x20       shared = 4'b1111;\n\
     \x20       observed = shared;\n\
     \x20   end",
    );
    harness.set("shared", "0000");
    harness.set("observed", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("observed"), "1111", "the local was read");
    assert_eq!(
        harness.get("shared"),
        "0000",
        "the module signal was not written"
    );
}

/// Section 9.6.2: `for` runs its initialization once, tests before each pass,
/// and updates at the end of one. The counter is an ordinary process-local, so
/// the loop needs no mechanism of its own.
///
/// The counter is used as a shift count rather than as a bit index, because a
/// select whose bounds are not constant is still refused — a write target is a
/// compile-time `DigitalWriteSelect`, and a runtime one is a different node.
#[test]
fn a_for_loop_runs_its_body_once_per_pass() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
     \x20   initial begin : work\n\
     \x20       integer i;\n\
     \x20       q = 4'b0000;\n\
     \x20       for (i = 0; i < 4; i = i + 1) q = q | (4'b0001 << i);\n\
     \x20   end",
    );
    harness.set("q", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1111");
}

/// A process-local index is evaluated on every loop iteration.
#[test]
fn a_select_indexed_by_a_process_local_follows_the_counter() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
         \x20   initial begin : work\n\
         \x20       integer i;\n\
         \x20       for (i = 0; i < 4; i = i + 1) q[i] = 1'b1;\n\
         \x20   end",
    );
    harness.set("q", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1111");
}

/// A `for` whose condition is false at the start runs its body no times.
#[test]
fn a_for_loop_with_a_false_condition_never_enters_its_body() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
     \x20   initial begin : work\n\
     \x20       integer i;\n\
     \x20       q = 4'b0000;\n\
     \x20       for (i = 4; i < 4; i = i + 1) q = 4'b1111;\n\
     \x20   end",
    );
    harness.set("q", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "0000");
}

/// `while` tests before each pass, over a counter the body moves.
#[test]
fn a_while_loop_tests_before_each_pass() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
     \x20   initial begin : work\n\
     \x20       integer i;\n\
     \x20       q = 4'b0000;\n\
     \x20       i = 0;\n\
     \x20       while (i < 3) begin q = q + 4'b0001; i = i + 1; end\n\
     \x20   end",
    );
    harness.set("q", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "0011");
}

/// Section 9.6.2: `repeat` evaluates its count once and runs the body that many
/// times. The count is read before the loop, so a body that changes the signal
/// it came from does not change the number of passes.
#[test]
fn a_repeat_loop_evaluates_its_count_once() {
    let mut harness = Harness::new(
        "    reg [3:0] count, q;\n\
     \x20   initial begin\n\
     \x20       q = 4'b0000;\n\
     \x20       repeat (count) begin q = q + 4'b0001; count = 4'b0000; end\n\
     \x20   end",
    );
    harness.set("count", "0011");
    harness.set("q", "0000");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "0011", "three passes, not one");
}

/// A count with an unknown bit is no number of passes at all, so the body runs
/// zero times — the truth-value reduction of the counter says so without a rule
/// of its own.
#[test]
fn a_repeat_loop_with_an_unknown_count_runs_no_passes() {
    for (count, expected) in [("0010", "0010"), ("0000", "0000"), ("00x0", "0000")] {
        let mut harness = Harness::new(
            "    reg [3:0] count, q;\n\
         \x20   initial begin\n\
         \x20       q = 4'b0000;\n\
         \x20       repeat (count) q = q + 4'b0001;\n\
         \x20   end",
        );
        harness.set("count", count);
        harness.set("q", "0000");
        expect_finished(harness.run());
        assert_eq!(harness.get("q"), expected, "count `{count}`");
    }
}

// ===========================================================================
// State across a suspension
// ===========================================================================

/// The resume-argument round trip, on the shape that needs it: a loop counter
/// live across a `#delay` inside the loop body.
///
/// The interpreter starts every resumption with an empty value table, so the
/// counter can only survive as a resume argument bound to a block parameter. A
/// lowering that left it in the value table produces a process that reads a
/// value nothing defines on its second pass, which is why the assertion is on
/// what lands in `q` on each of the four passes rather than only at the end.
#[test]
fn a_loop_counter_survives_a_suspension_inside_the_loop() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
     \x20   initial begin : work\n\
     \x20       integer i;\n\
     \x20       for (i = 0; i < 4; i = i + 1) begin #1 q <= i; end\n\
     \x20   end",
    );
    harness.set("q", "0000");

    let mut outcome = harness.run();
    for pass in 0..4 {
        let suspension = expect_suspended(outcome);
        assert_eq!(*suspension.wait(), DigitalWaitRequest::Delay(1));
        assert!(
            !suspension.resume_state().arguments().is_empty(),
            "pass {pass} must carry the counter across the suspension"
        );
        let state = suspension.resume_state().clone();
        outcome = harness.resume(0, &state);
        harness.flush_nonblocking();
        assert_eq!(
            harness.get("q"),
            format!("{:04b}", pass),
            "pass {pass} wrote its own counter value"
        );
    }
    expect_finished(outcome);
}

/// IEEE 1364-2005 section 9.2.2: an intra-assignment timing control evaluates
/// the right-hand side *before* suspending and writes it after.
///
/// So the value has to cross the suspension too. It is not a variable and has
/// no name, and the interpreter's value table does not survive — it travels as
/// a resume argument like everything else that lives across a `Wait`.
#[test]
fn an_intra_assignment_delay_writes_the_value_read_before_it() {
    let mut harness = Harness::new(
        "    reg d, q;\n\
     \x20   initial q = #5 d;",
    );
    harness.set("d", "1");
    harness.set("q", "0");

    let suspension = expect_suspended(harness.run());
    assert_eq!(*suspension.wait(), DigitalWaitRequest::Delay(5));
    assert_eq!(harness.get("q"), "0", "nothing is written before the delay");

    // The world moves while the process sleeps. The assignment must still
    // write the `d` it read when it ran.
    harness.set("d", "0");
    let state = suspension.resume_state().clone();
    expect_finished(harness.resume(0, &state));
    assert_eq!(harness.get("q"), "1", "the value read before the delay");
}

#[test]
fn a_bare_delay_does_not_consume_the_width_of_the_assigned_value() {
    let mut standalone =
        Harness::new("initial begin #64'hFFFFFFFFFFFFFFFF $display(\"late\"); end");
    let wait = expect_suspended(standalone.run());
    assert_eq!(*wait.wait(), DigitalWaitRequest::Delay(u64::MAX));

    let mut nba = Harness::new("reg [7:0] q; initial q <= #5'hfa;");
    expect_finished(nba.run());
    let captured = &nba.store.deferred[0];
    assert_eq!(captured.wait, Some(DigitalWaitRequest::Delay(5)));
    assert_eq!(
        captured.value,
        DigitalUpdate::FourState(FourStateValue::from_u64(8, 0xfa))
    );

    for (assignment, delay, bits) in [
        ("#5'hfa", 5, "11111010"),
        ("#5'hfa + 1", 5, "11111011"),
        ("#2_0 'D 3", 20, "00000011"),
        ("#7 /* delay */ 'h 7f", 7, "01111111"),
        ("#2 3 'd 7", 2, "00000111"),
        ("#(5 'hfa) 'hff", 26, "11111111"),
        ("#3 -4 'sd 1", 3, "11111111"),
    ] {
        let mut harness = Harness::new(&format!("reg [7:0] q; initial q={assignment};"));
        let suspension = expect_suspended(harness.run());
        assert_eq!(
            *suspension.wait(),
            DigitalWaitRequest::Delay(delay),
            "{assignment}"
        );
        expect_finished(harness.resume(0, suspension.resume_state()));
        assert_eq!(harness.get("q"), bits, "{assignment}");
    }
}

#[test]
fn delayed_nonblocking_writes_capture_values_and_continue_without_suspending() {
    let mut h = Harness::from_source(
        "`timescale 1ns/100ps\nmodule timed;
         reg [7:0] q, data, duration, stage; real r;
         initial begin
           q=0; data=8'h42; duration=3; stage=0; r=0.0;
           q <= #duration data;
           r <= #0.15 1.25;
           {q[3:0],q[7:4]} <= #duration 8'hab;
           q <= #0 8'h11;
           q <= #(1'bx) 8'h22;
           data=8'h77; duration=9; stage=1;
           #1 stage=2;
         end endmodule",
    );
    let suspension = expect_suspended(h.run());
    assert_eq!(
        *suspension.wait(),
        DigitalWaitRequest::Delay(10),
        "only the explicit statement delay suspends"
    );
    assert_eq!(h.get("stage"), "00000001");
    assert_eq!(h.get("q"), "00000000");
    assert_eq!(h.deferred_count(), 6);
    h.flush_nonblocking();
    assert_eq!(
        h.get("q"),
        "00100010",
        "zero and X delays stay in this NBA region"
    );
    assert_eq!(h.get_real("r"), 0.0);
    assert_eq!(h.deferred_count(), 4);
    let captures = &h.store.deferred;
    assert_eq!(
        captures
            .iter()
            .map(|u| match u.wait {
                Some(DigitalWaitRequest::Delay(ticks)) => ticks,
                _ => panic!("expected captured delay"),
            })
            .collect::<Vec<_>>(),
        [30, 2, 30, 30]
    );
    assert_eq!(
        captures[0].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(8, 0x42))
    );
    assert_eq!(captures[1].value, DigitalUpdate::Real(1.25));
    assert_eq!(
        captures[2].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(4, 0xa))
    );
    assert_eq!(
        captures[3].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(4, 0xb))
    );
    expect_finished(h.resume(0, suspension.resume_state()));
    assert_eq!(h.get("stage"), "00000010");
    assert_eq!(h.deferred_count(), 4, "completion cannot cancel captures");
}

#[test]
fn implicit_intra_assignment_events_wait_for_changes_after_sampling_the_rhs() {
    for control in ["@*", "@(*)", "repeat (1) @*"] {
        let mut h = Harness::from_source(&format!(
            "module events; reg [7:0] data,q;
             initial begin data=8'h42; q={control} data; end endmodule"
        ));
        let stop = expect_suspended(h.run());
        let wait = match stop.wait() {
            DigitalWaitRequest::Repeated { event, .. } => event.as_ref(),
            other => other,
        };
        let DigitalWaitRequest::Event(terms) = wait else {
            panic!("expected an event")
        };
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].signal, h.signal("data"));
        h.set("data", "10011001");
        expect_finished(h.resume(0, stop.resume_state()));
        assert_eq!(h.get("q"), "01000010");
    }
}

#[test]
fn implicit_nonblocking_waits_cannot_retain_automatic_observers() {
    for assignment in ["q <= @* n;", "q <= repeat(1) @* n;", "q[n] <= @* data;"] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&format!(
                "module bad; reg [7:0] q,data;
                 task automatic send(input integer n); {assignment} endtask
                 initial send(1); endmodule"
            ))
            .map(|_| ())
            .expect_err("a deferred wait would outlive the task");
        assert!(
            error.to_string().contains("event control cannot use `n`"),
            "{error}"
        );
    }
    let mut h = Harness::from_source(
        "module events; reg [7:0] data,q;
         task automatic send(input integer n);
             begin
                 q <= repeat(n) @* data;
                 q <= @(data) n;
             end
         endtask
         initial send(2); endmodule",
    );
    expect_finished(h.run());
    let Some(DigitalWaitRequest::Repeated { count, event }) = &h.store.deferred[0].wait else {
        panic!("expected a repeated event")
    };
    assert_eq!(count.remaining().to_u64(), Some(2));
    let DigitalWaitRequest::Event(terms) = event.as_ref() else {
        panic!("expected an event")
    };
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].signal, h.signal("data"));
    assert_eq!(
        h.store.deferred[1].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(8, 2))
    );
}

#[test]
fn event_nonblocking_writes_capture_values_sensitivities_and_continue() {
    let mut h = Harness::from_source(
        "module events; reg a,b,done; reg [7:0] data,q,implicit_q; wreal changed; real held;
         initial begin
           done=0; data=8'h42; held=0.0;
           q <= @(posedge a or negedge b) data;
           held <= @(changed) 1.25;
           implicit_q <= @* data;
           data=8'h99; done=1;
         end endmodule",
    );
    expect_finished(h.run());
    assert_eq!(h.get("done"), "1");
    assert_eq!(h.get("q"), "xxxxxxxx");
    assert_eq!(h.get_real("held"), 0.0);
    assert_eq!(h.deferred_count(), 3);
    h.flush_nonblocking();
    assert_eq!(
        h.deferred_count(),
        3,
        "unsatisfied events do not enter NBA delivery"
    );
    let captures = &h.store.deferred;
    let Some(DigitalWaitRequest::Event(terms)) = &captures[0].wait else {
        panic!("event capture")
    };
    assert_eq!(
        terms.iter().map(|t| (t.signal, t.edge)).collect::<Vec<_>>(),
        [
            (h.signal("a"), Some(DigitalEdge::Posedge)),
            (h.signal("b"), Some(DigitalEdge::Negedge))
        ]
    );
    assert_eq!(
        captures[0].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(8, 0x42))
    );
    assert_eq!(captures[1].value, DigitalUpdate::Real(1.25));
    let Some(DigitalWaitRequest::Event(terms)) = &captures[2].wait else {
        panic!("implicit event capture")
    };
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].signal, h.signal("data"));
    assert_eq!(
        captures[2].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(8, 0x42))
    );
}

/// A process-local declared outside a suspension and read after it keeps what
/// it held, which is the same mechanism seen from the other side.
#[test]
fn a_process_local_survives_a_suspension() {
    let mut harness = Harness::new(
        "    reg [3:0] q, source;\n\
     \x20   initial begin : work\n\
     \x20       reg [3:0] saved;\n\
     \x20       saved = source;\n\
     \x20       #5 q = saved;\n\
     \x20   end",
    );
    harness.set("source", "1010");
    harness.set("q", "0000");

    let suspension = expect_suspended(harness.run());
    harness.set("source", "0101");
    let state = suspension.resume_state().clone();
    expect_finished(harness.resume(0, &state));
    assert_eq!(
        harness.get("q"),
        "1010",
        "the local held the value from before the delay"
    );
}

// ===========================================================================
// Continuous assignments (IEEE 1364-2005 section 6.1)
// ===========================================================================

/// A continuous assignment is a driver, so it evaluates *before* it waits: it
/// is active from the start of the simulation rather than from the first change
/// of an operand.
///
/// It also suspends afterwards rather than finishing, because it has to
/// re-evaluate when an operand moves.
#[test]
fn a_continuous_assignment_drives_before_it_waits() {
    let mut harness = Harness::new(
        "    wire a, b;\n\
     \x20   wire y;\n\
     \x20   assign y = a & b;",
    );
    harness.set("a", "1");
    harness.set("b", "1");
    harness.set("y", "x");

    let suspension = expect_suspended(harness.run());
    assert_eq!(harness.drive_count(), 1, "the driver ran before suspending");
    harness.resolve_drivers();
    assert_eq!(harness.get("y"), "1");

    // The operands move; the driver wakes and publishes the new value.
    harness.set("b", "0");
    let state = suspension.resume_state().clone();
    expect_suspended(harness.resume(0, &state));
    harness.resolve_drivers();
    assert_eq!(harness.get("y"), "0");
}

/// An input connected to a variable has its own net and its own driver.
/// A bounded interpreter resume takes the ordinary two-block path and serves as a
/// reference for the compiled copy, including its next suspension.
#[cfg(all(
    feature = "native",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn directional_port_copy_matches_a_bounded_resume() {
    use rspice_veriloga::canonical_ir::digital_eval::resume_with_limit;
    use rspice_veriloga::digital_jit::{DigitalKernelScratch, compile};

    let mut h = Harness::from_module(
        r#"`begin_keywords "1800-2017"
module rx(input wire [67:0] din); endmodule
module tb; logic [67:0] src; rx child(.din(src)); endmodule
`end_keywords
"#,
        Some("tb"),
    );
    let src = h.signal("src");
    let dst = h.signal("child.din");
    assert_ne!(src, dst);
    let program = compile(&h.plan).unwrap();
    let mut scratch = DigitalKernelScratch::new();
    let mut wait = expect_suspended(h.run());
    for digits in ["01xz", "z1x0", "zzzz", "zzzz", "xxxx"] {
        let bits = digits.repeat(17);
        h.set("src", &bits);
        h.store.driven.clear();
        let reference = resume_with_limit(
            &h.plan,
            &h.plan.processes[0],
            wait.resume_state(),
            &mut h.store,
            2,
        )
        .unwrap();
        let expected_drives = std::mem::take(&mut h.store.driven);
        let (event, state) = wait.into_parts();
        let DigitalWaitRequest::Event(terms) = event else {
            panic!("expected an event")
        };
        scratch.recycle_terms(terms);
        let compiled = program
            .resume(
                &h.plan,
                &h.plan.processes[0],
                state,
                &mut h.store,
                &mut scratch,
                None,
            )
            .unwrap();
        wait = expect_suspended(compiled);
        assert_eq!(wait, expect_suspended(reference));
        assert_eq!(h.store.driven, expected_drives);
        assert_eq!(h.drive_count(), 1);
        let drive = h.store.driven.values().next().unwrap();
        assert_eq!(drive.driver.signal, dst);
        assert_eq!(drive.value, parse_value(&bits));
    }
}

/// The sensitivity is derived from the right-hand side's read set, the rule
/// section 9.7.5 gives `@*`. The driven net is not in it — a driver that woke
/// itself would never settle.
#[test]
fn a_continuous_assignment_waits_on_its_operands() {
    let mut harness = Harness::new(
        "    wire a, b, outside;\n\
     \x20   wire y;\n\
     \x20   assign y = a | b;",
    );
    assert_eq!(
        harness.process(0).kind,
        DigitalProcessKind::ContinuousAssign
    );
    assert_eq!(
        harness
            .process(0)
            .static_sensitivity
            .as_ref()
            .expect("a driver has a static list")
            .origin,
        DigitalSensitivityOrigin::Implicit
    );

    harness.set("a", "0");
    harness.set("b", "0");
    harness.set("outside", "0");
    harness.set("y", "0");
    let suspension = expect_suspended(harness.run());
    let DigitalWaitRequest::Event(terms) = suspension.wait() else {
        panic!("a driver waits on an event");
    };
    let zero = parse_value("0");
    let one = parse_value("1");
    for name in ["a", "b"] {
        let signal = harness.signal(name);
        assert!(any_term_is_satisfied(terms, signal, &zero, &one), "{name}");
    }
    for name in ["y", "outside"] {
        let signal = harness.signal(name);
        assert!(!any_term_is_satisfied(terms, signal, &zero, &one), "{name}");
    }
}

/// A driver with no operands cannot change, so it evaluates once and returns
/// rather than waiting for an event that can never arrive.
#[test]
fn a_constant_driver_finishes_after_driving_once() {
    let mut harness = Harness::new(
        "    wire y;\n\
     \x20   assign y = 1'b1;",
    );
    harness.set("y", "x");
    expect_finished(harness.run());
    assert!(harness.process(0).static_sensitivity.is_none());
    harness.resolve_drivers();
    assert_eq!(harness.get("y"), "1");
}

/// Each element of a concatenation target is its own driver: two nets, each
/// driven by one expression. The right-hand side is resized to the total width
/// first, exactly as a procedural concatenation target is.
///
/// It is also *sized* to that total width, which is what makes this the
/// carry-out idiom rather than a spelling of it. IEEE 1364-2005 section 5.4.1
/// puts the whole left-hand side in the addition's context, so `{cout, sum}`
/// makes `a + b` three bits and the carry out of the two-bit sum lands in
/// `cout`. Adding at the operand width and zero-extending afterwards gives a
/// `cout` that is always 0 — a carry-out net that never carries, which is the
/// defect this fixture is now the closest unit statement of.
#[test]
fn a_concatenation_target_becomes_one_driver_per_element() {
    let mut harness = Harness::new(
        "    wire [1:0] a, b;\n\
     \x20   wire cout;\n\
     \x20   wire [1:0] sum;\n\
     \x20   assign {cout, sum} = a + b;",
    );
    let cout = harness.signal("cout");
    let sum = harness.signal("sum");
    assert_eq!(harness.plan.drivers.len(), 2);
    assert_eq!(harness.plan.drivers_of(cout).count(), 1);
    assert_eq!(harness.plan.drivers_of(sum).count(), 1);
    // Each net's driver is index 0 of that net: the numbering is per net, not
    // per module.
    for driver in &harness.plan.drivers {
        assert_eq!(driver.id.index, 0);
    }

    harness.set("a", "11");
    harness.set("b", "01");
    harness.set("cout", "x");
    harness.set("sum", "xx");
    expect_suspended(harness.run());
    harness.resolve_drivers();
    // `3 + 1 = 4`, computed at the three bits the target asks for: `3'b100`.
    // The concatenation then distributes it most significant part first.
    assert_eq!(harness.get("sum"), "00");
    assert_eq!(harness.get("cout"), "1");
}

/// Two drivers on one net produce two driver identities, each with its own
/// index, and the plan reports both before anything runs — which is what a
/// resolver needs in order to know it has a net to resolve at all.
#[test]
fn two_drivers_on_one_net_get_distinct_identities() {
    let plan = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(&digital_module(
            "    wire a, b;\n\
         \x20   wire y;\n\
         \x20   assign y = a;\n\
         \x20   assign y = b;",
        ))
        .expect("two drivers on a net compile")
        .digital;
    let y = plan
        .signals
        .iter()
        .find(|signal| signal.name == "y")
        .expect("declared")
        .id;
    let indices: Vec<u32> = plan.drivers_of(y).map(|driver| driver.id.index).collect();
    assert_eq!(indices, vec![0, 1], "declaration order, per net");
    // And each has its own process, so the two are separately schedulable.
    let processes: Vec<_> = plan.drivers_of(y).map(|driver| driver.process).collect();
    assert_ne!(processes[0], processes[1]);
    assert_eq!(plan.processes.len(), 2);
}

/// IEEE 1364-2005 section 6.1.2: a net declaration assignment *is* a continuous
/// assignment. It used to be dropped at the declaration, which left the net
/// with no driver at all and said nothing about it.
#[test]
fn a_net_declaration_assignment_is_a_driver() {
    let mut harness = Harness::new(
        "    wire a, b;\n\
     \x20   wire y = a ^ b;",
    );
    assert_eq!(harness.plan.drivers.len(), 1);
    harness.set("a", "1");
    harness.set("b", "0");
    harness.set("y", "x");
    expect_suspended(harness.run());
    harness.resolve_drivers();
    assert_eq!(harness.get("y"), "1");
}

// ===========================================================================
// Bitwise XNOR (IEEE 1364-2005 section 4.1.9)
// ===========================================================================

/// `~^` runs the section 4.1.9 XNOR table elementwise, and both spellings of
/// the operator are the same operator.
///
/// The expected value is read off the table: `1~^1` is `1`, `0~^0` is `1`,
/// and a `x` or `z` on either side makes the position `x` — XNOR has no
/// controlling value, so nothing settles a position with an unknown in it.
#[test]
fn xnor_runs_the_table_elementwise_in_both_spellings() {
    for spelling in ["~^", "^~"] {
        let mut harness = Harness::new(&format!(
            "    wire [3:0] a, b;\n\
         \x20   wire [3:0] y;\n\
         \x20   assign y = a {spelling} b;"
        ));
        harness.set("a", "1100");
        harness.set("b", "1x0z");
        harness.set("y", "xxxx");
        expect_suspended(harness.run());
        harness.resolve_drivers();
        assert_eq!(harness.get("y"), "1x1x", "spelled `{spelling}`");
    }
}

/// XNOR is the complement of XOR at every position, which is what makes
/// `a ~^ b` and `~(a ^ b)` the same value — the reading the lexer's maximal
/// munch has to be safe under.
#[test]
fn xnor_agrees_with_the_negation_of_xor() {
    let mut harness = Harness::new(
        "    wire [3:0] a, b;\n\
     \x20   wire [3:0] direct, composed;\n\
     \x20   assign direct = a ~^ b;\n\
     \x20   assign composed = ~(a ^ b);",
    );
    harness.set("a", "10xz");
    harness.set("b", "1x0z");
    harness.set("direct", "xxxx");
    harness.set("composed", "xxxx");
    expect_suspended(harness.start(0));
    expect_suspended(harness.start(1));
    harness.resolve_drivers();
    assert_eq!(harness.get("direct"), harness.get("composed"));
    assert_eq!(harness.get("direct"), "1xxx");
}

/// `~^` sits on XOR's tier of table 4-2, which puts it *below* `&` and *above*
/// `|`. So `a & b ~^ c` groups as `(a & b) ~^ c`, and `a ~^ b | c` as
/// `(a ~^ b) | c`.
///
/// Both operand sets are chosen so the two candidate groupings disagree, which
/// is the only thing that makes a precedence test worth running:
///
/// * `0 & 0 ~^ 0` — correct `(0 & 0) ~^ 0` is `0 ~^ 0` = 1; the misgrouping
///   `0 & (0 ~^ 0)` is `0 & 1` = 0.
/// * `0 ~^ 0 | 0` — correct `(0 ~^ 0) | 0` is `1 | 0` = 1; the misgrouping
///   `0 ~^ (0 | 0)` is `0 ~^ 0` = 1 as well, so that one is separated with
///   `c = 1`: correct is `1 | 1` = 1 and the misgrouping is `0 ~^ 1` = 0.
#[test]
fn xnor_binds_below_bitwise_and_and_above_bitwise_or() {
    let mut harness = Harness::new(
        "    wire a, b, c;\n\
     \x20   wire tighter, looser;\n\
     \x20   assign tighter = a & b ~^ c;\n\
     \x20   assign looser  = a ~^ b | c;",
    );
    harness.set("a", "0");
    harness.set("b", "0");
    harness.set("c", "1");
    harness.set("tighter", "x");
    harness.set("looser", "x");
    expect_suspended(harness.start(0));
    expect_suspended(harness.start(1));
    harness.resolve_drivers();
    // `(0 & 0) ~^ 1` = `0 ~^ 1` = 0; misgrouped `0 & (0 ~^ 1)` = `0 & 0` = 0.
    // Equal here, so `c` is flipped below for the `&` half.
    assert_eq!(harness.get("looser"), "1", "(0 ~^ 0) | 1");

    harness.set("c", "0");
    harness.set("tighter", "x");
    expect_suspended(harness.start(0));
    harness.resolve_drivers();
    assert_eq!(harness.get("tighter"), "1", "(0 & 0) ~^ 0");
}

// ===========================================================================
// Reduction operators (IEEE 1364-2005 section 4.1.10)
// ===========================================================================

/// Every reduction operator against the value section 4.1.10 gives it.
///
/// Each expectation is the section's own definition applied by hand: the
/// bitwise operator of section 4.1.9 folded across the operand's bits, with the
/// `nand`/`nor`/`xnor` forms inverting the single-bit result at the end.
///
/// The `x` rows are the ones worth reading. A reduction is *not* poisoned by an
/// unknown bit in general: `&2'b0x` is `0` because `0` is AND's controlling
/// value and `|2'b1x` is `1` because `1` is OR's, while `^2'b0x` is `x` because
/// XOR has no controlling value at all. An implementation that poisoned the
/// result whenever any operand bit was unknown would get the first two wrong,
/// and one that ignored unknown bits would get the third wrong.
#[test]
fn reduction_operators_fold_the_bitwise_tables() {
    let cases = [
        ("&", "1111", "1"),
        ("&", "1101", "0"),
        ("&", "0x", "0"),
        ("&", "1x", "x"),
        ("&", "1z", "x"),
        ("~&", "1111", "0"),
        ("~&", "1101", "1"),
        ("~&", "0x", "1"),
        ("~&", "1x", "x"),
        ("|", "0000", "0"),
        ("|", "0010", "1"),
        ("|", "1x", "1"),
        ("|", "0x", "x"),
        ("~|", "0000", "1"),
        ("~|", "0010", "0"),
        ("~|", "1x", "0"),
        ("~|", "0x", "x"),
        // Parity: an even number of ones is 0, an odd number is 1.
        ("^", "1010", "0"),
        ("^", "1110", "1"),
        ("^", "0x", "x"),
        ("^", "1x", "x"),
        ("~^", "1010", "1"),
        ("~^", "1110", "0"),
        ("~^", "0x", "x"),
        // `^~` is the same operator as `~^`.
        ("^~", "1010", "1"),
    ];
    for (operator, operand, expected) in cases {
        let width = operand.len();
        let mut harness = Harness::new(&format!(
            "    wire [{}:0] a;\n\
         \x20   wire y;\n\
         \x20   assign y = {operator}a;",
            width - 1
        ));
        harness.set("a", operand);
        harness.set("y", "x");
        expect_suspended(harness.run());
        harness.resolve_drivers();
        assert_eq!(harness.get("y"), expected, "{operator}{width}'b{operand}");
    }
}

/// A reduction over a concatenation, which is the form that cannot be
/// desugared before the operand's width is known: `{a, b, c}` names no signal
/// to bit-select out of, so the fold has to happen where the concatenation is
/// already a value.
#[test]
fn a_reduction_folds_a_concatenation() {
    let mut harness = Harness::new(
        "    wire a, b, c;\n\
     \x20   wire y;\n\
     \x20   assign y = ^{a, b, c};",
    );
    for (a, b, c, expected) in [
        ("0", "0", "0", "0"),
        ("0", "0", "1", "1"),
        ("0", "1", "1", "0"),
        ("1", "1", "1", "1"),
        ("1", "1", "0", "0"),
    ] {
        harness.set("a", a);
        harness.set("b", b);
        harness.set("c", c);
        harness.set("y", "x");
        expect_suspended(harness.start(0));
        harness.resolve_drivers();
        assert_eq!(harness.get("y"), expected, "^{{{a},{b},{c}}}");
    }
}

/// A one-bit operand reduces to itself when it is `0`, `1` or `x`, and a `z`
/// reduces to `x`: the result is a bitwise operator's output, which is never
/// `z` (IEEE 1364-2005 section 5.1.11).
#[test]
fn a_one_bit_reduction_is_the_bit_itself_and_z_reads_as_x() {
    for (operator, input, expected) in [
        ("&", "1", "1"),
        ("&", "0", "0"),
        ("|", "0", "0"),
        ("|", "1", "1"),
        ("^", "x", "x"),
        ("^", "1", "1"),
        ("~&", "1", "0"),
        ("~^", "0", "1"),
        ("&", "z", "x"),
        ("|", "z", "x"),
        ("^", "z", "x"),
        ("~&", "z", "x"),
        ("~|", "z", "x"),
        ("~^", "z", "x"),
    ] {
        let mut harness = Harness::new(&format!(
            "    wire a;\n\
         \x20   wire y;\n\
         \x20   assign y = {operator}a;"
        ));
        harness.set("a", input);
        harness.set("y", "x");
        expect_suspended(harness.run());
        harness.resolve_drivers();
        assert_eq!(harness.get("y"), expected, "{operator}{input}");
    }
}

#[test]
fn packed_reductions_observe_controlling_bits_and_ignore_padding() {
    for width in [7, 32, 63, 64, 65, 97, 129] {
        let mut h = Harness::new(&format!(
            "reg [{}:0] x; reg [6:0] y; initial y={{&x,~&x,|x,~|x,^x,~^x,^~x}};",
            width - 1
        ));
        for (input, expected) in [
            ("0".repeat(width), "0101011"),
            (
                "1".repeat(width),
                if width % 2 == 1 { "1010100" } else { "1010011" },
            ),
            (format!("x{}", "0".repeat(width - 1)), "01xxxxx"),
            (format!("z{}", "1".repeat(width - 1)), "xx10xxx"),
            (format!("01{}", "x".repeat(width - 2)), "0110xxx"),
        ] {
            h.set("x", &input);
            expect_finished(h.run());
            assert_eq!(h.get("y"), expected, "{input}");
            #[cfg(all(
                feature = "native",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            {
                use rspice_veriloga::digital_jit::{DigitalKernelScratch, compile};
                h.set("y", "zzzzzzz");
                let program = compile(&h.plan).unwrap();
                expect_finished(
                    program
                        .start(
                            &h.plan,
                            &h.plan.processes[0],
                            &mut h.store,
                            &mut DigitalKernelScratch::new(),
                            None,
                        )
                        .unwrap(),
                );
                assert_eq!(h.get("y"), expected, "{input}");
            }
        }
    }
}

/// A reduction's operand is in the driver's sensitivity list.
///
/// The read set of a discrete-domain expression form is collected through one
/// generic walk, and the walk's catch-all is silent: a form it did not descend
/// into would contribute no reads, the driver would get an empty sensitivity
/// list, and it would evaluate once at time zero and then never again. That is
/// a stuck output rather than a refusal, so it is pinned here.
#[test]
fn a_reduction_operand_reaches_the_sensitivity_list() {
    let mut harness = Harness::new(
        "    wire [1:0] a;\n\
     \x20   wire y;\n\
     \x20   assign y = |a;",
    );
    harness.set("a", "00");
    harness.set("y", "x");
    let suspension = expect_suspended(harness.run());
    let DigitalWaitRequest::Event(terms) = suspension.wait() else {
        panic!("a driver waits on an event");
    };
    let signal = harness.signal("a");
    assert!(any_term_is_satisfied(
        terms,
        signal,
        &parse_value("00"),
        &parse_value("01")
    ));
}

// ===========================================================================
// Case equality (IEEE 1364-2005 section 4.1.8)
// ===========================================================================

/// `===` compares `x` and `z` as ordinary values and always answers with a
/// definite bit; `==` answers `x` as soon as either operand has one. Confusing
/// the two is how an unknown leaks into control flow, so the divergence is
/// pinned on the same operands.
#[test]
fn case_equality_is_defined_where_logical_equality_is_not() {
    let mut harness = Harness::new(
        "    wire [3:0] a, b;\n\
     \x20   wire strict, loose, differs;\n\
     \x20   assign strict  = (a === b);\n\
     \x20   assign loose   = (a ==  b);\n\
     \x20   assign differs = (a !== b);",
    );

    // Identical, unknown bits included: `===` says 1, `==` says x.
    harness.set("a", "10xz");
    harness.set("b", "10xz");
    for index in 0..3 {
        expect_suspended(harness.start(index));
    }
    harness.resolve_drivers();
    assert_eq!(harness.get("strict"), "1");
    assert_eq!(harness.get("loose"), "x");
    assert_eq!(harness.get("differs"), "0");

    // Differing only in a state `==` cannot see: `x` against `z`.
    harness.set("b", "10zz");
    for index in 0..3 {
        expect_suspended(harness.start(index));
    }
    harness.resolve_drivers();
    assert_eq!(
        harness.get("strict"),
        "0",
        "`x` and `z` are not the same bit"
    );
    assert_eq!(harness.get("loose"), "x");
    assert_eq!(harness.get("differs"), "1");

    // Two-state operands: the two operators agree.
    harness.set("a", "1010");
    harness.set("b", "1010");
    for index in 0..3 {
        expect_suspended(harness.start(index));
    }
    harness.resolve_drivers();
    assert_eq!(harness.get("strict"), "1");
    assert_eq!(harness.get("loose"), "1");
    assert_eq!(harness.get("differs"), "0");
}

/// Unequal widths are compared with the shorter one zero-filled, per section
/// 4.1.8 — the same extension section 9.5 gives a case item.
#[test]
fn case_equality_zero_fills_the_narrower_operand() {
    let mut harness = Harness::new(
        "    wire [3:0] wide;\n\
     \x20   wire [1:0] narrow;\n\
     \x20   wire y;\n\
     \x20   assign y = (wide === narrow);",
    );
    harness.set("wide", "0011");
    harness.set("narrow", "11");
    harness.set("y", "x");
    expect_suspended(harness.run());
    harness.resolve_drivers();
    assert_eq!(harness.get("y"), "1");

    harness.set("wide", "1011");
    expect_suspended(harness.start(0));
    harness.resolve_drivers();
    assert_eq!(harness.get("y"), "0", "the filled bits are compared too");
}

/// `!==` is the complement of `===`, and can be one safely because `===` never
/// yields `x` for the negation to invert into something the standard does not
/// define.
#[test]
fn case_inequality_is_the_exact_complement() {
    let mut harness = Harness::new(
        "    wire [1:0] a, b;\n\
     \x20   wire same, different;\n\
     \x20   assign same      = (a === b);\n\
     \x20   assign different = (a !== b);",
    );
    for (left, right) in [("0x", "0x"), ("0x", "00"), ("zz", "xx"), ("10", "10")] {
        harness.set("a", left);
        harness.set("b", right);
        harness.set("same", "x");
        harness.set("different", "x");
        expect_suspended(harness.start(0));
        expect_suspended(harness.start(1));
        harness.resolve_drivers();
        let same = harness.get("same");
        let different = harness.get("different");
        assert!(same == "0" || same == "1", "`===` never yields `{same}`");
        assert_ne!(same, different, "`{left}` vs `{right}`");
    }
}

// ===========================================================================
// Real nets (Verilog-AMS LRM 2.4 section 3.7)
// ===========================================================================

/// A continuous assignment drives a real net with a real expression, and the
/// value arrives as a real rather than as bits.
///
/// Section 3.7's own example is `assign wrstim = stim;`, a real driven onto a
/// `wreal` by an ordinary continuous assignment.
#[test]
fn a_continuous_assignment_drives_a_real_net() {
    let mut harness = Harness::new(
        "    wreal vin, vout;\n\
     \x20   assign vout = vin * 0.5 + 1.0;",
    );
    harness.set_real("vin", 3.0);
    expect_suspended(harness.run());
    harness.resolve_real_drivers();
    assert_eq!(harness.get_real("vout"), 2.5);

    harness.set_real("vin", -1.0);
    expect_suspended(harness.run());
    harness.resolve_real_drivers();
    assert_eq!(harness.get_real("vout"), 0.5);
}

/// A process reads a `wreal` into a process-local `real`, compares it, and
/// drives four-state bits from the answer — the shape of section 6.5.3's own
/// `a2d` example, without a bit of conversion between the domains anywhere.
#[test]
fn a_process_reads_a_real_net_into_a_real_local() {
    let mut harness = Harness::new(
        "    wreal vin;\n\
     \x20   reg [1:0] code;\n\
     \x20   always @(vin) begin : convert\n\
     \x20       real residue;\n\
     \x20       residue = vin;\n\
     \x20       if (residue > 0.5) code = 2'b11;\n\
     \x20       else if (residue > 0.0) code = 2'b01;\n\
     \x20       else code = 2'b00;\n\
     \x20   end",
    );
    // An `always @(vin)` suspends at its top before running anything, so the
    // first pass only reaches the wait; every reading after that is a
    // resumption, which is what a value change on `vin` would cause.
    let mut state = expect_suspended(harness.start(0)).into_parts().1;
    for (input, expected) in [(0.75, "11"), (0.25, "01"), (-1.0, "00"), (0.5, "01")] {
        harness.set_real("vin", input);
        state = expect_suspended(harness.resume(0, &state)).into_parts().1;
        assert_eq!(harness.get("code"), expected, "for {input}");
    }
}

/// A bare real is a branch condition, IEEE 1364-2005 section 9.4's "nonzero
/// known value" — and the test is exact, so `-0.0` is false and `1e-300` is
/// true.
#[test]
fn a_real_is_a_condition_by_being_nonzero() {
    let mut harness = Harness::new(
        "    wreal level;\n\
     \x20   reg live;\n\
     \x20   always @(level) if (level) live = 1'b1; else live = 1'b0;",
    );
    let mut state = expect_suspended(harness.start(0)).into_parts().1;
    for (input, expected) in [(0.0, "0"), (-0.0, "0"), (1e-300, "1"), (-2.5, "1")] {
        harness.set_real("level", input);
        state = expect_suspended(harness.resume(0, &state)).into_parts().1;
        assert_eq!(harness.get("live"), expected, "for {input}");
    }
}

/// A `wreal` is a net, so IEEE 1364-2005 section 6.2's rule applies to it
/// unchanged: only a continuous driver writes one.
#[test]
fn a_procedural_assignment_to_a_real_net_is_refused() {
    let error = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(&digital_module(
            "    wreal vout;\n\
         \x20   initial vout = 1.0;",
        ))
        .expect_err("a net is not procedurally assignable");
    let rendered = error.to_string();
    assert!(
        rendered.contains("`wreal`") && rendered.contains("section 6.2"),
        "expected the section 6.2 refusal, got: {rendered}"
    );
}

/// Section 6.5.3 permits one driver of a real-valued net, and the LRM defines
/// no resolution for two — so a second is refused, and the refusal says which
/// spellings do combine.
#[test]
fn a_second_driver_on_a_plain_wreal_is_refused() {
    let error = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(&digital_module(
            "    wreal a, b, bus;\n\
         \x20   assign bus = a;\n\
         \x20   assign bus = b;",
        ))
        .expect_err("section 6.5.3 permits one driver");
    let rendered = error.to_string();
    assert!(
        rendered.contains("section 6.5.3") && rendered.contains("wrealsum"),
        "expected the arity refusal, got: {rendered}"
    );
}

/// The resolved spellings admit what `wreal` refuses, and the plan records
/// which resolution was named — the fold itself is the kernel's.
#[test]
fn a_resolved_real_net_admits_several_drivers() {
    for keyword in ["wrealsum", "wrealavg", "wrealmin", "wrealmax"] {
        let plan = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&digital_module(&format!(
                "    wreal a, b;\n\
             \x20   {keyword} bus;\n\
             \x20   assign bus = a;\n\
             \x20   assign bus = b;"
            )))
            .unwrap_or_else(|error| panic!("`{keyword}` must lower: {error}"))
            .digital;
        let bus = plan
            .signals
            .iter()
            .find(|signal| signal.name == "bus")
            .expect("declared");
        assert_eq!(bus.width, 0, "a real net has no bits");
        assert_eq!(
            bus.kind
                .resolution()
                .expect("a real net names a resolution")
                .keyword(),
            keyword
        );
        assert_eq!(plan.drivers_of(bus.id).count(), 2);
    }
}

/// Edge qualifiers and packed-bit reads remain invalid on scalar real nets.
#[test]
fn the_real_net_refusals_name_themselves() {
    let cases = [
        (
            "    wreal level;\n\
         \x20   reg q;\n\
         \x20   always @(posedge level) q = 1'b1;",
            "section 9.7.2",
        ),
        (
            "    wreal level;\n\
         \x20   reg q;\n\
         \x20   initial q = level[0];",
            "no bits to select",
        ),
    ];
    for (section, expected) in cases {
        let error = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&digital_module(section))
            .expect_err("the construct must be refused");
        let rendered = error.to_string();
        assert!(
            rendered.contains(expected),
            "expected `{expected}` to be named in: {rendered}"
        );
        assert!(
            !rendered.contains("Internal error"),
            "a construct the author wrote is not an internal error: {rendered}"
        );
    }
}

// ===========================================================================
// What still refuses
// ===========================================================================

/// The refusals that remain inside a process, each naming what is missing.
#[test]
fn the_remaining_process_refusals_name_themselves() {
    let cases = [
        // A process-local `real` lowers now — Verilog-AMS LRM 2.4 section
        // 6.5.3's own example reads a `wreal` into one. A `string` still does
        // not, and stands in its place.
        (
            "    reg q;\n\
             \x20   initial begin : work string s; q = 1'b0; end",
            "process-local `string`",
        ),
    ];
    for (section, expected) in cases {
        let error = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&digital_module(section))
            .expect_err("the construct must be refused");
        let rendered = error.to_string();
        assert!(
            rendered.contains(expected),
            "expected `{expected}` to be named in: {rendered}"
        );
        assert!(
            !rendered.contains("Internal error"),
            "a construct the author wrote is not an internal error: {rendered}"
        );
    }
}

/// Every construct the discrete-domain lowering refuses reaches its author the
/// way a refused construct should: a semantic error naming the construct at its
/// offset. None of them arrives as `Internal error`.
///
/// That distinction is the whole point of the row set. `Internal error` says
/// the compiler is broken and leaves the author nothing to do; a program that
/// declares a `string` inside a process is not a broken compiler, it is a
/// construct this lowering does not build, and the author can only know that
/// if the compiler says so. Spectre and Virtuoso reserve the internal-error
/// phrasing for invariant violations, and `canonical_ir/digital_lower.rs`
/// classifies each of its diagnostic sites accordingly.
///
/// Each row also pins the error *kind* the refusal is reported under, because
/// "illegal" and "not built yet" are different news: the `wreal` with two
/// drivers is a program the standard forbids and is reported as the analyzer
/// reports one, while everything else here is legal Verilog this compiler is
/// behind on.
///
/// One row per construct that was found to reach a refusal. Two of them are
/// answered by the analyzer before the lowering sees them and stay here anyway,
/// because the subject is
/// what the author is told rather than which pass says it. Every row is a
/// program the front end already refused, so the set is also the pin that no
/// refused program quietly started compiling.
#[test]
fn no_digital_lowering_refusal_reaches_the_author_as_an_internal_error() {
    // (source, what the message must name, the code it is reported under)
    let cases = [
        // Verilog-AMS LRM 2.4 section 6.5.3: one driver of a `wreal`. The only
        // row here that is an illegal program rather than an unbuilt one.
        (
            "    wreal a, b, bus;\n\
             \x20   assign bus = a;\n\
             \x20   assign bus = b;",
            "section 6.5.3",
            "VA-SEM-INVALID-CONTRIBUTION",
        ),
        // A process-local declaration this lowering has no storage for.
        (
            "    reg q;\n\
             \x20   initial begin : work string s; q = 1'b0; end",
            "process-local `string`",
            "VA-SEM-UNSUPPORTED-FEATURE",
        ),
        // A partial multidimensional array is not a scalar expression.
        (
            "    reg q;\n\
             \x20   initial begin : work reg [1:0] m [0:3][0:1]; q = m[0]; end",
            "needs 2 unpacked indices",
            "VA-SEM-INVALID-EXPRESSION",
        ),
        // No row for `sized`'s "a real value has no four-state form here": an
        // assignment and a `repeat` count both reach a real through VAMS-2023
        // 4.2.1's numeric conversion and lower, so no program was found that
        // reaches that arm. It stays classified as a refusal — if a position
        // ever does reach it, the author is told what they wrote, not that the
        // compiler broke.
    ];
    for (section, expected, kind) in cases {
        let error = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&digital_module(section))
            .expect_err("the construct must be refused");
        let rendered = error.to_string();
        assert!(
            rendered.contains(expected),
            "expected `{expected}` to be named in: {rendered}"
        );
        assert!(
            !rendered.contains("Internal error"),
            "a construct the author wrote is not an internal error: {rendered}"
        );
        assert!(
            matches!(&error, rspice_veriloga::CompileError::Semantic(_)),
            "a refused construct is reported where it is written: {rendered}"
        );
        assert_eq!(error.diagnostic_code(), kind, "{rendered}");
    }
}

/// A plain `wreal` with two drivers names both ways to resolve it: a resolved
/// net type, or the deck's `.options wreal_resolution` for every plain `wreal`.
#[test]
fn an_overdriven_plain_wreal_names_the_deck_resolution_option() {
    let rendered = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(&digital_module(
            "    wreal a, b, bus;\n\
             \x20   assign bus = a;\n\
             \x20   assign bus = b;",
        ))
        .expect_err("two drivers of a plain wreal are refused")
        .to_string();
    for expected in ["`wrealsum`", "`.options wreal_resolution=sum|avg|min|max`"] {
        assert!(rendered.contains(expected), "{expected}: {rendered}");
    }
}

/// Fixed part widths still require constant bounds. Dynamic bit reads and
/// procedural writes carry their selectors as runtime values.
#[test]
fn runtime_part_bounds_and_continuous_bit_targets_are_refused() {
    for (section, expected) in [
        (
            "wire [3:0] q; integer i; assign q[i]=1'b0;",
            "continuous bit driver",
        ),
        (
            "wire [3:0] q; reg selector; assign {q[selector],q[0]}=2'b10;",
            "continuous bit driver",
        ),
        (
            "    reg [3:0] q;\n\
         \x20   integer i;\n\
         \x20   initial begin i = 1; q[i:0] = 2'b01; end",
            "A part select of `q` must have constant bounds",
        ),
        (
            "    reg [3:0] q;\n\
         \x20   reg [1:0] seen;\n\
         \x20   integer i;\n\
         \x20   initial begin i = 1; seen = q[i:0]; end",
            "A part select of `q` must have constant bounds",
        ),
    ] {
        let error = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&digital_module(section))
            .expect_err("a run-time select position must be refused");
        let rendered = error.to_string();
        assert!(
            matches!(&error, rspice_veriloga::CompileError::Semantic(_))
                && error.diagnostic_code() == "VA-SEM-INVALID-EXPRESSION",
            "a user construct must be refused by the analyzer: {rendered}"
        );
        assert!(
            rendered.contains(expected),
            "expected `{expected}` to be named in: {rendered}"
        );
    }

    VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(&digital_module(
            "    reg [3:0] q;\n\
         \x20   reg seen;\n\
         \x20   integer i;\n\
         \x20   initial begin i = 1; seen = q[i]; end",
        ))
        .expect("a bit select read at a run-time position still lowers");

    let mut h = Harness::from_source(
        "module constant_targets; parameter integer P=4; reg data; \
         wire [7:4] high,low; wire [4:7] ascending; \
         assign {high[P+3],low[P],ascending[P]}={data,~data,data}; endmodule",
    );
    h.set("data", "0");
    let first = expect_suspended(h.start(0));
    h.resolve_drivers();
    assert_eq!(h.get("high"), "0zzz");
    assert_eq!(h.get("low"), "zzz1");
    assert_eq!(h.get("ascending"), "0zzz");
    h.set("data", "1");
    expect_suspended(h.resume(0, first.resume_state()));
    h.resolve_drivers();
    assert_eq!(h.get("high"), "1zzz");
    assert_eq!(h.get("low"), "zzz0");
    assert_eq!(h.get("ascending"), "1zzz");
}

// ===========================================================================
// Suspension and resumption
// ===========================================================================

/// Contract item 2: a signal is not an SSA value. Two reads of one signal on
/// either side of a suspension are two nodes, and if the world moved while the
/// process was suspended they return different values.
///
/// The test moves the world by hand, which is exactly what the kernel will do.
#[test]
fn two_reads_across_a_suspension_see_different_values() {
    let mut harness = Harness::new(
        "    reg d, a, b;\n\
     \x20   initial begin a = d; #5 b = d; end",
    );
    harness.set("d", "0");
    harness.set("a", "x");
    harness.set("b", "x");

    let suspension = expect_suspended(harness.run());
    assert_eq!(
        harness.get("a"),
        "0",
        "the first read happened before the wait"
    );
    assert_eq!(harness.get("b"), "x", "the second statement has not run");

    harness.set("d", "1");
    let state = suspension.resume_state().clone();
    expect_finished(harness.resume(0, &state));

    assert_eq!(harness.get("a"), "0");
    assert_eq!(harness.get("b"), "1", "the second read saw the new value");
}

/// A `#delay` reports the number of time units it wants and nothing else; the
/// interpreter has no clock and does not pretend to.
///
/// The resumption continues *mid-sequence*: the statements after the delay run
/// and the ones before it do not run again.
#[test]
fn a_delay_reports_its_operand_and_resumes_mid_sequence() {
    let mut harness = Harness::new(
        "    reg first, second, third;\n\
     \x20   initial begin first = 1'b1; #5 second = 1'b1; third = 1'b1; end",
    );
    harness.set("first", "0");
    harness.set("second", "0");
    harness.set("third", "0");

    let suspension = expect_suspended(harness.run());
    assert_eq!(*suspension.wait(), DigitalWaitRequest::Delay(5));
    assert_eq!(harness.get("first"), "1");
    assert_eq!(harness.get("second"), "0");
    assert_eq!(harness.get("third"), "0");

    let state = suspension.resume_state().clone();
    expect_finished(harness.resume(0, &state));

    assert_eq!(harness.get("first"), "1", "the prefix did not run twice");
    assert_eq!(harness.get("second"), "1");
    assert_eq!(harness.get("third"), "1");
}

/// Section 9.9.1: an `initial` process runs once. Its function returns, so the
/// interpreter reports [`DigitalProcessOutcome::Finished`] and there is nothing
/// to resume.
#[test]
fn an_initial_process_finishes() {
    let mut harness = Harness::new(
        "    reg q;\n\
     \x20   initial q = 1'b0;",
    );
    harness.set("q", "x");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "0");
}

/// Section 9.9.2: an `always` process restarts. The lowering spells the restart
/// as a back edge, so the interpreter never sees a `Return` — every pass ends
/// at the same `Wait`, forever, and the loop is bounded only by this driver.
#[test]
fn an_always_process_suspends_forever() {
    let mut harness = Harness::new(
        "    reg clk, q, d;\n\
     \x20   always @(posedge clk) q <= d;",
    );
    harness.set("clk", "0");
    harness.set("d", "1");
    harness.set("q", "0");

    let suspension = expect_suspended(harness.run());
    let mut state = suspension.resume_state().clone();
    let first_block = state.block();

    for pass in 0..8 {
        let suspension = expect_suspended(harness.resume(0, &state));
        assert_eq!(
            suspension.resume_state().block(),
            first_block,
            "pass {pass} came back to the same suspension point"
        );
        state = suspension.resume_state().clone();
        harness.flush_nonblocking();
        assert_eq!(harness.get("q"), "1");
    }
}

/// The wait a process reports carries the terms the author wrote, edges and
/// all, so the kernel can match a change against them without re-reading the
/// IR.
#[test]
fn an_event_wait_reports_the_terms_it_was_compiled_with() {
    let mut harness = Harness::new(
        "    reg clk, rst, q;\n\
     \x20   always @(posedge clk or negedge rst) q <= 1'b1;",
    );
    let clk = harness.signal("clk");
    let rst = harness.signal("rst");

    let suspension = expect_suspended(harness.run());
    let DigitalWaitRequest::Event(terms) = suspension.wait() else {
        panic!("an event control must report an event wait");
    };
    assert_eq!(terms.len(), 2);
    assert_eq!(terms[0].signal, clk);
    assert_eq!(terms[0].edge, Some(DigitalEdge::Posedge));
    assert_eq!(terms[1].signal, rst);
    assert_eq!(terms[1].edge, Some(DigitalEdge::Negedge));

    // And the classification the kernel will apply to them. A rising clock
    // resumes the process; a rising reset does not, because the term asked for
    // the other direction.
    let zero = parse_value("0");
    let one = parse_value("1");
    let unknown = parse_value("x");
    assert!(any_term_is_satisfied(terms, clk, &zero, &one));
    assert!(!any_term_is_satisfied(terms, rst, &zero, &one));
    assert!(any_term_is_satisfied(terms, rst, &one, &zero));
    // Section 5 table 5-2: a transition into `x` from either rail is an edge.
    assert!(any_term_is_satisfied(terms, clk, &zero, &unknown));
    assert!(any_term_is_satisfied(terms, rst, &one, &unknown));
    assert_eq!(
        classify_edge(FourStateBit::Zero, FourStateBit::Unknown),
        Some(DigitalEdge::Posedge)
    );
    assert_eq!(
        classify_edge(FourStateBit::One, FourStateBit::Unknown),
        Some(DigitalEdge::Negedge)
    );
}

#[test]
fn empty_implicit_read_sets_suspend_without_subscriptions() {
    for stmt in ["always @* q = 1'b1;", "initial begin @*; q=1'b1; end"] {
        let mut harness = Harness::new(&format!("reg q; {stmt}"));
        let suspension = expect_suspended(harness.run());
        assert!(matches!(suspension.wait(), DigitalWaitRequest::Event(terms) if terms.is_empty()));
    }
}

/// Section 9.7.5: `@*` derives its terms from the read set of the statement it
/// guards. A change to a signal in that set resumes the process; a change to a
/// signal outside it does not, however close by it is declared.
#[test]
fn an_implicit_sensitivity_list_resumes_only_on_its_derived_set() {
    let mut harness = Harness::new(
        "    reg a, b, c, outside;\n\
     \x20   reg y;\n\
     \x20   always @* y = (a & b) | c;",
    );
    assert_eq!(
        harness
            .process(0)
            .static_sensitivity
            .as_ref()
            .expect("an opening `@*` has a static list")
            .origin,
        DigitalSensitivityOrigin::Implicit
    );

    harness.set("a", "1");
    harness.set("b", "1");
    harness.set("c", "0");
    harness.set("outside", "0");
    harness.set("y", "0");

    let suspension = expect_suspended(harness.run());
    let DigitalWaitRequest::Event(terms) = suspension.wait() else {
        panic!("`@*` must report an event wait");
    };

    let zero = parse_value("0");
    let one = parse_value("1");
    for name in ["a", "b", "c"] {
        let signal = harness.signal(name);
        assert!(
            any_term_is_satisfied(terms, signal, &zero, &one),
            "`{name}` is in the derived read set"
        );
    }
    // Neither the signal the process writes nor an unrelated declaration is a
    // trigger: `y` is an lvalue and `outside` appears nowhere in the statement.
    for name in ["y", "outside"] {
        let signal = harness.signal(name);
        assert!(
            !any_term_is_satisfied(terms, signal, &zero, &one),
            "`{name}` is not in the derived read set"
        );
    }

    // The terms are level-sensitive, so a rewrite of the same value is not an
    // event even though a write happened.
    let signal = harness.signal("a");
    assert!(!any_term_is_satisfied(terms, signal, &one, &one));

    // And resuming actually runs the body.
    let state = suspension.resume_state().clone();
    expect_suspended(harness.resume(0, &state));
    assert_eq!(harness.get("y"), "1");
}

// ===========================================================================
// Resume-state validation
// ===========================================================================

/// A resume state is checked against the function it is handed to. Resuming one
/// process with another's state is refused rather than performed on whatever
/// block happens to share the number.
#[test]
fn a_resume_state_from_another_process_is_refused() {
    let mut harness = Harness::new(
        "    reg clk, rst, q;\n\
     \x20   always @(posedge clk) q <= 1'b1;\n\
     \x20   always @(negedge rst) q <= 1'b0;",
    );
    harness.set("clk", "0");
    harness.set("rst", "1");
    harness.set("q", "0");

    let suspension = expect_suspended(harness.start(0));
    let state = suspension.resume_state().clone();
    assert_eq!(state.process(), harness.process(0).id);

    let refusal = resume(
        &harness.plan,
        &harness.plan.processes[1],
        &state,
        &mut harness.store,
    )
    .expect_err("a state from process 0 must not resume process 1");
    assert!(
        matches!(refusal, DigitalEvalError::ResumeProcessMismatch { .. }),
        "got {refusal:?}"
    );
    assert_eq!(
        harness.get("q"),
        "0",
        "the refused resumption changed nothing"
    );
}

// ===========================================================================
// Signed expressions (IEEE 1364-2005 section 5.4.2)
// ===========================================================================
//
// The IR tests pin which operand got which extension. These pin the numbers
// that come out, because the two can fail apart: an operand correctly
// sign-extended into an operator that then divides unsigned produces a wrong
// answer with a right-looking graph.
//
// Every fixture here is the same source twice, once with `signed` and once
// without, so what is being read is the *difference* the qualifier makes rather
// than an absolute value that might be right for the wrong reason.

/// Run one `initial` process and read one output.
fn signed_case(section: &str, output: &str) -> String {
    let mut harness = Harness::new(section);
    harness.run();
    harness.get(output)
}

/// Section 5.4.1's extension under section 5.4.2's rule, at the assignment.
///
/// `reg signed [3:0] a` holding `1111` is -1, and -1 in eight bits is
/// `11111111`. The same four bits in an unsigned `reg` are 15, and 15 in eight
/// bits is `00001111`. One declaration keyword, two values, and nothing else
/// in the fixture differs.
#[test]
fn a_signed_value_sign_extends_to_a_wider_target() {
    assert_eq!(
        signed_case(
            "    reg signed [3:0] a;\n\
             \x20   reg [7:0] product;\n\
             \x20   initial begin a = 4'b1111; product = a; end",
            "product",
        ),
        "11111111",
    );
    assert_eq!(
        signed_case(
            "    reg [3:0] a;\n\
             \x20   reg [7:0] product;\n\
             \x20   initial begin a = 4'b1111; product = a; end",
            "product",
        ),
        "00001111",
    );
}

/// Section 4.3.2: an `x` or `z` in the sign position extends with itself, so a
/// value whose sign is not known does not acquire a known one.
#[test]
fn an_unknown_sign_bit_extends_as_itself() {
    assert_eq!(
        signed_case(
            "    reg signed [3:0] a;\n\
             \x20   reg [7:0] product;\n\
             \x20   initial begin a = 4'bx111; product = a; end",
            "product",
        ),
        "xxxxx111",
    );
    // Unsigned, the same bits gain four known zeros: section 5.2.1's fill does
    // not consult the top bit at all.
    assert_eq!(
        signed_case(
            "    reg [3:0] a;\n\
             \x20   reg [7:0] product;\n\
             \x20   initial begin a = 4'bx111; product = a; end",
            "product",
        ),
        "0000x111",
    );
}

/// Section 4.1.6 with 5.4.2: `-1 < 0` holds between signed operands and does
/// not the moment either side is unsigned, where the same bits mean 15.
#[test]
fn a_relational_comparison_reads_its_operands_as_the_declaration_says() {
    let compare = |declarations: &str, expression: &str| {
        signed_case(
            &format!(
                "{declarations}\n\
                 \x20   reg y;\n\
                 \x20   initial begin a = 4'b1111; b = 4'b0000; y = {expression}; end",
            ),
            "y",
        )
    };
    assert_eq!(
        compare("    reg signed [3:0] a, b;", "a < b"),
        "1",
        "-1 < 0"
    );
    assert_eq!(compare("    reg [3:0] a, b;", "a < b"), "0", "15 < 0");
    // One unsigned operand is enough to make the whole comparison unsigned,
    // even though `a` is still declared signed.
    assert_eq!(
        compare("    reg signed [3:0] a;\n\x20   reg [3:0] b;", "a < b"),
        "0",
        "a signed operand compared against an unsigned one is read unsigned",
    );
}

/// Rule (b) reaching a comparison: `-1` is a signed 32-bit literal, so
/// `a == -1` sign-extends `a` to meet it and holds. The based spelling of the
/// same bit pattern is unsigned and does not.
#[test]
fn a_plain_decimal_literal_is_signed_and_a_based_one_is_not() {
    let compare = |expression: &str| {
        signed_case(
            &format!(
                "    reg signed [3:0] a;\n\
                 \x20   reg y;\n\
                 \x20   initial begin a = 4'b1111; y = {expression}; end",
            ),
            "y",
        )
    };
    assert_eq!(compare("a == -1"), "1");
    // `4'd15` is unsigned, so the comparison is unsigned and `a` is read as 15.
    assert_eq!(compare("a == 4'd15"), "1");
    // ...and against the signed spelling of the same four bits, both sides are
    // signed and both are -1.
    assert_eq!(compare("a == 4'sd15"), "1");
    // The discriminating pair, and it is the *literal's* marker that decides.
    // Against `8'sd15` both sides are signed, so `a` sign-extends to -1 and
    // meets 15: not equal. Against `8'd15` the literal is unsigned, which makes
    // the whole comparison unsigned, so `a` zero-extends to 15 and meets 15.
    // Same four bits on the left; two answers, from the marker alone.
    assert_eq!(compare("a == 8'sd15"), "0", "-1 is not 15");
    assert_eq!(
        compare("a == 8'd15"),
        "1",
        "an unsigned literal unsigns `a`"
    );
}

/// Section 4.1.5: signed and unsigned `+ - *` produce the same bits at a common
/// width — the whole difference is the extension that got them there — and `/`
/// and `%` do not.
#[test]
fn only_division_and_modulus_differ_between_signed_and_unsigned() {
    let compute = |signedness: &str, expression: &str| {
        signed_case(
            &format!(
                "    reg {signedness}[3:0] a, b;\n\
                 \x20   reg {signedness}[3:0] product;\n\
                 \x20   initial begin a = 4'b1001; b = 4'b0010; product = {expression}; end",
            ),
            "product",
        )
    };
    // Nine and two, or minus seven and two, at four bits: the same bits out.
    for expression in ["a + b", "a - b", "a * b"] {
        assert_eq!(
            compute("signed ", expression),
            compute("", expression),
            "`{expression}` at a common width is the same operation"
        );
    }
    // 9 / 2 = 4; -7 / 2 truncates toward zero to -3, which is `1101`.
    assert_eq!(compute("", "a / b"), "0100");
    assert_eq!(compute("signed ", "a / b"), "1101");
    // 9 % 2 = 1; -7 % 2 takes the sign of the first operand and is -1.
    assert_eq!(compute("", "a % b"), "0001");
    assert_eq!(compute("signed ", "a % b"), "1111");
}

/// Section 4.1.12: `>>>` shifts in the sign bit of a signed expression and
/// zeros otherwise, and `>>` shifts in zeros whatever the declaration says.
#[test]
fn arithmetic_right_shift_fills_with_the_sign_only_when_signed() {
    let shift = |signedness: &str, spelling: &str| {
        signed_case(
            &format!(
                "    reg {signedness}[7:0] a;\n\
                 \x20   reg [7:0] product;\n\
                 \x20   initial begin a = 8'b10000000; product = a {spelling} 2; end",
            ),
            "product",
        )
    };
    assert_eq!(shift("signed ", ">>>"), "11100000");
    assert_eq!(shift("", ">>>"), "00100000", "unsigned `>>>` is `>>`");
    assert_eq!(shift("signed ", ">>"), "00100000", "`>>` never sign-fills");
    // `<<<` is `<<`, which the standard states outright.
    assert_eq!(shift("signed ", "<<<"), shift("signed ", "<<"));
    assert_eq!(shift("signed ", "<<<"), "00000000");
}

/// Rules (d), (e) and (f) at run time: a part-select of a whole `reg signed` is
/// unsigned, so the expression containing it is, so the signed sibling reaches
/// it zero-extended. The same expression without the select sign-extends.
#[test]
fn a_select_makes_its_expression_unsigned() {
    let assign = |right: &str| {
        signed_case(
            &format!(
                "    reg signed [3:0] a;\n\
                 \x20   reg signed [7:0] product;\n\
                 \x20   initial begin a = 4'b1111; product = {right}; end",
            ),
            "product",
        )
    };
    // -1 + 0 at eight bits, both operands signed.
    assert_eq!(assign("a + 4'sd0"), "11111111");
    // `a[3:0]` is the same four bits and unsigned, so the sum is unsigned and
    // `a` is zero-extended: 15 + 15 = 30.
    assert_eq!(assign("a + a[3:0]"), "00011110");
    // A concatenation of one element, likewise.
    assert_eq!(assign("a + {a}"), "00011110");
}

/// The signedness travels *down* as well as up. In `(a + b) + c` with `a` and
/// `b` signed and `c` a plain `reg`, the unsigned `c` makes the whole
/// expression unsigned and the inner sum is computed unsigned too — which is
/// section 5.5's "determined from the whole context before evaluation".
#[test]
fn an_unsigned_operand_poisons_the_whole_expression() {
    let assign = |declarations: &str| {
        signed_case(
            &format!(
                "{declarations}\n\
                 \x20   reg [7:0] product;\n\
                 \x20   initial begin a = 4'b1111; b = 4'b0000; c = 4'b0000;\n\
                 \x20       product = (a + b) + c; end",
            ),
            "product",
        )
    };
    // All signed: -1 + 0 + 0 at eight bits.
    assert_eq!(assign("    reg signed [3:0] a, b, c;"), "11111111");
    // `c` unsigned: 15 + 0 + 0 at eight bits, and `a` was zero-extended even
    // though `a + b` on its own would have been signed.
    assert_eq!(
        assign("    reg signed [3:0] a, b;\n\x20   reg [3:0] c;"),
        "00001111",
    );
}

// ===========================================================================
// Real state (IEEE 1364-2005 section 3.9)
// ===========================================================================
//
// What a real-number model is built out of, and what could not be written
// before: a real value that is still there on the next clock edge. Every test
// here runs the state through at least one suspension, because a real that
// survives no suspension is a real expression rather than real state.

/// A process-local `real` accumulator, across a suspension.
///
/// The critical path, and the one nothing else covers: a process-local is an
/// SSA variable of the process function, so it does not live in the signal
/// store and nothing outside can hold it while the process is asleep. It
/// crosses the `Wait` as a resume argument or it does not cross at all — and
/// the interpreter starts a resumption with an empty value table, so a
/// lowering that assumed a register kept it would read nothing here.
///
/// The accumulator is read *and* written on each pass, which is what makes the
/// carry load-bearing: a lowering that re-initialised the local on resumption
/// would leave `acc` at section 3.9's `0.0` every time and the sum would be the
/// last addend rather than the total.
///
/// This case suspends inside a `forever`; the re-entry cases below also require
/// the static lifetime when control leaves and re-enters the declaring block.
#[test]
fn a_process_local_real_survives_a_suspension() {
    let mut harness = Harness::rnm(
        "module dut(clk, step, total);\n\
         \x20   input clk;\n\
         \x20   input wreal step;\n\
         \x20   output wreal total;\n\
         \x20   always begin : accumulate\n\
         \x20     real acc;\n\
         \x20     forever begin\n\
         \x20       @(posedge clk);\n\
         \x20       acc = acc + step;\n\
         \x20     end\n\
         \x20   end\n\
         endmodule\n",
    );

    const ADDENDS: [f64; 4] = [1.5, 0.25, -0.75, 4.0];
    harness.set("clk", "0");
    let mut state = expect_suspended(harness.start(0)).resume_state().clone();
    for (index, addend) in ADDENDS.iter().enumerate() {
        harness.set_real("step", *addend);
        // One resumption per rising edge. Falling edges do not satisfy a
        // `posedge` term, so a kernel would not resume there and neither does
        // this — resuming anyway would run the body twice per cycle.
        harness.set("clk", "1");
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
        harness.set("clk", "0");
        let expected: f64 = ADDENDS[..=index].iter().sum();
        // The resume state is the only place the accumulator can be, so
        // reading it out of the state is reading exactly the claim.
        assert!(
            state
                .arguments()
                .iter()
                .any(|value| matches!(value, DigitalScalar::Real(held) if *held == expected)),
            "after {} edge(s) the carried accumulator should be {expected}, and the state \
             carries {:?}",
            index + 1,
            state.arguments()
        );
    }
}

#[test]
fn named_block_locals_retain_values_when_control_reenters_the_block() {
    for process in [
        "always #1 begin : acc real x; x = x + 1.0; q = x; end",
        "always begin : acc real x; #1; x = x + 1.0; q = x; end",
        "initial forever begin : acc real x; #1; x = x + 1.0; q = x; end",
        "initial repeat (3) begin : acc real x; #1; x = x + 1.0; q = x; end",
    ] {
        let mut harness =
            Harness::from_source(&format!("module dut(output real q); {process} endmodule"));
        let mut state = expect_suspended(harness.start(0)).resume_state().clone();
        for expected in [1.0, 2.0, 3.0] {
            let outcome = harness.resume(0, &state);
            assert_eq!(harness.get_real("q"), expected, "{process}");
            if expected < 3.0 {
                state = expect_suspended(outcome).resume_state().clone();
            }
        }
    }
}

#[test]
fn static_local_initializer_bindings_include_self_forward_and_interleaved_types() {
    for stored in [false, true] {
        let finish = if stored {
            "q<=#1 8'h5a; n<=#1 3; r<=#1 2.5; @(q); out_q=q; out_n=n; out_r=r;"
        } else {
            ""
        };
        let source = format!(
            r#"
module init_scope;
 reg [7:0] q,later,out_q,out_forward,out_chain,out_comma;
 integer n,out_n,signed_result,rounded_result;
 real r,out_r,real_forward,converted_result;
 reg [15:0] word_result;
 initial begin n=77; r=9.5; end
 initial begin : work
   reg [7:0] q=q,forward=later;
   integer n=n,seed=3;
   real r=r,copy_real=tail;
   reg signed [3:0] small=-3;
   integer extended=small;
   real converted=(small<0) ? extended : 1.0/(seed-seed);
   reg [7:0] chain=seed+4;
   integer rounded=converted-0.5;
   reg [15:0] word=extended;
   reg [7:0] first=2,second=first+1;
   real tail; reg [7:0] later;
   out_q=q; out_forward=forward; out_n=n; out_r=r;
   real_forward=copy_real; signed_result=extended; converted_result=converted;
   out_chain=chain; rounded_result=rounded; word_result=word; out_comma=second;
   {finish}
 end
endmodule"#
        );
        let mut h = Harness::from_source(&source);
        h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
        h.plan.validate().unwrap();
        h.set("q", "10100101");
        h.set("later", "11111111");
        expect_finished(h.start(0));
        let outcome = h.start(1);
        assert_eq!(h.get("out_q"), "xxxxxxxx", "self reference binds the local");
        assert_eq!(h.get("out_n"), "x".repeat(32), "integer self reference");
        assert_eq!(h.get_real("out_r"), 0.0, "real self reference");
        assert_eq!(
            h.get("out_forward"),
            "xxxxxxxx",
            "forward local hides the module"
        );
        assert_eq!(h.get_real("real_forward"), 0.0, "forward real default");
        assert_eq!(h.get("signed_result"), format!("{:032b}", -3i32));
        assert_eq!(h.get_real("converted_result"), -3.0);
        assert_eq!(h.get("out_chain"), "00000111");
        assert_eq!(h.get("rounded_result"), format!("{:032b}", -4i32));
        assert_eq!(h.get("word_result"), "1111111111111101");
        assert_eq!(h.get("out_comma"), "00000011");
        assert_eq!(h.get("q"), "10100101", "module shadow left intact");
        assert_eq!(h.get("n"), format!("{:032b}", 77));
        assert_eq!(h.get_real("r"), 9.5);
        if stored {
            let wait = expect_suspended(outcome);
            let updates = std::mem::take(&mut h.store.deferred);
            assert_eq!(updates.len(), 3);
            for update in updates {
                apply_deferred(&h.plan, &mut h.store, &update).unwrap();
            }
            expect_finished(h.resume(1, wait.resume_state()));
            assert_eq!(h.get("out_q"), "01011010");
            assert_eq!(h.get("out_n"), format!("{:032b}", 3));
            assert_eq!(h.get_real("out_r"), 2.5);
        } else {
            expect_finished(outcome);
            assert!(h.plan.signals.iter().all(|signal| signal.local.is_none()));
        }
    }
}

#[test]
fn static_local_initializer_shadows_survive_nested_reentry_and_instances() {
    let mut h = Harness::from_module(
        r#"
module nested(output real inner_result, output reg [31:0] outer_result, output reg [3:0] rounded);
 parameter integer START=5;
 always begin : outer
   integer value=START;
   #1;
   begin : inner
     real value=value+1.0;
     reg [3:0] bits=value+0.5;
     inner_result=value; rounded=bits; value=value+1.0;
   end
   outer_result=value; value=value+1;
 end
endmodule
module top; nested a(); nested b(); endmodule
"#,
        Some("top"),
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let mut states: Vec<_> = (0..2)
        .map(|process| expect_suspended(h.start(process)).resume_state().clone())
        .collect();
    for cycle in 0..3 {
        for (process, (name, base)) in [("a", 5), ("b", 5)].into_iter().enumerate() {
            states[process] = expect_suspended(h.resume(process, &states[process]))
                .resume_state()
                .clone();
            assert_eq!(
                h.get_real(&format!("{name}.inner_result")),
                f64::from(cycle + 1)
            );
            assert_eq!(
                h.get(&format!("{name}.outer_result")),
                format!("{:032b}", base + cycle)
            );
            assert_eq!(
                h.get(&format!("{name}.rounded")),
                "0010",
                "initializer ran only at startup"
            );
        }
    }
}

#[test]
fn static_local_initializers_run_once_per_process_start() {
    let mut harness = Harness::from_source(
        r#"
module dut(output reg [7:0] q);
always #1 begin : acc
    reg [7:0] count = 8'd4;
    count = count + 1;
    q = count;
end
endmodule
"#,
    );
    for _ in 0..2 {
        let mut state = expect_suspended(harness.start(0)).resume_state().clone();
        for expected in ["00000101", "00000110", "00000111"] {
            state = expect_suspended(harness.resume(0, &state))
                .resume_state()
                .clone();
            assert_eq!(harness.get("q"), expected);
        }
    }
}

#[test]
fn static_local_state_survives_waits_outside_its_lexical_scope() {
    let mut harness = Harness::from_source(
        r#"
module dut(output real q, output real r);
initial forever begin
    #1;
    begin : left real x; x = x + 1.0; q = x; end
    #1;
    begin : right real x; x = x + 10.0; r = x; end
end
endmodule
"#,
    );
    let mut state = expect_suspended(harness.start(0)).resume_state().clone();
    for expected in [1.0, 2.0, 3.0] {
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
        assert_eq!(harness.get_real("q"), expected);
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
        assert_eq!(harness.get_real("r"), expected * 10.0);
    }
}

#[test]
fn static_locals_are_independent_between_instances_and_resume_snapshots() {
    let mut harness = Harness::from_module(
        r#"
module counter(output real q);
always #1 begin : acc real x; x = x + 1.0; q = x; end
endmodule
module dut(input clk);
counter a();
counter b();
endmodule
"#,
        Some("dut"),
    );
    let a = expect_suspended(harness.start(0)).resume_state().clone();
    let b = expect_suspended(harness.start(1)).resume_state().clone();
    let a_next = expect_suspended(harness.resume(0, &a))
        .resume_state()
        .clone();
    harness.resume(0, &a_next);
    assert_eq!(harness.get_real("a.q"), 2.0);
    // Replaying the saved frame restores its static values, not the values
    // left by a later evaluation or by another elaborated instance.
    harness.resume(0, &a);
    assert_eq!(harness.get_real("a.q"), 1.0);
    harness.resume(1, &b);
    assert_eq!(harness.get_real("b.q"), 1.0);
}

#[test]
fn resume_refuses_a_recompiled_process_before_writing_any_signal() {
    let mut old = Harness::new("reg q; initial #1 q = 1'b1;");
    let state = expect_suspended(old.run()).resume_state().clone();
    let mut changed = Harness::new("reg q; initial #1 q = 1'b0;");
    changed.set("q", "1");
    resume(
        &changed.plan,
        &changed.plan.processes[0],
        &state,
        &mut changed.store,
    )
    .expect_err("a resume frame must not enter a different compiled process");
    assert_eq!(changed.get("q"), "1", "refusal must precede all writes");
}

#[test]
fn a_portless_digital_module_executes_its_processes() {
    let mut harness = Harness::from_source("module dut; reg q; initial q = 1'b1; endmodule");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1");
}

#[test]
fn identical_recompilation_and_serialization_preserve_resume_identity() {
    let source = "reg q; initial #1 q = 1'b1;";
    let mut original = Harness::new(source);
    let state = expect_suspended(original.run()).resume_state().clone();
    let mut rebuilt = Harness::new(source);
    rebuilt.plan = serde_json::from_str(&serde_json::to_string(&rebuilt.plan).unwrap()).unwrap();
    rebuilt
        .plan
        .validate()
        .expect("round-trip preserves integrity");
    assert_eq!(
        original.plan.content_identity,
        rebuilt.plan.content_identity
    );
    expect_finished(rebuilt.resume(0, &state));
    assert_eq!(rebuilt.get("q"), "1");
}

#[test]
fn a_process_cannot_be_paired_with_another_containing_plan() {
    let mut original = Harness::new("reg q; initial #1 q = 1'b1;");
    let state = expect_suspended(original.run()).resume_state().clone();
    let mut changed = Harness::new("reg q; initial #1 q = 1'b0;");
    changed.set("q", "1");
    assert!(matches!(
        resume(
            &original.plan,
            &changed.plan.processes[0],
            &state,
            &mut changed.store
        ),
        Err(DigitalEvalError::ProcessNotInPlan(_))
    ));
    assert_eq!(changed.get("q"), "1");
}

/// A process-local `real` starts at zero; a four-state local starts at `x`.
///
/// Two clauses, and they disagree on purpose. IEEE 1364-2005 section 3.9 gives
/// a `real` variable an initial value of zero; section 4.2.2 gives an
/// unwritten `reg` or `integer` all-`x`. A `real` has no `x` to start at, so
/// the second rule cannot be stretched to cover it and the lowering needs a
/// separate answer — which is what this pins, by declaring one of each in one
/// declarative region and reading both out of the state the suspension carries
/// before anything writes either.
#[test]
fn an_unwritten_real_local_is_zero_and_a_four_state_one_is_unknown() {
    let mut harness = Harness::rnm(
        "module dut(clk);\n\
         \x20   input clk;\n\
         \x20   always begin : sample\n\
         \x20     real seen;\n\
         \x20     integer count;\n\
         \x20     @(posedge clk);\n\
         \x20     seen = seen + 1.0;\n\
         \x20     count = count + 1;\n\
         \x20   end\n\
         endmodule\n",
    );
    harness.set("clk", "0");
    let state = expect_suspended(harness.start(0)).resume_state().clone();
    let carried = state.arguments();
    assert_eq!(
        carried.len(),
        2,
        "both locals cross the suspension, got {carried:?}"
    );
    assert_eq!(
        carried[0],
        DigitalScalar::Real(0.0),
        "section 3.9: an unwritten `real` is zero"
    );
    let DigitalScalar::FourState(count) = &carried[1] else {
        panic!("the `integer` local must cross as a four-state value, got {carried:?}");
    };
    assert_eq!(
        count.spelling(),
        "x".repeat(32),
        "section 4.2.2: an unwritten `integer` is all-`x`"
    );
}

/// A module-level `real` written by a process, across a clock edge.
///
/// The canonical real-number-model idiom: a one-pole low-pass whose state is
/// the whole model. Written with `<=`, so the update is deferred to the
/// nonblocking region and the state a pass reads is the one the previous pass
/// left — which is what makes the recurrence the recurrence.
///
/// The expected values are the same recurrence evaluated in Rust, in the same
/// order and the same `f64` arithmetic, so agreement is exact rather than
/// within a tolerance.
#[test]
fn a_module_level_real_holds_state_across_a_clock_edge() {
    const K: f64 = 0.25;
    let mut harness = Harness::rnm(
        "module dut(clk, vin, vout);\n\
         \x20   parameter real K = 0.25;\n\
         \x20   input clk;\n\
         \x20   input wreal vin;\n\
         \x20   output wreal vout;\n\
         \x20   real state;\n\
         \x20   always @(posedge clk) state <= state + (vin - state) * K;\n\
         \x20   assign vout = state;\n\
         endmodule\n",
    );

    harness.set("clk", "0");
    // Process 0 is the `always`; process 1 is the continuous assignment, which
    // this test does not drive — `state` is read out of the store directly, so
    // what is being checked is the variable and not the net it feeds.
    let mut state = expect_suspended(harness.start(0)).resume_state().clone();
    let mut reference = 0.0f64;
    for step in 0..8 {
        let input = if step < 4 { 1.0 } else { 0.0 };
        harness.set_real("vin", input);
        harness.set("clk", "1");
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
        assert_eq!(
            harness.get_real("state"),
            reference,
            "the nonblocking update has not landed yet, so the state is still the old one"
        );
        harness.flush_nonblocking();
        reference += (input - reference) * K;
        assert_eq!(
            harness.get_real("state"),
            reference,
            "step {step} of the recurrence"
        );
        harness.set("clk", "0");
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
    }
    assert!(
        reference > 0.0,
        "the fixture must actually accumulate, or it proves nothing"
    );
}

#[test]
fn a_separate_real_declaration_completes_the_output_variable() {
    for declaration in ["output real q;", "output q; real q;"] {
        let mut h = Harness::rnm(&format!(
            "module dut(clk,q); input clk; {declaration}
             always @(posedge clk) q = -2.375;
             endmodule"
        ));
        h.set("clk", "0");
        let state = expect_suspended(h.run()).resume_state().clone();
        h.set("clk", "1");
        expect_suspended(h.resume(0, &state));
        assert_eq!(h.get_real("q"), -2.375);
        assert_eq!(h.drive_count(), 0);
    }
}

/// A blocking write to a real variable takes effect where it is written.
///
/// The other half of section 6.2's pair, and it goes straight into the store
/// rather than through a driver: a variable has no drivers, so the contribution
/// table stays empty and nothing is resolved.
#[test]
fn a_blocking_write_to_a_real_variable_lands_immediately() {
    let mut harness = Harness::rnm(
        "module dut(clk, vin, vout);\n\
         \x20   input clk;\n\
         \x20   input wreal vin;\n\
         \x20   output real vout;\n\
         \x20   always @(posedge clk) vout = vin * 2.0;\n\
         endmodule\n",
    );
    harness.set("clk", "0");
    let state = expect_suspended(harness.run()).resume_state().clone();
    harness.set_real("vin", 1.25);
    harness.set("clk", "1");
    expect_suspended(harness.resume(0, &state));
    assert_eq!(harness.get_real("vout"), 2.5);
    assert_eq!(
        harness.deferred_count(),
        0,
        "a blocking assignment defers nothing"
    );
    assert_eq!(
        harness.drive_count(),
        0,
        "a procedural write is not a driver contribution"
    );
}

/// `$realtobits` and `$bitstoreal` round-trip a real exactly.
///
/// Verilog-AMS LRM 2.4 section 3.7's own bridge. Exactness is the claim: the
/// conversion is the value's IEEE 754 storage rather than a rounding, so a
/// value with a long mantissa comes back bit for bit.
#[test]
fn a_real_round_trips_through_its_bit_pattern() {
    let mut harness = Harness::rnm(
        "module dut(clk, vin, vout);\n\
         \x20   input clk;\n\
         \x20   input wreal vin;\n\
         \x20   output real vout;\n\
         \x20   reg [63:0] pattern;\n\
         \x20   always @(posedge clk) begin\n\
         \x20     pattern = $realtobits(vin);\n\
         \x20     vout = $bitstoreal(pattern);\n\
         \x20   end\n\
         endmodule\n",
    );
    harness.set("clk", "0");
    let mut state = expect_suspended(harness.run()).resume_state().clone();
    for value in [0.1f64, -1.0 / 3.0, 1.7976931348623157e308, 0.0] {
        harness.set_real("vin", value);
        harness.set("clk", "1");
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
        assert_eq!(harness.get_real("vout"), value, "round trip of {value}");
        assert_eq!(
            harness.get("pattern"),
            format!("{:064b}", value.to_bits()),
            "the pattern is the IEEE 754 storage of {value}"
        );
        harness.set("clk", "0");
        state = expect_suspended(harness.resume(0, &state))
            .resume_state()
            .clone();
    }
}

/// `$bitstoreal` of a pattern with an unknown bit refuses at runtime.
///
/// Neither standard rules on this, and the ruling is stated on
/// [`DigitalEvalError::UnknownBitsToReal`]: the conversion is defined over an
/// IEEE 754 bit pattern and an `x` is the absence of a bit, so there is no real
/// to produce and none is invented. A `reg` nothing has written holds `x`
/// (section 4.2.2), which is how the case arises without contriving it.
#[test]
fn bitstoreal_refuses_an_unknown_bit() {
    let plan = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(
            "module dut(clk, vout);\n\
             \x20   input clk;\n\
             \x20   output real vout;\n\
             \x20   reg [63:0] pattern;\n\
             \x20   always @(posedge clk) vout = $bitstoreal(pattern);\n\
             endmodule\n",
        )
        .expect("fixture must lower to canonical IR")
        .digital;
    let mut store = Store {
        clock: None,
        values: plan
            .signals
            .iter()
            .map(|signal| FourStateValue::splat(signal.width, FourStateBit::Unknown))
            .collect(),
        reals: vec![0.0; plan.signals.len()],
        deferred: Vec::new(),
        driven: BTreeMap::new(),
        driven_reals: BTreeMap::new(),
        analog: vec![None; plan.analog_probes.len()],
        sites: plan.system_calls.clone(),
        calls: Vec::new(),
    };
    let clk = plan
        .signals
        .iter()
        .find(|signal| signal.name == "clk")
        .expect("declared")
        .id;
    store.values[usize::from(clk)] = parse_value("0");
    let outcome = start(&plan, &plan.processes[0], &mut store).expect("the process must suspend");
    let state = expect_suspended(outcome).resume_state().clone();
    store.values[usize::from(clk)] = parse_value("1");
    let error = resume(&plan, &plan.processes[0], &state, &mut store)
        .expect_err("an unknown pattern has no real");
    assert!(
        matches!(error, DigitalEvalError::UnknownBitsToReal(_)),
        "expected the unknown-bits refusal, got {error:?}"
    );
    assert!(
        error.to_string().contains("IEEE 754 bit pattern"),
        "the diagnostic must say why there is no answer, got {error}"
    );
}

// ===========================================================================
// Elaborated hierarchy (IEEE 1364-2005 sections 12.1.2 and 12.3)
// ===========================================================================
//
// The interpreter is unchanged by hierarchy, and that is the claim these
// tests make: a design of several modules is elaborated into one plan, and the
// same `start`/`resume`/`apply_deferred` that runs a single module runs it.
// Nothing below asks the plan which instance anything came from.

/// A whole elaborated design, run by the same interpreter one module is.
struct Design {
    plan: CanonicalDigitalPlan,
    store: Store,
    /// What each process is waiting for, once it has suspended.
    waits: Vec<Option<(DigitalWaitRequest, DigitalResumeState)>>,
}

impl Design {
    fn new(source: &str, module: &str) -> Self {
        let Harness { plan, store } = Harness::from_module(source, Some(module));
        let waits = vec![None; plan.processes.len()];
        Self { plan, store, waits }
    }

    fn signal(&self, name: &str) -> DigitalSignalId {
        self.plan
            .signals
            .iter()
            .find(|signal| signal.name == name)
            .unwrap_or_else(|| panic!("no elaborated signal named {name}"))
            .id
    }

    fn set(&mut self, name: &str, spelling: &str) {
        let id = self.signal(name);
        self.store.values[usize::from(id)] = parse_value(spelling);
    }

    fn get(&self, name: &str) -> String {
        self.store.values[usize::from(self.signal(name))].spelling()
    }

    fn set_real(&mut self, name: &str, value: f64) {
        let id = self.signal(name);
        self.store.reals[usize::from(id)] = value;
    }

    fn get_real(&self, name: &str) -> f64 {
        self.store.reals[usize::from(self.signal(name))]
    }

    /// Run every process from its entry, which is what a kernel does once at
    /// the start of a simulation.
    fn start_all(&mut self) {
        for index in 0..self.plan.processes.len() {
            let outcome = start(&self.plan, &self.plan.processes[index], &mut self.store)
                .expect("the process must run");
            self.record(index, outcome);
        }
    }

    fn record(&mut self, index: usize, outcome: DigitalProcessOutcome) {
        self.waits[index] = match outcome {
            DigitalProcessOutcome::Suspended(suspension) => Some(suspension.into_parts()),
            DigitalProcessOutcome::Finished | DigitalProcessOutcome::Halted(_) => None,
            DigitalProcessOutcome::Forked(_) | DigitalProcessOutcome::Disabling(_) => {
                panic!("this kernel stand-in runs no threads")
            }
        };
    }

    /// Apply every driver's latest contribution to the net it drives.
    ///
    /// A stand-in for the kernel's resolver, and no more than that: a net with
    /// two drivers has two contributions and a table between them, which is
    /// not the compiler's, so a fixture that reaches one is refused here
    /// rather than guessed at.
    fn resolve_drivers(&mut self) {
        let drives: Vec<DigitalDrive> = self.store.driven.values().cloned().collect();
        for drive in drives {
            publish_single_driver(&self.plan, &mut self.store, &drive);
        }
        // The real half of the same stand-in, held to the same one-driver rule
        // for the same reason (Verilog-AMS LRM 2.4 section 6.5.3).
        let real_drives: Vec<DigitalRealDrive> =
            self.store.driven_reals.values().cloned().collect();
        for drive in real_drives {
            let count = self.plan.drivers_of(drive.driver.signal).count();
            assert_eq!(
                count, 1,
                "multi-driver resolution belongs to the kernel; signal {:?} has {count} drivers",
                drive.driver.signal
            );
            self.store.reals[usize::from(drive.driver.signal)] = drive.value;
        }
    }

    /// Relax the continuous drivers to their fixed point.
    ///
    /// Every driver re-evaluates and re-drives on each pass, so a combinational
    /// network settles in as many passes as it has levels. Convergence is
    /// asserted rather than assumed: a network that never settles is a
    /// lowering defect, not a test that needs more passes.
    fn settle(&mut self) {
        for _ in 0..16 {
            let before = (self.store.values.clone(), self.store.reals.clone());
            for index in 0..self.plan.processes.len() {
                if self.plan.processes[index].kind != DigitalProcessKind::ContinuousAssign {
                    continue;
                }
                let Some((_, state)) = self.waits[index].clone() else {
                    continue;
                };
                let outcome = resume(
                    &self.plan,
                    &self.plan.processes[index],
                    &state,
                    &mut self.store,
                )
                .expect("a driver must resume");
                self.record(index, outcome);
            }
            self.resolve_drivers();
            if (self.store.values.clone(), self.store.reals.clone()) == before {
                return;
            }
        }
        panic!("the driver network did not settle");
    }

    /// Move one signal and resume whatever that transition satisfies.
    ///
    /// The sensitivity test is the interpreter's own
    /// [`any_term_is_satisfied`], so a process wakes here for exactly the
    /// reason a kernel would wake it.
    fn transition(&mut self, name: &str, spelling: &str) {
        let id = self.signal(name);
        let before = self.store.values[usize::from(id)].clone();
        let after = parse_value(spelling);
        self.store.values[usize::from(id)] = after.clone();

        let woken: Vec<usize> = (0..self.plan.processes.len())
            .filter(|index| match &self.waits[*index] {
                Some((DigitalWaitRequest::Event(terms), _)) => {
                    any_term_is_satisfied(terms, id, &before, &after)
                }
                _ => false,
            })
            .collect();
        for index in woken {
            let state = self.waits[index]
                .as_ref()
                .map(|(_, state)| state.clone())
                .expect("the process is suspended");
            let outcome = resume(
                &self.plan,
                &self.plan.processes[index],
                &state,
                &mut self.store,
            )
            .expect("the woken process must resume");
            self.record(index, outcome);
        }

        // Section 11: the nonblocking updates of the slot land after every
        // process in it has run, and the drivers settle on what they wrote.
        let updates = std::mem::take(&mut self.store.deferred);
        for update in &updates {
            apply_deferred(&self.plan, &mut self.store, update).expect("an update must apply");
        }
        self.settle();
    }
}

/// A gate library and a two-level structural design over it.
const NAND2: &str = "module nand2(y, a, b);\n\
                     \x20   output y;\n\
                     \x20   input a, b;\n\
                     \x20   wire y, a, b;\n\
                     \x20   assign y = ~(a & b);\n\
                     endmodule\n";

fn structural(child: &str, top_section: &str) -> String {
    format!(
        "{child}\n\
         module top(p, n);\n\
         \x20   inout p, n;\n\
         \x20   electrical p, n;\n\
         {top_section}\n\
         \x20   analog I(p, n) <+ V(p, n);\n\
         endmodule\n"
    )
}

/// A half adder built from two gate instances computes what a half adder
/// computes. The point is not the arithmetic: it is that two instances of two
/// different modules, connected through the parent's nets, evaluate together.
#[test]
fn a_structural_half_adder_computes_its_truth_table() {
    let library = "module xor2(y, a, b);\n\
                   \x20   output y;\n\
                   \x20   input a, b;\n\
                   \x20   wire y, a, b;\n\
                   \x20   assign y = a ^ b;\n\
                   endmodule\n\
                   module and2(y, a, b);\n\
                   \x20   output y;\n\
                   \x20   input a, b;\n\
                   \x20   wire y, a, b;\n\
                   \x20   assign y = a & b;\n\
                   endmodule\n";
    let source = structural(
        library,
        "    wire a, b, sum, carry;\n\
     \x20   xor2 x1(sum, a, b);\n\
     \x20   and2 a1(carry, a, b);",
    );

    for (a, b) in [("0", "0"), ("0", "1"), ("1", "0"), ("1", "1")] {
        let mut design = Design::new(&source, "top");
        design.set("a", a);
        design.set("b", b);
        design.start_all();
        design.resolve_drivers();
        design.settle();

        let expected_sum = u8::from((a == "1") ^ (b == "1"));
        let expected_carry = u8::from((a == "1") && (b == "1"));
        assert_eq!(design.get("sum"), expected_sum.to_string(), "a={a} b={b}");
        assert_eq!(
            design.get("carry"),
            expected_carry.to_string(),
            "a={a} b={b}"
        );
    }
}

/// Two levels of hierarchy: the top instantiates an AND that is itself two
/// NAND instances. Nothing in the plan says so — there is one flat network of
/// four nets and two drivers — and it computes `a & b`.
#[test]
fn a_two_level_hierarchy_computes_through_both_levels() {
    let library = format!(
        "{NAND2}\
         module and2(y, a, b);\n\
         \x20   output y;\n\
         \x20   input a, b;\n\
         \x20   wire y, a, b, n1;\n\
         \x20   nand2 g1(n1, a, b);\n\
         \x20   nand2 g2(y, n1, n1);\n\
         endmodule\n"
    );
    let source = structural(&library, "    wire a, b, y;\n     and2 u1(y, a, b);");

    for (a, b) in [("0", "0"), ("0", "1"), ("1", "0"), ("1", "1")] {
        let mut design = Design::new(&source, "top");
        // The elaborated design is flat: the inner net is the only one that
        // needed a hierarchical name.
        assert_eq!(design.plan.signals.len(), 4);
        assert_eq!(design.plan.processes.len(), 2);
        design.set("a", a);
        design.set("b", b);
        design.start_all();
        design.resolve_drivers();
        design.settle();
        let expected = u8::from((a == "1") && (b == "1"));
        assert_eq!(design.get("y"), expected.to_string(), "a={a} b={b}");
    }
}

/// The ISCAS-85 c17 benchmark, six instances of one gate module, over every
/// one of its thirty-two input vectors.
///
/// Six instances of one module is the case a flattening that lost identity
/// would get wrong in a way no smaller fixture would show: the gates share a
/// source module, three nets fan out to two gates each, and the answer depends
/// on every instance having evaluated its own inputs.
#[test]
fn the_c17_benchmark_computes_over_its_whole_input_space() {
    let source = structural(
        NAND2,
        "    wire n1, n2, n3, n6, n7;\n\
     \x20   wire n10, n11, n16, n19, n22, n23;\n\
     \x20   nand2 g10(n10, n1, n3);\n\
     \x20   nand2 g11(n11, n3, n6);\n\
     \x20   nand2 g16(n16, n2, n11);\n\
     \x20   nand2 g19(n19, n11, n7);\n\
     \x20   nand2 g22(n22, n10, n16);\n\
     \x20   nand2 g23(n23, n16, n19);",
    );

    for vector in 0u8..32 {
        let bit = |position: u8| u8::from(vector & (1 << position) != 0);
        let (n1, n2, n3, n6, n7) = (bit(0), bit(1), bit(2), bit(3), bit(4));
        // An independent evaluation of the same netlist, which is what makes
        // this a check rather than a restatement of the compiler's answer.
        let nand = |x: u8, y: u8| 1 - (x & y);
        let n10 = nand(n1, n3);
        let n11 = nand(n3, n6);
        let n16 = nand(n2, n11);
        let n19 = nand(n11, n7);
        let n22 = nand(n10, n16);
        let n23 = nand(n16, n19);

        let mut design = Design::new(&source, "top");
        for (name, value) in [("n1", n1), ("n2", n2), ("n3", n3), ("n6", n6), ("n7", n7)] {
            design.set(name, &value.to_string());
        }
        design.start_all();
        design.resolve_drivers();
        design.settle();
        assert_eq!(design.get("n22"), n22.to_string(), "vector {vector:05b}");
        assert_eq!(design.get("n23"), n23.to_string(), "vector {vector:05b}");
    }
}

/// A two-stage shift register: two instances of one flip-flop module, clocked
/// together.
///
/// The sequential case, and the one that needs per-instance process identity —
/// each edge resumes two processes, each writing its own instance's variable —
/// and the implicit driver of IEEE 1364-2005 section 12.3.9.2, which is what
/// carries each instance's `reg` out onto the net the next stage reads.
#[test]
fn a_two_stage_shift_register_shifts_one_stage_per_edge() {
    let source = structural(
        "module dff(q, clk, d);\n\
         \x20   output q;\n\
         \x20   input clk, d;\n\
         \x20   reg q;\n\
         \x20   wire clk, d;\n\
         \x20   always @(posedge clk) q <= d;\n\
         endmodule\n",
        "    wire clk, d, q1, q2;\n\
     \x20   dff u1(.q(q1), .clk(clk), .d(d));\n\
     \x20   dff u2(.q(q2), .clk(clk), .d(q1));",
    );
    let mut design = Design::new(&source, "top");
    design.set("clk", "0");
    design.set("d", "1");
    design.set("u1.q", "0");
    design.set("u2.q", "0");
    design.start_all();
    design.resolve_drivers();
    design.settle();
    assert_eq!(design.get("q1"), "0");
    assert_eq!(design.get("q2"), "0");

    // First edge: the `1` on `d` reaches the first stage only. Both flops
    // sampled at the same instant, so the second saw the *old* `q1`, which is
    // the whole reason a nonblocking assignment exists.
    design.transition("clk", "1");
    assert_eq!(design.get("q1"), "1");
    assert_eq!(design.get("q2"), "0");

    design.transition("clk", "0");
    assert_eq!(design.get("q1"), "1", "nothing happens on the falling edge");
    assert_eq!(design.get("q2"), "0");

    design.transition("clk", "1");
    assert_eq!(design.get("q1"), "1");
    assert_eq!(design.get("q2"), "1", "the second edge shifts it on");
}

/// Two instances driving one net are two contributions, kept apart.
///
/// The execution half of the multi-driver pin: the store holds one value per
/// driver identity, so nothing has overwritten anything. A collapse that
/// merged the two output ports into one driver of the net would have destroyed
/// one of these before a resolver could see it, and no assertion about the
/// net's *value* would have noticed.
#[test]
fn two_instances_driving_one_net_contribute_separately() {
    let source = structural(
        "module drv(y, a);\n\
         \x20   output y;\n\
         \x20   input a;\n\
         \x20   wire y, a;\n\
         \x20   assign y = a;\n\
         endmodule\n",
        "    wire a, b, bus;\n\
     \x20   drv d1(bus, a);\n\
     \x20   drv d2(bus, b);",
    );
    let mut design = Design::new(&source, "top");
    design.set("a", "1");
    design.set("b", "0");
    design.start_all();

    let bus = design.signal("bus");
    let drivers: Vec<DigitalDriverId> = design.plan.drivers_of(bus).map(|d| d.id).collect();
    assert_eq!(drivers.len(), 2);
    assert_eq!(design.store.driven.len(), 2, "one contribution per driver");
    let contributions: Vec<String> = drivers
        .iter()
        .map(|driver| design.store.driven[driver].value.spelling())
        .collect();
    assert_eq!(
        contributions,
        vec!["1".to_string(), "0".to_string()],
        "each instance published what it computed, and neither overwrote the other"
    );
}

/// A child's `output real` port drives a parent `wreal` net.
///
/// The `output reg` idiom of IEEE 1364-2005 section 12.3.9.2, with section
/// 3.9's `real` as the variable type: the port cannot be *joined* with the net
/// it connects to, because a variable and a net are different things, so it
/// keeps its own signal and the connection becomes an ordinary driver on the
/// outer net. That is the same elaboration a four-state variable port gets —
/// nothing is special-cased for reals — and this is what says the
/// generalisation holds end to end: the child's process writes its own port,
/// the synthesized driver publishes it, and the parent's net carries it.
#[test]
fn a_child_output_real_port_drives_a_parent_real_net() {
    let source = "module scaler(clk, vin, vout);\n\
                  \x20   input clk;\n\
                  \x20   input wreal vin;\n\
                  \x20   output real vout;\n\
                  \x20   always @(posedge clk) vout = vin * 3.0;\n\
                  endmodule\n\
                  module top(clk, src, sink);\n\
                  \x20   input clk;\n\
                  \x20   input wreal src;\n\
                  \x20   output wreal sink;\n\
                  \x20   scaler u1(clk, src, sink);\n\
                  endmodule\n";
    let mut design = Design::new(source, "top");

    let port = design.signal("u1.vout");
    let sink = design.signal("sink");
    assert_ne!(port, sink, "a variable port cannot be joined with a net");
    assert!(
        design.plan.signal(port).expect("declared").kind.is_real(),
        "the child's port carries a real"
    );
    assert!(
        design
            .plan
            .signal(port)
            .expect("declared")
            .procedurally_assignable,
        "`output real` is a variable, so a process may write it"
    );
    assert_eq!(
        design.plan.drivers_of(sink).count(),
        1,
        "the connection is exactly one driver of the outer net"
    );

    design.set("clk", "0");
    design.set_real("src", 1.5);
    design.start_all();
    design.transition("clk", "1");
    assert_eq!(
        design.get_real("u1.vout"),
        4.5,
        "the port holds what it wrote"
    );
    assert_eq!(
        design.get_real("sink"),
        4.5,
        "and the driver carried it to the parent's net"
    );
}

// ===========================================================================
// Cross-domain reads: Verilog-AMS LRM 2.4 section 7.3
// ===========================================================================

/// Section 7.3.3, and its own worked example: "All continuous nets can be
/// probed from a discrete context using access functions." The clause's
/// `always @(posedge clk) out = V(in);` is the shape below, and the point of
/// running it is that the probe is *executed* — it reaches the environment,
/// which is the only thing that knows what the analog solver has settled.
///
/// Section 7.3's opening paragraph is what makes the direction one-way: "Read
/// operations of nets and variables in both domains are allowed from both
/// contexts. Write operations of nets and variables are only allowed from the
/// context of their domain." So there is a probe and no contribution, here or
/// anywhere in a process.
#[test]
fn a_process_samples_a_continuous_net_when_it_wakes() {
    let mut harness = Harness::new(
        "    wire clk;\n\
         \x20   reg hi;\n\
         \x20   always @(posedge clk) hi <= (V(p, n) > 0.5);",
    );

    assert_eq!(
        harness
            .plan
            .analog_probes
            .iter()
            .map(|probe| probe.spelling())
            .collect::<Vec<_>>(),
        vec!["V(p, n)".to_string()],
        "the probe is registered on the plan, by the author's own net names"
    );

    harness.set("clk", "0");
    harness.set_analog("V(p, n)", 0.25);
    let DigitalProcessOutcome::Suspended(suspension) = harness.start(0) else {
        panic!("the process must suspend on its event control");
    };
    let state = suspension.resume_state().clone();

    // Below the threshold at the first edge.
    harness.set("clk", "1");
    let outcome = harness.resume(0, &state);
    harness.flush_nonblocking();
    assert_eq!(harness.get("hi"), "0", "0.25 V is not above 0.5 V");
    let DigitalProcessOutcome::Suspended(suspension) = outcome else {
        panic!("the process must suspend again");
    };
    let state = suspension.resume_state().clone();

    // The probe is a leaf pinned to its block, so the second edge reads the
    // solution that exists *then* rather than the one the first edge read.
    // That is the whole reason it is not common-subexpressioned.
    harness.set("clk", "0");
    harness.set_analog("V(p, n)", 0.75);
    harness.set("clk", "1");
    harness.resume(0, &state);
    harness.flush_nonblocking();
    assert_eq!(
        harness.get("hi"),
        "1",
        "the second sample is the second solution, not the first"
    );
}

/// A probe the environment has no analog solution for is refused, not read as
/// zero volts.
///
/// The distinction matters because an unbound net and a grounded one are
/// different circuits: a process that computed against a fabricated 0 V would
/// produce a plausible waveform for a design nobody described, which is the
/// same failure `$bitstoreal` on an `x` refuses rather than guessing at.
#[test]
fn a_probe_with_no_analog_solution_is_refused_by_name() {
    let mut harness = Harness::new(
        "    wire clk;\n\
         \x20   reg hi;\n\
         \x20   always @(posedge clk) hi <= (V(p, n) > 0.5);",
    );
    harness.set("clk", "0");
    let DigitalProcessOutcome::Suspended(suspension) = harness.start(0) else {
        panic!("the process must suspend on its event control");
    };
    let state = suspension.resume_state().clone();
    harness.set("clk", "1");

    let error = resume(
        &harness.plan,
        &harness.plan.processes[0],
        &state,
        &mut harness.store,
    )
    .expect_err("an unsampled probe must refuse");
    assert!(
        matches!(error, DigitalEvalError::AnalogProbeUnavailable(_)),
        "unexpected error: {error}"
    );
}

// ===========================================================================
// A declared index is a name (IEEE 1364-2005 sections 3.3.1 and 4.2.1)
// ===========================================================================

/// Section 3.3.1: the *left* bound is the most significant bit, whatever the
/// two bounds are, so a declared index names a bit rather than counting from
/// the least significant end.
///
/// `reg [7:4] q` is four bits called 7, 6, 5 and 4. `q[7]` is its most
/// significant and `q[4]` its least — not bit 7 and bit 4 of a four-bit value,
/// which are respectively off the end and off the end. Every one of the four
/// reads came back `x` before the position rule existed.
#[test]
fn a_bit_select_names_the_bit_the_declaration_names() {
    let mut harness = Harness::new(
        "    reg [7:4] q;\n\
     \x20   reg [3:0] seen;\n\
     \x20   initial seen = {q[7], q[6], q[5], q[4]};",
    );
    harness.set("q", "10xz");

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "10xz");
}

/// The same declaration written the other way round. Section 3.3.1 permits an
/// `lsb` greater than the `msb`, and the left bound is still the most
/// significant bit — so `[4:7]` names its top bit 4, and reading it in
/// declaration order gives back the value unchanged.
#[test]
fn an_ascending_declaration_still_names_its_leading_index_the_most_significant_bit() {
    let mut harness = Harness::new(
        "    reg [4:7] q;\n\
     \x20   reg [3:0] seen;\n\
     \x20   initial seen = {q[4], q[5], q[6], q[7]};",
    );
    harness.set("q", "10xz");

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "10xz");
}

/// The ascending case that was already reachable before any of this, and was
/// already wrong: `[0:7]` names its most significant bit 0 and its least 7.
///
/// A kernel that reads a declared index as a position answers this test with
/// the value reversed, which is why it is written out bit by bit.
#[test]
fn a_zero_anchored_ascending_declaration_reads_msb_first() {
    let mut harness = Harness::new(
        "    reg [0:7] q;\n\
     \x20   reg [7:0] seen;\n\
     \x20   initial seen = {q[0], q[1], q[2], q[3], q[4], q[5], q[6], q[7]};",
    );
    harness.set("q", "10xz0011");

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "10xz0011");
}

/// The declaration every design already used, unchanged: on `[7:0]` a declared
/// index and a position are the same number, which is why the defect stayed
/// invisible for as long as it did.
#[test]
fn a_descending_zero_anchored_declaration_is_the_identity() {
    let mut harness = Harness::new(
        "    reg [7:0] q;\n\
     \x20   reg [7:0] seen;\n\
     \x20   initial seen = {q[7], q[6], q[5], q[4], q[3], q[2], q[1], q[0]};",
    );
    harness.set("q", "10xz0011");

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "10xz0011");
}

/// A one-bit vector is not a scalar: `reg [3:3] s` has one bit, and that bit is
/// called 3.
#[test]
fn a_single_bit_vector_names_its_one_bit_by_its_bound() {
    let mut harness = Harness::new(
        "    reg [3:3] s;\n\
     \x20   reg [1:0] seen;\n\
     \x20   initial seen = {s[3], s[3]};",
    );
    harness.set("s", "1");

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "11");
}

#[test]
fn a_local_shadowing_a_parameter_is_not_folded_into_a_select() {
    let section = "parameter integer index = 0; reg [1:0] q;
         initial begin : work integer index; index = 1; q[index] = 1'b1; end";
    let mut harness = Harness::new(section);
    harness.set("q", "00");
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "10");
}

#[test]
fn digital_index_boundaries_do_not_panic_or_clamp() {
    for (section, diagnostic) in [
        ("reg q; initial q[-64'sh8000000000000000] = 1'b1;", "select"),
        (
            "parameter real idx = 1e30; reg q; initial q[idx] = 1'b1;",
            "select",
        ),
        (
            "parameter real idx = -1e30; reg q, seen; initial seen = q[idx];",
            "scalar has no bits to select",
        ),
    ] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&digital_module(section))
            .expect_err("unsupported index forms must fail explicitly");
        assert!(error.to_string().contains(diagnostic), "{section}: {error}");
    }
    for index in ["1e30", "-1e30", "-64'sh8000000000000000"] {
        let mut harness = Harness::new(&format!(
            "reg [0:0] q; reg seen; initial begin q[{index}]=1'b0; seen=q[{index}]; end"
        ));
        harness.set("q", "1");
        expect_finished(harness.run());
        assert_eq!(
            harness.get("q"),
            "1",
            "{index}: out-of-range writes do nothing"
        );
        assert_eq!(
            harness.get("seen"),
            "x",
            "{index}: out-of-range reads are unknown"
        );
    }
    // Negating the minimum signed 64-bit value wraps at its declared width.
    // Read indices now execute as digital expressions: the wrapped value
    // selects the minimum bound exactly, or yields X on a different range.
    for (bounds, expected) in [
        ("0:0", "x"),
        ("64'sh8000000000000000:64'sh8000000000000000", "1"),
    ] {
        let mut harness = Harness::new(&format!(
            "reg [{bounds}] q; reg seen; initial seen=q[-64'sh8000000000000000];"
        ));
        harness.set("q", "1");
        expect_finished(harness.run());
        assert_eq!(harness.get("seen"), expected);
    }
}

#[test]
fn digital_index_and_delay_boundary_values_execute_exactly() {
    let mut harness = Harness::new(
        "parameter real DELAY = 2147483647;
         reg [64'sh8000000000000000:64'sh8000000000000000] q;
         reg seen;
         initial begin
             q[64'sh8000000000000000] = 1'b1;
             seen = q[64'sh8000000000000000];
             #DELAY seen = 1'b0;
         end",
    );
    let DigitalProcessOutcome::Suspended(suspension) = harness.run() else {
        panic!("the boundary delay must suspend");
    };
    assert_eq!(harness.get("q"), "1");
    assert_eq!(harness.get("seen"), "1");
    assert_eq!(*suspension.wait(), DigitalWaitRequest::Delay(2147483647));
}

/// IEEE 1364-2005 section 9.7.1 makes a negative delay the unsigned 64-bit
/// time of the same bits, so `#-1` waits 2^64 - 1 units. A delay too long for
/// a tick count suspends the process for the longest one (`u64::MAX` ticks).
#[test]
fn parameter_delays_use_unsigned_time_before_saturating_at_the_longest_tick_count() {
    for (delay, expected) in [
        ("9223372036854775808.0", 1 << 63),
        ("1e30", u64::MAX),
        ("-2147483649", u64::MAX - 2147483648),
        ("-1", u64::MAX),
    ] {
        let section = format!("parameter real DELAY = {delay}; reg q; initial #DELAY q = 1'b1;");
        let mut harness = Harness::new(&section);
        assert_eq!(
            *expect_suspended(harness.run()).wait(),
            DigitalWaitRequest::Delay(expected),
            "{delay}"
        );
        assert_eq!(
            harness.get("q"),
            "x",
            "{delay}: the delayed write has not run"
        );
    }
}

#[test]
fn runtime_delays_sample_locals_signals_and_time_at_each_encounter() {
    // A delay expression is a read for @* even when its body writes a constant.
    for statement in ["#d q=1;", "q = #d 1;"] {
        let mut h = Harness::new(&format!("reg [7:0] d; reg q; always @* {statement}"));
        h.set("d", "00000001");
        let trigger = expect_suspended(h.run());
        let DigitalWaitRequest::Event(terms) = trigger.wait() else {
            panic!("implicit event wait")
        };
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].signal, h.signal("d"));
        let delay = expect_suspended(h.resume(0, trigger.resume_state()));
        assert_eq!(*delay.wait(), DigitalWaitRequest::Delay(1));
    }
    use rspice_veriloga::canonical_ir::DigitalClock;
    let mut h = Harness::from_source(
        "`timescale 1ns/100ps\nmodule timed;
         parameter integer count=0; reg [7:0] bits; wreal fraction; reg [3:0] stage;
         initial begin : work
           integer count; count=1; stage=0;
           #count stage=1;
           #bits stage=2;
           #fraction stage=3;
           #(10.0-$realtime) stage=4;
           #(8'd255+8'd1) stage=5;
         end endmodule",
    );
    h.set("bits", "00000010");
    h.set_real("fraction", 0.15);
    h.store.clock = Some(DigitalClock {
        tick: 0,
        absolute_seconds: 0.0,
    });
    let first = expect_suspended(h.run());
    assert_eq!(
        *first.wait(),
        DigitalWaitRequest::Delay(10),
        "local shadows parameter"
    );
    h.set("bits", "00000011");
    h.store.clock = Some(DigitalClock {
        tick: 10,
        absolute_seconds: 1e-9,
    });
    let second = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(*second.wait(), DigitalWaitRequest::Delay(30));
    h.set("bits", "00000111");
    h.set_real("fraction", 0.25);
    assert_eq!(
        *second.wait(),
        DigitalWaitRequest::Delay(30),
        "armed delay is captured"
    );
    h.store.clock = Some(DigitalClock {
        tick: 40,
        absolute_seconds: 4e-9,
    });
    let third = expect_suspended(h.resume(0, second.resume_state()));
    assert_eq!(
        *third.wait(),
        DigitalWaitRequest::Delay(3),
        "round at module precision"
    );
    h.store.clock = Some(DigitalClock {
        tick: 43,
        absolute_seconds: 4.3e-9,
    });
    let fourth = expect_suspended(h.resume(0, third.resume_state()));
    assert_eq!(*fourth.wait(), DigitalWaitRequest::Delay(57));
    h.store.clock = Some(DigitalClock {
        tick: 100,
        absolute_seconds: 10e-9,
    });
    let fifth = expect_suspended(h.resume(0, fourth.resume_state()));
    assert_eq!(
        *fifth.wait(),
        DigitalWaitRequest::Delay(0),
        "eight-bit sum wraps before delay conversion"
    );
    assert_eq!(h.get("stage"), "0100", "zero delay still suspends");
    expect_finished(h.resume(0, fifth.resume_state()));
    assert_eq!(h.get("stage"), "0101");
}

#[test]
fn runtime_delays_convert_unknown_signed_and_wide_values_without_clamping() {
    for (expression, ticks) in [
        ("8'bx0000001", 0),
        ("8'bz0000001", 0),
        ("8'hff", 255),
        ("129'd1", 1),
        ("64'd9007199254740992+1", 9007199254740993),
        ("-(129'sd18446744073709551616)", 0),
    ] {
        let mut h = Harness::new(&format!("reg q; initial #({expression}) q=1;"));
        assert_eq!(
            *expect_suspended(h.run()).wait(),
            DigitalWaitRequest::Delay(ticks),
            "{expression}"
        );
    }
    // Negative values become unsigned 64-bit time. Only a positive
    // magnitude beyond the full range saturates.
    for (expression, expected) in [
        ("8'shff", u64::MAX),
        ("-1", u64::MAX),
        ("-1.0", u64::MAX),
        ("-2.0", u64::MAX - 1),
        ("129'd18446744073709551617", u64::MAX),
        ("64'h8000000000000000", 1 << 63),
        ("64'h8000000000000001", (1 << 63) + 1),
    ] {
        let mut h = Harness::new(&format!("reg q; initial #({expression}) q=1;"));
        assert_eq!(
            *expect_suspended(h.run()).wait(),
            DigitalWaitRequest::Delay(expected),
            "{expression}"
        );
        assert_eq!(
            h.get("q"),
            "x",
            "{expression}: the delayed write has not run"
        );
    }
    // A delay that is no time at all is refused, naming the value the process
    // computed rather than an internal operand number.
    for (value, spelled) in [
        (f64::NAN, "NaN"),
        (f64::INFINITY, "inf"),
        (f64::NEG_INFINITY, "-inf"),
    ] {
        let mut h = Harness::new("wreal d; reg q; initial #d q=1;");
        h.set_real("d", value);
        let error = start(&h.plan, &h.plan.processes[0], &mut h.store).unwrap_err();
        assert!(
            matches!(error, DigitalEvalError::InvalidDelay { .. }),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!("delay {spelled}: a delay must be finite")
        );
    }
}

#[test]
fn dynamic_bit_writes_capture_targets_and_preserve_linked_ranges() {
    let source = r#"
module writes;
 reg [7:4] descending; reg [4:7] ascending;
 reg [7:4] memory[-1:0]; reg [4:7] ascending_memory[-1:0];
 integer index, word; real real_index; reg equal_reads;
 initial begin
   descending=0; ascending=0; memory[-1]=0; ascending_memory[-1]=0;
   index=6; real_index=5.5;
   descending[index]=1; ascending[index]=1;
   descending[5.5]=0; descending[real_index]=1;
   equal_reads=(descending[5.5]===descending[real_index]);
   descending[-1]=1; descending[1'bx]=1; descending[1'bz]<=#5 1;
   descending[96'h10000000000000000]=1; descending[1e30]=1;
   index=5; memory[-1][index]=1; memory[-1][9:6]=4'b0011;
   ascending_memory[-1][2:5]=4'b0110; ascending_memory[-1][index]=1;
   index=4; word=-1;
   descending[index]<=#5 1; ascending[index]<=#5 1;
   memory[word][index]<=#5 1;
   descending=4'b1000; index=5; word=0;
   descending[index]=#7 1;
 end
endmodule
module top; writes u1(); writes u2(); endmodule
"#;
    for (module, prefixes) in [("writes", vec![""]), ("top", vec!["u1.", "u2."])] {
        let mut h = Harness::from_module(source, Some(module));
        h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
        h.plan.validate().unwrap();
        let mut waits = Vec::new();
        for process in 0..h.plan.processes.len() {
            let DigitalProcessOutcome::Suspended(wait) = h.start(process) else {
                panic!("blocking intra-assignment delay");
            };
            assert!(matches!(wait.wait(), DigitalWaitRequest::Delay(7)));
            waits.push(wait);
        }
        assert_eq!(h.store.deferred.len(), prefixes.len() * 3);
        for prefix in &prefixes {
            assert_eq!(h.get(&format!("{prefix}descending")), "1000");
            assert_eq!(h.get(&format!("{prefix}ascending")), "0010");
            assert_eq!(h.get(&format!("{prefix}memory[-1]")), "1110");
            assert_eq!(h.get(&format!("{prefix}ascending_memory[-1]")), "1100");
            assert_eq!(h.get(&format!("{prefix}equal_reads")), "1");
            h.set(&format!("{prefix}index"), &format!("{:032b}", 6));
        }
        for (process, wait) in waits.into_iter().enumerate() {
            expect_finished(h.resume(process, wait.resume_state()));
        }
        for prefix in &prefixes {
            assert_eq!(
                h.get(&format!("{prefix}descending")),
                "1100",
                "blocking target is evaluated after the wait"
            );
        }
        for update in std::mem::take(&mut h.store.deferred) {
            assert!(matches!(update.wait, Some(DigitalWaitRequest::Delay(5))));
            apply_deferred(&h.plan, &mut h.store, &update).unwrap();
        }
        for prefix in &prefixes {
            assert_eq!(h.get(&format!("{prefix}descending")), "1101");
            assert_eq!(h.get(&format!("{prefix}ascending")), "1010");
            assert_eq!(h.get(&format!("{prefix}memory[-1]")), "1111");
        }
    }
}

#[test]
fn dynamic_bit_writes_validate_source_and_artifact_types() {
    use rspice_veriloga::canonical_ir::{CfgValueKind, CfgValueType};
    let source = "module writes; reg [7:4] q; integer index; initial begin index=5; q[index]<=1; end endmodule";
    let h = Harness::from_source(source);
    for mutation in 0..4 {
        let mut plan = h.plan.clone();
        let node = plan.processes[0]
            .function
            .values
            .iter_mut()
            .find(|node| {
                matches!(
                    node.kind,
                    CfgValueKind::DigitalPackedNonblockingWrite { .. }
                )
            })
            .unwrap();
        let CfgValueKind::DigitalPackedNonblockingWrite {
            signal,
            select,
            bounds,
            region,
            ..
        } = &mut node.kind
        else {
            unreachable!()
        };
        let expected = match mutation {
            0 => {
                *bounds = (8, 0);
                "bounds"
            }
            1 => {
                *region = DigitalSchedulingRegion::Active;
                "scheduling region"
            }
            2 => {
                *select = rspice_veriloga::canonical_ir::digital::DigitalArrayWriteSelect::Bit {
                    index: node.id,
                    signed: false,
                };
                "numeric selector"
            }
            _ => {
                let _ = signal;
                node.value_type = CfgValueType::Real;
                "effect or value type"
            }
        };
        let error = plan.validate().unwrap_err();
        assert!(format!("{error:?}").contains(expected), "{error:?}");
    }
    for (body, expected) in [
        ("reg q; initial q[0]=1;", "scalar has no bits to select"),
        (
            "reg q, seen; initial seen=q[0];",
            "scalar has no bits to select",
        ),
        (
            "reg q[0:1]; initial q[0][0]=1;",
            "a scalar element has no bits to select",
        ),
        ("real q; initial q[0]=1;", "no bits"),
        (
            "reg [7:4] q; integer i; initial q[i:4]=1;",
            "constant bounds",
        ),
        (
            "wire [7:4] q; integer i; assign q[i]=1;",
            "continuous bit driver",
        ),
    ] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&format!("module bad; {body} endmodule"))
            .map(|_| ())
            .expect_err("invalid or unsupported select");
        assert!(error.to_string().contains(expected), "{body}: {error}");
        assert!(
            !error.to_string().contains("Internal error"),
            "{body}: {error}"
        );
    }
}

fn addressable_local(plan: &CanonicalDigitalPlan, process: usize, name: &str) -> DigitalSignalId {
    plan.signals
        .iter()
        .find(|signal| {
            signal
                .local
                .as_ref()
                .is_some_and(|local| usize::from(local.process) == process && local.name == name)
        })
        .unwrap_or_else(|| panic!("missing local {process}:{name}"))
        .id
}

#[test]
fn local_storage_defers_typed_partial_updates_and_observes_events() {
    let mut h = Harness::from_source(
        r#"
module stored;
 reg [3:0] observed; real real_result; integer integer_result,index;
 initial begin : work
   reg [7:4] q=4'bzxxx; real saved=0; integer count=0;
   index=4; q[index]<=#2 1; index=6; q[7:6]<=#3 2'b10;
   saved<=#4 1.5; count<=#5 2; q[5]=1;
   @(q) observed=q;
   @(saved+count) real_result=saved;
   @(count) integer_result=count;
 end
endmodule"#,
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let q = addressable_local(&h.plan, 0, "q");
    let saved = addressable_local(&h.plan, 0, "saved");
    let count = addressable_local(&h.plan, 0, "count");
    let DigitalProcessOutcome::Suspended(first) = h.start(0) else {
        panic!("q event")
    };
    let DigitalWaitRequest::Event(terms) = first.wait() else {
        panic!("direct local event")
    };
    assert_eq!(terms[0].signal, q);
    assert_eq!(h.store.values[usize::from(q)].spelling(), "zx1x");
    let updates = std::mem::take(&mut h.store.deferred);
    assert_eq!(updates.len(), 4);
    for (update, delay) in updates.iter().zip([2, 3, 4, 5]) {
        assert!(matches!(update.wait,Some(DigitalWaitRequest::Delay(t)) if t==delay));
    }
    let old = h.store.values[usize::from(q)].clone();
    apply_deferred(&h.plan, &mut h.store, &updates[0]).unwrap();
    assert!(any_term_is_satisfied(
        terms,
        q,
        &old,
        &h.store.values[usize::from(q)]
    ));
    let DigitalProcessOutcome::Suspended(second) = h.resume(0, first.resume_state()) else {
        panic!("computed event")
    };
    assert_eq!(
        h.get("observed"),
        "zx11",
        "NBA captured bit 4 before index changed"
    );
    let (DigitalWaitRequest::Expressions(mut event), resume) = second.into_parts() else {
        panic!("computed local event")
    };
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    apply_deferred(&h.plan, &mut h.store, &updates[1]).unwrap();
    assert!(
        !event
            .observe(&h.plan, q, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    assert_eq!(h.store.values[usize::from(q)].spelling(), "1011");
    apply_deferred(&h.plan, &mut h.store, &updates[2]).unwrap();
    assert!(
        event
            .observe(&h.plan, saved, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    let DigitalProcessOutcome::Suspended(third) = h.resume(0, &resume) else {
        panic!("integer event")
    };
    assert_eq!(h.store.reals[usize::from(h.signal("real_result"))], 1.5);
    let old = h.store.values[usize::from(count)].clone();
    apply_deferred(&h.plan, &mut h.store, &updates[3]).unwrap();
    let DigitalWaitRequest::Event(terms) = third.wait() else {
        panic!("direct integer event")
    };
    assert!(any_term_is_satisfied(
        terms,
        count,
        &old,
        &h.store.values[usize::from(count)]
    ));
    expect_finished(h.resume(0, third.resume_state()));
    assert_eq!(h.get("integer_result"), format!("{:032b}", 2));
}

#[test]
fn local_storage_implicit_events_resolve_nested_shadows_and_reentry() {
    let mut h = Harness::from_source(
        r#"
module scoped; reg [3:0] t,observed; reg enable;
 always begin : outer_scope
   reg [3:0] t=7;
   @* begin : inner_scope
     reg [3:0] t=0;
     t<=#2 t+1; observed=t+enable;
   end
 end
endmodule"#,
    );
    let local = addressable_local(&h.plan, 0, "t");
    assert_eq!(
        h.plan.signals.iter().filter(|s| s.local.is_some()).count(),
        1,
        "only the inner t needs shared storage"
    );
    h.set("enable", "0");
    let DigitalProcessOutcome::Suspended(first) = h.start(0) else {
        panic!("implicit event")
    };
    let DigitalWaitRequest::Event(terms) = first.wait() else {
        panic!("implicit terms")
    };
    let watched: Vec<_> = terms.iter().map(|t| t.signal).collect();
    assert!(watched.contains(&local));
    assert!(watched.contains(&h.signal("enable")));
    assert!(!watched.contains(&h.signal("t")));
    h.set("enable", "1");
    let DigitalProcessOutcome::Suspended(second) = h.resume(0, first.resume_state()) else {
        panic!("reentry wait")
    };
    assert_eq!(h.get("observed"), "0001");
    let update = h.store.deferred.remove(0);
    apply_deferred(&h.plan, &mut h.store, &update).unwrap();
    let DigitalProcessOutcome::Suspended(_) = h.resume(0, second.resume_state()) else {
        panic!("next wait")
    };
    assert_eq!(
        h.get("observed"),
        "0010",
        "inner static initializer did not reset storage"
    );
    assert_eq!(h.store.values[usize::from(local)].spelling(), "0001");
}

#[test]
fn local_storage_event_edges_obey_lexical_types() {
    for source in [
        "module bad; initial begin : work real saved; @(posedge saved); end endmodule",
        "module bad; initial begin : work reg saved; reg saved; end endmodule",
    ] {
        let errors = VerilogACompiler::new(CompilerOptions::default())
            .compile(source)
            .unwrap_err();
        let message = format!("{errors:?}");
        assert!(
            message.contains("real storage has no bits") || message.contains("DuplicateSymbol"),
            "{message}"
        );
    }
    let mut h = Harness::from_source(
        "module scoped; real saved; initial saved=1.0; \
         initial begin : work reg saved=0; @(posedge saved); end endmodule",
    );
    let local = addressable_local(&h.plan, 1, "saved");
    let DigitalProcessOutcome::Suspended(wait) = h.start(1) else {
        panic!("local edge wait")
    };
    let DigitalWaitRequest::Event(terms) = wait.wait() else {
        panic!("direct local event")
    };
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].signal, local);
    assert_eq!(terms[0].edge, Some(DigitalEdge::Posedge));

    let mut real = Harness::from_source(
        "module real_event; initial begin : work real saved; @(saved); end endmodule",
    )
    .plan;
    let process = &mut real.processes[0];
    for block in &mut process.function.blocks {
        if let rspice_veriloga::canonical_ir::CfgTerminator::Wait {
            wait: rspice_veriloga::canonical_ir::DigitalWait::Event(terms),
            ..
        } = &mut block.terminator
        {
            terms[0].edge = Some(DigitalEdge::Posedge);
        }
    }
    let errors = real.validate().unwrap_err();
    assert!(format!("{errors:?}").contains("edge sensitivity requires integral storage"));
}

#[test]
fn local_storage_links_lifetimes_and_checks_declaration_identity() {
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};
    let source = "module stored; initial begin : work reg [4:7] q=0; q[5]<=#3 1; end endmodule";
    let base = Harness::from_source(source);
    let linked = link_digital_plans(
        &[
            DigitalLinkInstance {
                name: "b",
                plan: &base.plan,
                ports: &[],
            },
            DigitalLinkInstance {
                name: "a",
                plan: &base.plan,
                ports: &[],
            },
        ],
        &[],
        &rspice_veriloga::NoPipelineControl,
    )
    .unwrap();
    let mut h = base;
    h.plan = serde_json::from_slice(&serde_json::to_vec(&linked.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    h.store.values = h
        .plan
        .signals
        .iter()
        .map(|s| FourStateValue::splat(s.width, FourStateBit::Unknown))
        .collect();
    h.store.reals = vec![0.0; h.plan.signals.len()];
    for process in 0..2 {
        expect_finished(h.start(process));
    }
    let updates = std::mem::take(&mut h.store.deferred);
    assert_eq!(updates.len(), 2);
    assert_ne!(updates[0].target.signal, updates[1].target.signal);
    for (process, update) in updates.iter().enumerate() {
        let local = addressable_local(&h.plan, process, "q");
        assert_eq!(update.target.signal, local);
        apply_deferred(&h.plan, &mut h.store, update).unwrap();
        assert_eq!(
            h.store.values[usize::from(local)].spelling(),
            "0100",
            "the local remains addressable after its process returns"
        );
    }
    let mut invalid = h.plan.clone();
    let first = invalid.signals[0].local.clone();
    invalid.signals[1].local = first;
    let errors = invalid.validate().unwrap_err();
    assert!(format!("{errors:?}").contains("unique declaration"));
    let mut invalid = h.plan.clone();
    invalid.signals[0].local.as_mut().unwrap().process = 999usize.into();
    let errors = invalid.validate().unwrap_err();
    assert!(format!("{errors:?}").contains("owning process"));
}

#[test]
fn local_packed_updates_preserve_four_state_values_and_blocking_timing() {
    let source = r#"
module local_updates;
 integer selector, integer_result;
 reg [7:0] data, observed, clipped, concatenated, after_wait, looped;
 reg [3:0] ascending_result; reg [128:0] wide_result;
 initial begin : work
   reg [7:0] data; reg [4:7] ascending; reg [128:0] wide;
   integer count, i; real bit_index;
   selector=0; data=8'bzx10zx01;
   data[5:4]=2'b01; bit_index=1.5; data[bit_index]=1;
   data[1'bx]=0; data[1'bz]=0; data[129'h100000000000000000000]=0;
   data[-1]=0; data[99]=0;
   observed=data;
   data[9:6]=4'b1100; clipped=data;
   data[64'h20000000000003:64'h20000000000000]=0;
   ascending=4'bzx10; ascending[5:6]=2'b01; ascending[7]=1'bz;
   ascending_result=ascending;
   {data[7:6],data[1:0]}=4'bzx10; concatenated=data;
   count=-1; count[33:30]=4'bxx00; integer_result=count;
   wide=129'bz; wide[128:127]=2'b10; wide[64]=1'bx; wide_result=wide;
   data[selector] = #5 1'b1; after_wait=data;
   for(i=0;i<4;i=i+1) data[i]=i&1;
   looped=data;
 end
endmodule
module top; local_updates u1(); local_updates u2(); endmodule
"#;
    for (module, prefixes) in [("local_updates", vec![""]), ("top", vec!["u1.", "u2."])] {
        let mut h = Harness::from_module(source, Some(module));
        h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
        h.plan.validate().unwrap();
        for (process, prefix) in prefixes.iter().enumerate() {
            let DigitalProcessOutcome::Suspended(wait) = h.start(process) else {
                panic!("blocking wait")
            };
            assert!(matches!(wait.wait(), DigitalWaitRequest::Delay(5)));
            for (name, expected) in [
                ("data", "xxxxxxxx"),
                ("observed", "zx01z101"),
                ("clipped", "0001z101"),
                ("ascending_result", "z01z"),
                ("concatenated", "zx01z110"),
                ("integer_result", "00111111111111111111111111111111"),
            ] {
                assert_eq!(
                    h.get(&format!("{prefix}{name}")),
                    expected,
                    "{module}: {name}"
                );
            }
            assert_eq!(
                h.get(&format!("{prefix}wide_result")),
                format!("10{}x{}", "z".repeat(62), "z".repeat(64))
            );
            h.set(&format!("{prefix}selector"), &format!("{:032b}", 5));
            let continuation = wait.resume_state().clone();
            expect_finished(h.resume(process, &continuation));
            assert_eq!(h.get(&format!("{prefix}after_wait")), "zx11z110");
            assert_eq!(h.get(&format!("{prefix}looped")), "zx111010");
        }
    }
}

#[test]
fn local_packed_updates_survive_process_reentry() {
    let mut h = Harness::from_source(
        "module local_reentry; reg [3:0] observed;
         always begin : work
           reg [3:0] remembered=4'bzxxx; integer bit=0;
           #1; remembered[bit]=1; observed=remembered; bit=bit+1;
         end endmodule",
    );
    let DigitalProcessOutcome::Suspended(mut wait) = h.start(0) else {
        panic!("initial wait")
    };
    for expected in ["zxx1", "zx11", "z111", "1111"] {
        let DigitalProcessOutcome::Suspended(next) = h.resume(0, wait.resume_state()) else {
            panic!("next wait")
        };
        assert_eq!(h.get("observed"), expected);
        wait = next;
    }
}

#[test]
fn local_packed_updates_validate_artifact_operands_and_selections() {
    use rspice_veriloga::canonical_ir::{
        CfgValueKind, CfgValueType, digital::DigitalArrayWriteSelect,
    };
    let h = Harness::from_source(
        "module local_validation; reg [3:0] observed; integer index;
         initial begin : work reg [7:4] q;
           index=5; q=0; q[index]=1; q[6:5]=2; observed=q;
         end endmodule",
    );
    for mutation in 0..6 {
        let mut plan = h.plan.clone();
        let function = &mut plan.processes[0].function;
        let effect = function
            .values
            .iter()
            .find(|v| v.value_type == CfgValueType::Effect)
            .unwrap()
            .id;
        let node = function
            .values
            .iter_mut()
            .find(|v| matches!(v.kind, CfgValueKind::DigitalPackedUpdate { .. }))
            .unwrap();
        let CfgValueKind::DigitalPackedUpdate {
            input,
            bounds,
            select,
            value,
        } = &mut node.kind
        else {
            unreachable!()
        };
        let expected = match mutation {
            0 => {
                *bounds = (8, 4);
                "input/output type or bounds"
            }
            1 => {
                *value = *input;
                "replacement type"
            }
            2 => {
                node.value_type = CfgValueType::Real;
                "input/output type or bounds"
            }
            3 => {
                *select = DigitalArrayWriteSelect::Bit {
                    index: effect,
                    signed: false,
                };
                "numeric selector"
            }
            4 => {
                *select = DigitalArrayWriteSelect::Part { msb: 5, lsb: 6 };
                "width or direction"
            }
            _ => {
                *select = DigitalArrayWriteSelect::Part {
                    msb: i64::MAX,
                    lsb: i64::MIN,
                };
                "width or direction"
            }
        };
        let errors = plan.validate().unwrap_err();
        assert!(
            format!("{errors:?}").contains(expected),
            "mutation {mutation}: {errors:?}"
        );
    }
}

#[test]
fn packed_selection_validation_checks_fixed_write_artifacts() {
    use rspice_veriloga::canonical_ir::{CfgValueKind, CfgValueType, digital::DigitalWriteSelect};
    let h = Harness::from_source(
        "module fixed; reg [7:4] q; real realq; wire [7:4] w;
         initial begin realq=1.25; q=0; q[6:5]=3; q[7:6]<=2; end
         assign w[6:5]=2'b11; endmodule",
    );
    for mutation in 0..8 {
        let mut plan = h.plan.clone();
        let expected = if mutation == 5 {
            plan.drivers[0].target.select = DigitalWriteSelect::Part {
                msb: i64::MAX,
                lsb: i64::MIN,
            };
            "selection width or direction"
        } else {
            let (process, index) = plan
                .processes
                .iter()
                .enumerate()
                .find_map(|(p, process)| {
                    process
                        .function
                        .values
                        .iter()
                        .position(|node| match &node.kind {
                            CfgValueKind::DigitalBlockingWrite { target, .. } => {
                                matches!(mutation, 0 | 1 | 3 | 4)
                                    && matches!(target.select, DigitalWriteSelect::Part { .. })
                            }
                            CfgValueKind::DigitalNonblockingWrite { .. } => mutation == 2,
                            CfgValueKind::DigitalDriverWrite { .. } => matches!(mutation, 6 | 7),
                            _ => false,
                        })
                        .map(|index| (p, index))
                })
                .expect("fixture write");
            let function = &mut plan.processes[process].function;
            let node = &mut function.values[index];
            let (target, rhs) = match &mut node.kind {
                CfgValueKind::DigitalBlockingWrite { target, value }
                | CfgValueKind::DigitalNonblockingWrite { target, value, .. }
                | CfgValueKind::DigitalDriverWrite { target, value, .. } => (target, *value),
                _ => unreachable!(),
            };
            match mutation {
                0 => {
                    target.select = DigitalWriteSelect::Part {
                        msb: i64::MAX,
                        lsb: i64::MIN,
                    };
                    "selection width or direction"
                }
                1 => {
                    target.select = DigitalWriteSelect::Part { msb: 5, lsb: 6 };
                    "selection width or direction"
                }
                2 => {
                    target.signal = h.signal("realq");
                    target.select = DigitalWriteSelect::Bit(0);
                    "select bits of real storage"
                }
                3 | 6 => {
                    let rhs = &mut function.values[usize::from(rhs)];
                    rhs.kind = CfgValueKind::RealConstant(1.25);
                    rhs.value_type = CfgValueType::Real;
                    "effect or RHS type"
                }
                4 | 7 => {
                    node.value_type = CfgValueType::Real;
                    "effect or RHS type"
                }
                _ => unreachable!(),
            }
        };
        let errors = plan.validate().unwrap_err();
        assert!(
            format!("{errors:?}").contains(expected),
            "mutation {mutation}: {errors:?}"
        );
    }
}

#[test]
fn packed_selection_validation_rejects_public_updates_without_mutation() {
    use rspice_veriloga::canonical_ir::{
        digital::{DigitalWriteSelect, DigitalWriteTarget},
        digital_eval::apply_write,
    };
    let mut h = Harness::from_source(
        "module fixed; reg [7:4] q; real realq; wire w;
         initial begin q=10; realq=1.25; end assign w=1; endmodule",
    );
    let initial = h
        .plan
        .processes
        .iter()
        .position(|p| p.kind == DigitalProcessKind::Initial)
        .unwrap();
    expect_finished(h.start(initial));
    let before = (h.store.values.clone(), h.store.reals.clone());
    for (name, select, value) in [
        (
            "q",
            DigitalWriteSelect::Part {
                msb: i64::MAX,
                lsb: i64::MIN,
            },
            DigitalUpdate::FourState(parse_value("11")),
        ),
        (
            "q",
            DigitalWriteSelect::Part {
                msb: 131072,
                lsb: 0,
            },
            DigitalUpdate::FourState(parse_value("11")),
        ),
        (
            "q",
            DigitalWriteSelect::Part { msb: 5, lsb: 6 },
            DigitalUpdate::FourState(parse_value("11")),
        ),
        (
            "realq",
            DigitalWriteSelect::Whole,
            DigitalUpdate::FourState(parse_value("1")),
        ),
        (
            "w",
            DigitalWriteSelect::Whole,
            DigitalUpdate::FourState(parse_value("1")),
        ),
        ("q", DigitalWriteSelect::Whole, DigitalUpdate::Real(2.5)),
        (
            "realq",
            DigitalWriteSelect::Bit(0),
            DigitalUpdate::Real(2.5),
        ),
    ] {
        let target = DigitalWriteTarget {
            signal: h.signal(name),
            select,
        };
        let update = DigitalDeferredUpdate {
            target: target.clone(),
            value: value.clone(),
            region: DigitalSchedulingRegion::NonBlockingAssign,
            wait: None,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            apply_deferred(&h.plan, &mut h.store, &update)
        }))
        .expect("malformed update must return an error, never panic");
        assert!(
            matches!(result, Err(DigitalEvalError::InvalidWriteTarget(_))),
            "{update:?}: {result:?}"
        );
        if let DigitalUpdate::FourState(value) = value {
            let result = apply_write(&h.plan, &mut h.store, &target, &value);
            assert!(matches!(
                result,
                Err(DigitalEvalError::InvalidWriteTarget(_))
            ));
        }
        assert_eq!(h.store.values, before.0);
        assert_eq!(h.store.reals, before.1);
    }
    let update = DigitalDeferredUpdate {
        target: DigitalWriteTarget {
            signal: h.signal("realq"),
            select: DigitalWriteSelect::Whole,
        },
        value: DigitalUpdate::Real(2.5),
        region: DigitalSchedulingRegion::NonBlockingAssign,
        wait: None,
    };
    apply_deferred(&h.plan, &mut h.store, &update).unwrap();
    assert_eq!(h.store.reals[usize::from(h.signal("realq"))], 2.5);
    let target = DigitalWriteTarget {
        signal: h.signal("q"),
        select: DigitalWriteSelect::Part { msb: 9, lsb: 6 },
    };
    apply_write(&h.plan, &mut h.store, &target, &parse_value("0011")).unwrap();
    assert_eq!(h.get("q"), "1110");
}

#[test]
fn constant_vector_selections_clip_reads_writes_and_linked_targets() {
    let source = r#"
module selects;
 reg [7:4] descending; reg [4:7] ascending;
 reg [3:0] low, high, ascending_low, ascending_high, distant, local_part;
 reg [15:0] extended; reg missing_bit; integer count;
 initial begin : sample
   integer local_count;
   descending=4'b1010; ascending=4'b1010; count=-1; local_count=-1;
   low=descending[5:2]; high=descending[9:6];
   ascending_low=ascending[6:9]; ascending_high=ascending[2:5];
   distant=descending[64'h20000000000003:64'h20000000000000];
   local_part=local_count[33:30];
   extended=count[33:30]; missing_bit=descending[100];
   descending[5:2]=4'b0100; ascending[2:5]=4'b0110;
   descending[3]=1; descending[100]=1; ascending[3]=1; ascending[100]=1;
   descending[64'h20000000000003:64'h20000000000000]=0;
   descending[9:6] <= #5 4'b0011;
   ascending[6:9] <= #5 4'b1100;
 end
endmodule
module top; selects u1(); selects u2(); endmodule
"#;
    for (module, prefixes) in [("selects", vec![""]), ("top", vec!["u1.", "u2."])] {
        let mut h = Harness::from_module(source, Some(module));
        h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
        h.plan.validate().unwrap();
        for process in 0..h.plan.processes.len() {
            expect_finished(h.start(process));
        }
        for prefix in &prefixes {
            for (name, expected) in [
                ("low", "10xx"),
                ("high", "xx10"),
                ("ascending_low", "10xx"),
                ("ascending_high", "xx10"),
                ("distant", "xxxx"),
                ("local_part", "xx11"),
                ("extended", "000000000000xx11"),
                ("missing_bit", "x"),
                ("descending", "1001"),
                ("ascending", "1010"),
            ] {
                assert_eq!(
                    h.get(&format!("{prefix}{name}")),
                    expected,
                    "{module}: {prefix}{name}"
                );
            }
        }
        let updates = std::mem::take(&mut h.store.deferred);
        assert_eq!(updates.len(), prefixes.len() * 2);
        for update in updates {
            apply_deferred(&h.plan, &mut h.store, &update).unwrap();
        }
        for prefix in &prefixes {
            assert_eq!(h.get(&format!("{prefix}descending")), "1101");
            assert_eq!(h.get(&format!("{prefix}ascending")), "1011");
        }
    }
}

#[test]
fn packed_parameter_selections_validate_bounds_before_sizing() {
    for (selection, diagnostic) in [
        ("P[4294967295:0]", "width"),
        ("P[131072:0]", "width"),
        ("P[64'sh7fffffffffffffff:64'sh8000000000000000]", "width"),
        ("P[0:7]", "direction"),
        ("P[select:0]", "constant"),
        ("P[3.5:0]", "constant"),
        ("R[0]", "Packed"),
        ("R[3:0]", "Packed"),
    ] {
        let source = format!(
            "module invalid; parameter P=8'ha6; parameter real R=2.5; integer select; reg [7:0] q; initial begin select=3; q={selection}; end endmodule"
        );
        let compiled =
            std::panic::catch_unwind(|| VerilogACompiler::default().compile_canonical_ir(&source))
                .expect("invalid source must return a diagnostic, never panic");
        let error = compiled
            .map(|_| ())
            .expect_err("invalid selection was accepted");
        assert!(
            error.to_string().contains(diagnostic),
            "{selection}: {error}"
        );
        assert!(
            !error.to_string().contains("Internal error"),
            "{selection}: {error}"
        );
    }
}

#[test]
fn packed_parameter_selections_preserve_unsigned_clipped_values() {
    let mut h = Harness::from_source(
        r#"
module constants;
 parameter P=8'ha6; parameter SIGNED=8'sh80;
 reg [63:0] widened, unsigned_signed, whole_signed;
 reg [4:0] upper, lower; reg [3:0] far_bits, nested; reg invalid;
 initial begin
   widened=P[7:0]; unsigned_signed=SIGNED[7:0]; whole_signed=SIGNED;
   upper=P[10:6]; lower=P[2:-2]; invalid=P[100];
   far_bits=P[64'h20000000000003:64'h20000000000000];
   nested=P[(SIGNED[7:7]+2):0];
 end
endmodule
"#,
    );
    expect_finished(h.run());
    assert_eq!(h.get("widened"), format!("{:064b}", 0xa6));
    assert_eq!(h.get("unsigned_signed"), format!("{:064b}", 0x80));
    assert_eq!(h.get("whole_signed"), format!("{:064b}", -128i64 as u64));
    assert_eq!(h.get("upper"), "xxx10");
    assert_eq!(h.get("lower"), "110xx");
    assert_eq!(h.get("invalid"), "x");
    assert_eq!(h.get("far_bits"), "xxxx");
    assert_eq!(h.get("nested"), "0110");
}

#[test]
fn packed_selector_constants_use_digital_widths_and_exact_known_bits() {
    let mut h = Harness::from_source(
        r#"
module selectors;
 parameter HIGH = 4'd15;
 localparam LOW = 4'd2;
 reg [7:0] data, memory[-1:0];
 reg [3:0] wrapped, arithmetic, conditional, concat, array_read, exact;
 reg signed [-1:-4] negative; reg [1:0] signed_read;
 initial begin
   data=8'ha6; memory[-1]=8'hc9; memory[0]=0; negative=4'b1011;
   wrapped=data[(HIGH+4'd4):(LOW-4'd2)];
   arithmetic=data[(9%8)+2:((7&3)^3)];
   conditional=data[(1'bx ? 4'd3 : 4'd3):(2>1 ? 4'd0 : 4'd7)];
   concat=data[{2'b00,2'b11}:{4{1'b0}}];
   array_read=memory[-1][(HIGH+4'd4):(LOW-4'd2)];
   exact=data[(64'h20000000000003-64'h20000000000000):
              (64'h20000000000001-64'h20000000000001)];
   signed_read=negative[64'shffffffffffffffff:(64'shfffffffffffffffd+64'sd1)];
   memory[0][(HIGH+4'd4):0]=4'hb;
 end
endmodule
"#,
    );
    expect_finished(h.run());
    for name in ["wrapped", "arithmetic", "conditional", "concat", "exact"] {
        assert_eq!(h.get(name), "0110", "{name}");
    }
    assert_eq!(h.get("array_read"), "1001");
    assert_eq!(h.get("signed_read"), "10");
    assert_eq!(h.get("memory[0]"), "00001011");

    // No parameter default may disguise a process-local runtime bound.
    for source in [
        "parameter HI=3; reg [7:0] data; reg [3:0] q; initial begin : body integer HI; HI=3; q=data[HI:0]; end",
        "reg [7:0] data; reg [3:0] q; initial q=data[4'bx:0];",
        "reg [7:0] data; reg [3:0] q; initial q=data[3.5:0];",
        "reg [7:0] data; reg [3:0] q; initial q=data[64'h8000000000000000:0];",
        "reg [7:0] data; reg [3:0] q; initial q=data[$time:0];",
        "reg [7:0] data; reg [3:0] q; initial q=data[(1 ? 3 : $time):0];",
        "reg [7:0] data; reg [3:0] q; initial q=data[(1 ? 3 : $realtime):0];",
        "reg [7:0] data; reg [3:0] q; initial q=data[(1 ? 3 : V(p)):0];",
        "parameter HI=4'd3; reg [7:0] data; reg [3:0] q; initial begin : body reg [3:0] HI; HI=3; q=data[HI[3:0]:0]; end",
        "parameter HI=2'd3; reg [7:0] data; reg [3:0] q; initial begin : body integer HI; HI=3; q=data[{1{{1{HI}}}}:0]; end",
    ] {
        let result =
            VerilogACompiler::default().compile_canonical_ir_module(&digital_module(source), None);
        assert!(result.is_err(), "invalid bound accepted: {source}");
    }
}

#[test]
fn large_integer_index_expressions_select_the_exact_declared_bit() {
    let mut harness = Harness::new(
        "reg [9007199254740992+1:9007199254740992+1] q;
         reg seen;
         initial begin q[9007199254740992+1] = 1'b1; seen = q[9007199254740992+1]; end",
    );
    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1");
    assert_eq!(harness.get("seen"), "1");
}

/// Section 4.2.1: a part select runs in the declaration's direction, and takes
/// the bits it names.
#[test]
fn a_part_select_takes_the_bits_the_declaration_names() {
    let mut harness = Harness::new(
        "    reg [7:4] q;\n\
     \x20   reg [1:0] middle;\n\
     \x20   initial middle = q[6:5];",
    );
    harness.set("q", "10xz");

    expect_finished(harness.run());
    assert_eq!(harness.get("middle"), "0x");

    let mut harness = Harness::new(
        "    reg [4:7] q;\n\
     \x20   reg [1:0] middle;\n\
     \x20   initial middle = q[5:6];",
    );
    harness.set("q", "10xz");

    expect_finished(harness.run());
    assert_eq!(harness.get("middle"), "0x");

    // The whole of a non-zero-anchored vector, named by its own bounds.
    let mut harness = Harness::new(
        "    reg [7:4] q;\n\
     \x20   reg [3:0] all;\n\
     \x20   initial all = q[7:4];",
    );
    harness.set("q", "10xz");

    expect_finished(harness.run());
    assert_eq!(harness.get("all"), "10xz");
}

/// The brief's own example: a concatenation of a part select of a
/// non-zero-anchored vector and one of an ordinary vector.
#[test]
fn a_concatenation_of_two_declarations_takes_each_ones_named_bits() {
    let mut harness = Harness::new(
        "    reg [7:4] x;\n\
     \x20   reg [3:0] y;\n\
     \x20   reg [7:0] both;\n\
     \x20   initial both = {x[7:4], y[3:0]};",
    );
    harness.set("x", "1010");
    harness.set("y", "0011");

    expect_finished(harness.run());
    assert_eq!(harness.get("both"), "10100011");
}

/// A write names bits the same way a read does, and leaves the rest alone.
#[test]
fn a_partial_write_names_its_bits_the_way_the_declaration_does() {
    let mut harness = Harness::new(
        "    reg [7:4] q;\n\
     \x20   initial begin\n\
     \x20      q[7] = 1'b1;\n\
     \x20      q[6:5] = 2'b01;\n\
     \x20   end",
    );
    harness.set("q", "0000");

    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1010");

    let mut harness = Harness::new(
        "    reg [4:7] q;\n\
     \x20   initial begin\n\
     \x20      q[4] = 1'b1;\n\
     \x20      q[5:6] = 2'b01;\n\
     \x20   end",
    );
    harness.set("q", "0000");

    expect_finished(harness.run());
    assert_eq!(harness.get("q"), "1010");
}

/// An `integer`'s bits are numbered [31:0] by section 3.9, so its top bit is
/// selectable by name and is the sign bit rather than a read off the end.
#[test]
fn an_integer_numbers_its_bits_thirty_one_down_to_zero() {
    let mut harness = Harness::new(
        "    reg [1:0] seen;\n\
     \x20   initial begin: body\n\
     \x20      integer i;\n\
     \x20      i = 1;\n\
     \x20      seen = {i[31], i[0]};\n\
     \x20   end",
    );

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "01");
}

/// A process-local `reg` carries its own declaration, so a select on one is
/// resolved against the bounds it was written with rather than against a bare
/// width.
#[test]
fn a_process_local_reg_names_its_bits_by_its_own_declaration() {
    let mut harness = Harness::new(
        "    reg [3:0] seen;\n\
     \x20   initial begin: body\n\
     \x20      reg [7:4] t;\n\
     \x20      t = 4'b1001;\n\
     \x20      seen = {t[7], t[6], t[5], t[4]};\n\
     \x20   end",
    );

    expect_finished(harness.run());
    assert_eq!(harness.get("seen"), "1001");
}

#[test]
fn computed_event_expressions_track_result_edges_and_dynamic_indices() {
    let mut h = Harness::from_source(
        "module computed; reg a,b,q; reg [2:0] bus; reg [1:0] index;
         initial begin a=0; b=0; q=0; bus=0; index=0;
           @(posedge (a & b) or bus[index]) q=1;
         end endmodule",
    );
    let transported: CanonicalDigitalPlan =
        serde_json::from_str(&serde_json::to_string(&h.plan).unwrap()).unwrap();
    transported.validate().unwrap();
    assert_eq!(transported, h.plan);
    let DigitalProcessOutcome::Suspended(suspension) = h.run() else {
        panic!("must wait");
    };
    let (DigitalWaitRequest::Expressions(mut wait), resume) = suspension.into_parts() else {
        panic!("computed wait");
    };
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    for (name, bits, expected) in [
        ("b", "1", false),
        ("bus", "010", false),
        ("index", "01", true),
    ] {
        h.set(name, bits);
        let signal = h.signal(name);
        assert_eq!(
            wait.observe(&h.plan, signal, &evaluator, &mut h.store, &mut scratch)
                .unwrap(),
            expected,
            "{name}"
        );
    }
    expect_finished(h.resume(0, &resume));
    assert_eq!(h.get("q"), "1");

    // Real results have value-change events; four-state comparisons of real
    // operands have ordinary bit edges. Repeated references to one input are legal.
    for event in ["a+a", "posedge (a > 0.5)", "posedge b or negedge b", "1'b0"] {
        let source = format!(
            "module events; real a; reg b,q; initial begin a=0.0; q=0; @({event}) q=1; end endmodule"
        );
        VerilogACompiler::default()
            .compile_canonical_ir_module(&source, None)
            .unwrap();
    }
    let source = "module local_event; initial begin : scope real saved; saved=0.0; @($realtobits(saved)); end endmodule";
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir_module(source, None)
        .unwrap();
    assert_eq!(
        artifact
            .digital
            .signals
            .iter()
            .filter(|signal| signal.local.is_some())
            .count(),
        1
    );
}

#[test]
fn computed_event_dependencies_use_exact_runtime_bit_indices() {
    let mut h = Harness::from_source(
        "module bits; reg [-2:1] bus; reg signed [95:0] index; reg q; initial q=bus[index]; endmodule",
    );
    h.set("bus", "1001");
    for (index, expected) in [
        (format!("{}10", "1".repeat(94)), "1"), // -2, above 64 bits
        ("1".repeat(96), "0"),                  // -1
        (format!("{}1", "0".repeat(95)), "1"),
        ("0".repeat(96), "0"),
        (format!("{}10", "0".repeat(94)), "x"), // beyond upper declared index
        (format!("01{}", "0".repeat(94)), "x"), // large known positive index
        ("x".repeat(96), "x"),
        ("z".repeat(96), "x"),
    ] {
        h.set("index", &index);
        expect_finished(h.run());
        assert_eq!(h.get("q"), expected, "index {index}");
    }
}

#[test]
fn repeat_controls_normalize_counts_and_bypass_zero_event_evaluation() {
    let mut invalid = Harness::from_source(
        "module invalid_count; wreal count; reg q; initial q <= repeat(count) @(1'b0) 1; endmodule",
    );
    for count in [f64::NAN, f64::INFINITY, 3e10] {
        invalid.set_real("count", count);
        assert!(matches!(
            start(
                &invalid.plan,
                &invalid.plan.processes[0],
                &mut invalid.store
            ),
            Err(DigitalEvalError::InvalidRepeatCount { .. })
        ));
        assert_eq!(invalid.deferred_count(), 0);
    }

    for (count, expected) in [
        ("-1", 0),
        ("-2'd1", 3),
        ("2'b1x", 0),
        ("2'b1z", 0),
        ("0", 0),
        ("2.5", 3),
        ("-0.5", 0),
        ("3", 3),
    ] {
        let mut h = Harness::from_source(&format!(
            "module counts; reg [7:0] n; initial begin n=0; repeat ({count}) n=n+1; end endmodule"
        ));
        expect_finished(h.run());
        assert_eq!(h.get("n"), format!("{expected:08b}"), "count {count}");
        if expected == 0 {
            let mut h = Harness::from_source(&format!(
                "module skip; reg q,n,seen; initial begin q=0; n=0;
                 q = repeat ({count}) @($bitstoreal(64'bx)) 1;
                 n <= repeat ({count}) @($bitstoreal(64'bx)) 1;
                 seen=q & ~n; end endmodule"
            ));
            expect_finished(h.run());
            assert_eq!(h.get("seen"), "1", "blocking immediate; NBA pending");
            h.flush_nonblocking();
            assert_eq!(h.get("n"), "1");
        }
    }
}

#[test]
fn repeat_controls_capture_wide_counts_data_and_implicit_dependencies_once() {
    let mut generated = Harness::from_source(
        "module generated; reg clk; reg [1:0] q; genvar i;
         generate for(i=0;i<2;i=i+1) begin: g
           initial q[i] <= repeat(i+1) @(posedge clk) 1'b1;
         end endgenerate endmodule",
    );
    for index in 0..2 {
        expect_finished(generated.start(index));
    }
    assert_eq!(
        generated
            .store
            .deferred
            .iter()
            .map(|update| match &update.wait {
                Some(DigitalWaitRequest::Repeated { count, .. }) =>
                    count.remaining().to_u64().unwrap(),
                _ => panic!("generated repeat count"),
            })
            .collect::<Vec<_>>(),
        [1, 2]
    );

    let mut h = Harness::from_source(
        "module capture; reg [95:0] n; reg [7:0] data,q,implicit_q; reg clk,done;
         initial begin data=8'h42; done=0;
           q <= repeat (n) @(posedge clk) data;
           implicit_q <= repeat (2) @* data;
           n=0; data=8'h99; done=1;
         end endmodule",
    );
    h.set("n", &format!("{}1{}", "0".repeat(31), "0".repeat(64)));
    let transported: CanonicalDigitalPlan =
        serde_json::from_str(&serde_json::to_string(&h.plan).unwrap()).unwrap();
    transported.validate().unwrap();
    assert_eq!(transported, h.plan);
    expect_finished(h.run());
    assert_eq!(h.get("done"), "1");
    assert_eq!(h.deferred_count(), 2);
    let Some(DigitalWaitRequest::Repeated { count, event }) = &h.store.deferred[0].wait else {
        panic!("repeated event");
    };
    assert_eq!(count.remaining().width(), 96);
    let mut count = count.clone();
    assert!(!count.consume());
    assert_eq!(
        count.remaining().spelling(),
        format!("{}{}", "0".repeat(32), "1".repeat(64))
    );
    assert!(matches!(event.as_ref(), DigitalWaitRequest::Event(_)));
    assert_eq!(
        h.store.deferred[0].value,
        DigitalUpdate::FourState(FourStateValue::from_u64(8, 0x42))
    );
    let Some(DigitalWaitRequest::Repeated { count, event }) = &h.store.deferred[1].wait else {
        panic!("repeated implicit event");
    };
    assert_eq!(count.remaining().to_u64(), Some(2));
    let DigitalWaitRequest::Event(terms) = event.as_ref() else {
        panic!("implicit dependencies");
    };
    assert_eq!(
        terms.iter().map(|term| term.signal).collect::<Vec<_>>(),
        [h.signal("data")]
    );
}

/// VAMS-2023 4.2.1.1–3: convert numbers, preserving integral subexpressions.
#[test]
fn mixed_numeric_conversions_preserve_sign_width_rounding_and_clock_values() {
    use rspice_veriloga::canonical_ir::DigitalClock;
    let mut harness = Harness::from_source(
        r#"
module numeric;
    reg signed [7:0] s;
    reg [7:0] u, up, down, wrapped;
    reg [95:0] wide, wide_round;
    reg signed [95:0] wide_signed;
    reg [3:0] nibble;
    reg [63:0] pattern;
    reg ok;
    real a,b,c,d,signed_mix,unsigned_mix,wide_real,negative_wide,own_width,local_real,selected,rem,power;
    initial begin : work
        integer i;
        real local_value;
        i=-3; s=-2; u=254; wide=96'h000100000000000000000001;
        wide_signed=-3; negative_wide=wide_signed; nibble=15; own_width=(nibble+4'd1)+0.0;
        a=3+5.0; b=1/2; c=8.0+(1/2); d=1/2.0;
        signed_mix=s+0.5; unsigned_mix=u+0.5; wide_real=wide;
        local_value=i; local_real=local_value;
        selected=1 ? 2 : 1.25;
        rem=-10.5%3; power=2.0**3;
        up=35.5; down=-1.5; wrapped=255.5;
        wide_round=1208925819614629174706176.0;
        pattern=$realtobits(1);
        ok=($realtime>0 && 0<$realtime && s<0.0 && u>0.0 && !0.0 && (1.0 || 1'bx) && !(0.0 && 1'bx));
    end
endmodule
"#,
    );
    // Serialization carries both conversions and their width/sign contracts.
    harness.plan = serde_json::from_str(&serde_json::to_string(&harness.plan).unwrap()).unwrap();
    harness.plan.validate().unwrap();
    harness.store.clock = Some(DigitalClock {
        tick: 1,
        absolute_seconds: 1e-9,
    });
    assert!(matches!(harness.start(0), DigitalProcessOutcome::Finished));
    for (name, expected) in [
        ("a", 8.0),
        ("b", 0.0),
        ("c", 8.0),
        ("d", 0.5),
        ("signed_mix", -1.5),
        ("unsigned_mix", 254.5),
        ("wide_real", 2.0_f64.powi(80)),
        ("negative_wide", -3.0),
        ("own_width", 0.0),
        ("local_real", -3.0),
        ("selected", 2.0),
        ("rem", -1.5),
        ("power", 8.0),
    ] {
        assert_eq!(harness.get_real(name), expected, "{name}");
    }
    assert_eq!(harness.get("up"), "00100100");
    assert_eq!(harness.get("down"), "11111110");
    assert_eq!(harness.get("wrapped"), "00000000");
    assert_eq!(harness.get("wide_round"), format!("{:096b}", 1_u128 << 80));
    assert_eq!(
        harness.get("pattern"),
        format!("{:064b}", 1.0_f64.to_bits())
    );
    assert_eq!(harness.get("ok"), "1");
}

#[test]
fn numeric_conversion_zeroes_unknown_bits_and_makes_nonfinite_reals_unknown() {
    // IEEE 1364-2005 section 4.8.2: converting to real treats x and z bits as
    // 0, here the sign bit of a signed value and a low bit (Icarus agrees).
    for digit in ["x", "z"] {
        let mut harness = Harness::from_source(
            "module unknown; reg signed [95:0] data; real r; initial r=data+1.0; endmodule",
        );
        harness.set("data", &format!("{digit}{}{digit}1", "0".repeat(93)));
        expect_finished(harness.start(0));
        assert_eq!(harness.get_real("r"), 2.0, "{digit}");
    }
    // An infinity or NaN has no integer and converts to all x; Icarus 13
    // prints `xxxxxxxx` for each of these.
    let mut harness = Harness::from_source(
        "module invalid; reg [7:0] q, n, m; real r;
         initial begin r=1.0/0.0; q=r; n=-r; m=r-r; end endmodule",
    );
    expect_finished(harness.start(0));
    for name in ["q", "n", "m"] {
        assert_eq!(harness.get(name), "xxxxxxxx", "{name}");
    }
}

#[test]
fn numeric_conversions_validate_their_value_domains_and_target_widths() {
    use rspice_veriloga::canonical_ir::{CfgValueKind, CfgValueType};
    let harness = Harness::from_source(
        "module shape; real r; reg [7:0] q; initial begin r=3; q=r; end endmodule",
    );
    for real_to_int in [false, true] {
        let mut plan = harness.plan.clone();
        let value = plan.processes[0]
            .function
            .values
            .iter_mut()
            .find(|v| match v.kind {
                CfgValueKind::DigitalRealToInteger { .. } => real_to_int,
                CfgValueKind::DigitalIntegerToReal { .. } => !real_to_int,
                _ => false,
            })
            .unwrap();
        value.value_type = if real_to_int {
            CfgValueType::Real
        } else {
            CfgValueType::FourState { width: 8 }
        };
        let error = format!("{:?}", plan.validate().unwrap_err());
        let expected = if real_to_int {
            "real-to-integer conversion"
        } else {
            "integer-to-real conversion"
        };
        assert!(
            error.contains(expected),
            "the structural check must precede identity validation: {error}"
        );
    }
    let mut plan = harness.plan.clone();
    for value in &mut plan.processes[0].function.values {
        if let CfgValueKind::DigitalRealToInteger { width, .. } = &mut value.kind {
            *width = 9;
        }
    }
    let error = format!("{:?}", plan.validate().unwrap_err());
    assert!(error.contains("real-to-integer conversion"), "{error}");
}

#[test]
fn real_conditionals_skip_inactive_reads_and_preserve_statement_flow() {
    let mut h = Harness::from_source(
        r#"
      module lazy(p); inout p; electrical p;
        reg select; reg [95:0] poison; real result, captured, deferred, after;
        initial begin : scope
          real local;
          local=0.0;
          result=(select ? 5.0 : V(p)) + (select ? 1.0 : $bitstoreal(64'bx))
                 + (select ? 2.0 : poison);
          while (select ? (local < 3.0 ? 1.0 : 0.0) : poison)
            local=select ? local+1.0 : poison;
          deferred <= select ? local : poison;
          captured = #2 (select ? local : poison);
          after = select ? V(p) : poison;
        end
      endmodule
    "#,
    );
    h.set("select", "1");
    let suspended = expect_suspended(h.start(0));
    assert_eq!(h.get_real("result"), 8.0);
    h.set("select", "0");
    h.set("poison", &format!("{:096b}", 9));
    h.flush_nonblocking();
    assert_eq!(h.get_real("deferred"), 3.0);
    expect_finished(h.resume(0, suspended.resume_state()));
    assert_eq!(h.get_real("captured"), 3.0);
    assert_eq!(h.get_real("after"), 9.0);

    // A continuous driver must re-enter the condition's entry, not reuse the
    // selected arm or cached values from the preceding activation.
    let mut driver = Harness::from_source(
        "module mux; reg select; reg [95:0] poison; wreal y; assign y=select ? 2.5 : poison; endmodule",
    );
    driver.set("select", "1");
    let wait = expect_suspended(driver.start(0));
    assert_eq!(
        driver.store.driven_reals.values().next().unwrap().value,
        2.5
    );
    driver.set("select", "0");
    driver.set("poison", &format!("{:096b}", 7));
    expect_suspended(driver.resume(0, wait.resume_state()));
    assert_eq!(
        driver.store.driven_reals.values().next().unwrap().value,
        7.0
    );
}

#[test]
fn real_conditional_parameters_and_execution_use_ieee_1364_zero_for_x_and_z() {
    // IEEE 1364-2005 §5.1.13 specifies zero even for equal numeric
    // real arms. Icarus instead preserves equal arms. Tagged wreal X/Z
    // values have a separate merge rule (see the wreal4state tests).
    for (selector, equal, different) in [
        ("x", 0.0, 0.0),
        ("z", 0.0, 0.0),
        ("1", 2.5, 2.5),
        ("0", 2.5, 1.5),
    ] {
        let mut h = Harness::from_source(&format!(
            "module conditional;
               parameter real SAME=1'b{selector} ? 2.5 : 2.5;
               parameter real DIFF=1'b{selector} ? 2.5 : 1.5;
               reg c; real a,b,s,d,f,g,z,n;
               initial begin
                  a=2.5; b=1.5;
                  s=c ? a : a; d=c ? a : b;
                  f=SAME; g=DIFF;
                  z=c ? n : 0.0;
               end
             endmodule"
        ));
        h.set("c", selector);
        h.set_real("n", -0.0);
        expect_finished(h.run());
        for name in ["s", "f"] {
            assert_eq!(h.get_real(name), equal, "{selector} {name}");
        }
        for name in ["d", "g"] {
            assert_eq!(h.get_real(name), different, "{selector} {name}");
        }
        assert_eq!(
            h.get_real("z").to_bits(),
            if selector == "1" {
                (-0.0f64).to_bits()
            } else {
                0
            }
        );

        let mut driver = Harness::from_source(
            "module netmux; reg c; wreal y; assign y=c ? 2.5 : 2.5; endmodule",
        );
        driver.set("c", selector);
        expect_suspended(driver.start(0));
        assert_eq!(
            driver.store.driven_reals.values().next().unwrap().value,
            equal
        );
    }
}

#[test]
fn real_conditionals_apply_ambiguous_rule_and_report_selected_errors() {
    for condition in ["x", "z"] {
        let mut h = Harness::from_source(
            "module ambiguous; reg c; real different,same; initial begin different=c ? 2.5 : 9.0; same=c ? 2.5 : 2.5; end endmodule",
        );
        h.set("c", condition);
        expect_finished(h.start(0));
        assert_eq!(h.get_real("different"), 0.0);
        assert_eq!(h.get_real("same"), 0.0);
    }
    for (expression, condition) in [
        ("c ? 2.5 : poison", "0"),
        ("c ? poison : 2.5", "1"),
        ("c ? poison : 2.5", "x"),
        ("c ? 2.5 : poison", "z"),
    ] {
        let mut h = Harness::from_source(&format!(
            "module selected; reg c; reg [1199:0] poison; real r; initial r={expression}; endmodule"
        ));
        // Past the finite real range: converting it fails (section 4.8.2
        // makes x and z bits 0, so an unknown poison would convert).
        h.set("poison", &"1".repeat(1200));
        h.set("c", condition);
        assert!(
            matches!(
                start(&h.plan, &h.plan.processes[0], &mut h.store),
                Err(DigitalEvalError::InvalidNumericConversion { .. })
            ),
            "{expression}, {condition}"
        );
    }
}

#[test]
fn computed_event_real_conditionals_observe_only_selected_values() {
    let mut h = Harness::from_source(
        "module events; reg select,q; reg [95:0] data; real a;
         initial begin a=2.5; q=0; @(select ? a : data) q=1; end endmodule",
    );
    h.set("select", "1");
    let transported: CanonicalDigitalPlan =
        serde_json::from_str(&serde_json::to_string(&h.plan).unwrap()).unwrap();
    transported.validate().unwrap();
    h.plan = transported;
    let suspension = expect_suspended(h.start(0));
    let (DigitalWaitRequest::Expressions(mut wait), resume) = suspension.into_parts() else {
        panic!("computed wait")
    };
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    // Changing the unused operand, including X/Z, leaves the event baseline.
    h.set("data", &"z".repeat(96));
    let data = h.signal("data");
    assert!(
        !wait
            .observe(&h.plan, data, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    h.set("data", &format!("{:096b}", 7));
    assert!(
        !wait
            .observe(&h.plan, data, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    h.set("select", "0");
    let select = h.signal("select");
    assert!(
        wait.observe(&h.plan, select, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    h.set_real("a", 8.5);
    let a = h.signal("a");
    assert!(
        !wait
            .observe(&h.plan, a, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    h.set("select", "1");
    assert!(
        wait.observe(&h.plan, select, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    expect_finished(h.resume(0, &resume));
    assert_eq!(h.get("q"), "1");
}

#[test]
fn computed_event_programs_reject_invalid_nested_artifacts() {
    use rspice_veriloga::canonical_ir::{CfgTerminator, CfgValueKind, CfgValueType};
    let h = Harness::from_source(
        "module validation; reg c; reg [7:0] data; real a; initial begin a=2.5; @(c ? a : data); end endmodule",
    );
    for (case, expected) in [
        (0, "absent result"),
        (1, "undeclared signal"),
        (2, "must be pure"),
        (3, "must be acyclic"),
        (4, "every return path"),
        (5, "four-state condition"),
        (6, "must be pure"),
    ] {
        let mut plan = h.plan.clone();
        let node = plan.processes[0]
            .function
            .values
            .iter_mut()
            .find(|v| matches!(v.kind, CfgValueKind::DigitalExpression { .. }))
            .unwrap();
        let nested = node.kind.clone();
        let CfgValueKind::DigitalExpression { function, result } = &mut node.kind else {
            unreachable!()
        };
        match case {
            0 => *result = 999999usize.into(),
            1 => {
                let value = function
                    .values
                    .iter_mut()
                    .find(|v| matches!(v.kind, CfgValueKind::DigitalRealSignalRead { .. }))
                    .unwrap();
                value.kind = CfgValueKind::DigitalRealSignalRead {
                    signal: 999999usize.into(),
                };
            }
            2 => {
                let value = function
                    .values
                    .iter_mut()
                    .find(|v| matches!(v.kind, CfgValueKind::DigitalRealSignalRead { .. }))
                    .unwrap();
                value.kind = nested;
            }
            3 => {
                function.blocks[usize::from(function.entry)].terminator = CfgTerminator::Jump {
                    target: function.entry,
                    args: Vec::new(),
                }
            }
            4 => {
                *result = function
                    .values
                    .iter()
                    .find(|v| matches!(v.kind, CfgValueKind::DigitalIntegerToReal { .. }))
                    .unwrap()
                    .id
            }
            5 => {
                let real = function
                    .values
                    .iter()
                    .find(|v| matches!(v.kind, CfgValueKind::RealConstant(_)))
                    .unwrap()
                    .id;
                let CfgTerminator::Branch { condition, .. } =
                    &mut function.blocks[usize::from(function.entry)].terminator
                else {
                    panic!("branch")
                };
                *condition = real;
            }
            6 => {
                let value = function
                    .values
                    .iter_mut()
                    .find(|v| matches!(v.kind, CfgValueKind::DigitalRealSignalRead { .. }))
                    .unwrap();
                value.value_type = CfgValueType::Effect;
            }
            _ => unreachable!(),
        }
        let error = format!("{:?}", plan.validate().unwrap_err());
        assert!(error.contains(expected), "case {case}: {error}");
    }
}

#[test]
fn four_state_conditionals_skip_inactive_real_reads_and_capture_before_wait() {
    let mut h = Harness::from_source(
        r#"
      module lazy_bits(p); inout p; electrical p;
        reg select; reg [1199:0] poison;
        reg [63:0] q,converted,held,after;
        initial begin
          q=select ? 64'h55 : $realtobits(V(p));
          converted=select ? $realtobits(2.5) : $realtobits(poison);
          held=#1 (select ? 64'd7 : $realtobits(poison));
          after=select ? $realtobits(poison) : $realtobits(V(p));
        end
      endmodule
    "#,
    );
    // Past the finite real range, so converting it would fail.
    h.set("poison", &"1".repeat(1200));
    h.set("select", "1");
    let wait = expect_suspended(h.start(0));
    assert_eq!(h.get("q"), format!("{:064b}", 0x55));
    assert_eq!(h.get("converted"), format!("{:064b}", 2.5f64.to_bits()));
    h.set("select", "0");
    h.set_analog("V(p)", 3.5);
    expect_finished(h.resume(0, wait.resume_state()));
    assert_eq!(h.get("held"), format!("{:064b}", 7));
    assert_eq!(h.get("after"), format!("{:064b}", 3.5f64.to_bits()));
    // The same unavailable input must still fail when selected, and both
    // arms are evaluated when the condition is ambiguous.
    for condition in ["1", "x", "z"] {
        let mut selected = Harness::from_source(
            "module selected(p); inout p; electrical p; reg c; reg [63:0] q; initial q=c ? $realtobits(V(p)) : 64'h55; endmodule",
        );
        selected.set("c", condition);
        assert!(
            matches!(
                start(
                    &selected.plan,
                    &selected.plan.processes[0],
                    &mut selected.store
                ),
                Err(DigitalEvalError::AnalogProbeUnavailable(_))
            ),
            "{condition}"
        );
    }
}

#[test]
fn four_state_conditionals_preserve_wide_signed_merges_and_nested_control_flow() {
    let mut h = Harness::from_source(
        "module widths; reg c; reg signed [3:0] a; reg signed [7:0] b; reg signed [95:0] q;
       initial q=c ? a : (1 ? b : a); endmodule",
    );
    h.set("a", "1000");
    h.set("b", "11111110");
    for (condition, expected) in [
        ("1", format!("{}1000", "1".repeat(92))),
        ("0", format!("{}1110", "1".repeat(92))),
        ("x", format!("{}1xx0", "1".repeat(92))),
        ("z", format!("{}1xx0", "1".repeat(92))),
    ] {
        h.set("c", condition);
        expect_finished(h.start(0));
        assert_eq!(h.get("q"), expected, "{condition}");
    }
}

#[test]
fn digital_flow_probes_sample_named_solver_currents_and_validate_quantity() {
    use rspice_veriloga::canonical_ir::{CfgValueKind, CfgValueType};
    let mut harness = Harness::from_source(
        r#"
module samples(p,n); inout p,n; electrical p,n; branch(p,n) supply;
real amperes, volts, total;
analog V(supply)<+2;
initial begin amperes=I(supply); volts=V(supply); total=I(<p>); #1 amperes=I(<supply>); end
endmodule
"#,
    );
    let missing = start(
        &harness.plan,
        &harness.plan.processes[0],
        &mut harness.store,
    );
    assert!(matches!(
        missing,
        Err(DigitalEvalError::AnalogProbeUnavailable(_))
    ));
    harness.set_analog("I(<supply>)", -0.002);
    harness.set_analog("V(<supply>)", 2.0);
    let wait = expect_suspended(harness.start(0));
    assert_eq!(harness.get_real("amperes"), -0.002);
    assert_eq!(harness.get_real("volts"), 2.0);
    assert_eq!(harness.get_real("total"), -0.002);
    harness.set_analog("I(<supply>)", -0.004);
    assert!(matches!(
        harness.resume(0, wait.resume_state()),
        DigitalProcessOutcome::Finished
    ));
    assert_eq!(harness.get_real("amperes"), -0.004);
    for wrong_type in [false, true] {
        let mut malformed = harness.plan.clone();
        let read = malformed.processes[0]
            .function
            .values
            .iter_mut()
            .find(|v| matches!(v.kind, CfgValueKind::DigitalAnalogFlow { .. }))
            .unwrap();
        if wrong_type {
            read.value_type = CfgValueType::FourState { width: 1 };
        } else if let CfgValueKind::DigitalAnalogFlow { probe } = read.kind {
            read.kind = CfgValueKind::DigitalAnalogPotential { probe };
        }
        assert!(malformed.validate().is_err());
    }
}

#[test]
fn digital_flow_probes_resolve_custom_nature_roles() {
    use rspice_veriloga::canonical_ir::digital::DigitalAnalogQuantity as AccessKind;
    let mut harness = Harness::from_source(
        r#"
nature TestPotential units="V"; access=TestU; abstol=1e-6; endnature
nature TestFlow units="A"; access=TestQ; abstol=1e-12; endnature
discipline custom potential TestPotential; flow TestFlow; enddiscipline
module samples(p,n); inout p,n; custom p,n; branch(p,n) source;
real amperes, volts;
analog TestU(source)<+2;
initial begin amperes=TestQ(source); volts=TestU(p,n); end
endmodule
"#,
    );
    assert_eq!(harness.plan.analog_probes[0].quantity, AccessKind::Flow);
    assert_eq!(
        harness.plan.analog_probes[1].quantity,
        AccessKind::Potential
    );
    harness.set_analog("TestQ(<source>)", -0.003);
    harness.set_analog("TestU(p, n)", 2.0);
    assert!(matches!(harness.start(0), DigitalProcessOutcome::Finished));
    assert_eq!(harness.get_real("amperes"), -0.003);
    assert_eq!(harness.get_real("volts"), 2.0);
}

#[test]
fn digital_flow_probes_join_simultaneous_equations_and_refuse_unsupported_events() {
    use rspice_veriloga::canonical_ir::CfgValueKind;
    let source = r#"
module samples(p,n); inout p,n; electrical p,n; branch(p,n) a,b;
real x,y,total;
analog begin I(a)<+V(p,n)*0.001+ddt(1e-12*V(p,n)); I(b)<+0.002; end
initial begin #1; x=I(a); y=I(b); total=I(<p>); end
endmodule
"#;
    let compiler = VerilogACompiler::default();
    let artifact = compiler.compile_canonical_ir_module(source, None).unwrap();
    assert_eq!(
        artifact
            .hir
            .internal_nodes
            .iter()
            .filter(|n| n.is_state)
            .count(),
        2
    );
    assert!(
        artifact.digital.processes[0]
            .function
            .values
            .iter()
            .all(|v| !matches!(v.kind, CfgValueKind::DigitalAnalogFlow { .. })),
        "current-source reads must use the simultaneous mathematical states"
    );
    for source in [
        "module bad(p,n); inout p,n; electrical p,n; branch(p,n) b; analog V(b)<+1; initial begin : body real b; b=I(b); end endmodule",
        "module bad(p,n); inout p,n; electrical p,n; reg q; analog V(p,n)<+1; initial @(I(p,n)) q=1; endmodule",
        "module bad(p,n); inout p,n; electrical p,n; reg q; analog I(p,n)<+1; initial @(I(p,n)) q=1; endmodule",
    ] {
        assert!(
            compiler.compile_canonical_ir_module(source, None).is_err(),
            "{source}"
        );
    }
}

#[test]
fn analog_integer_packed_reads_keep_sample_barriers_and_unsigned_results() {
    let mut h = Harness::from_source(
        r#"
module packed_samples(p); inout p; electrical p;
 parameter P=8'h80;
 integer count, words[-1:-2], word, bit;
 reg [7:0] prefix; reg [63:0] whole, widened;
 reg sign, rounded, invalid, local_read, parameter_read, array_sign, after, unknown_bit;
 reg unknown_index; reg [3:0] captured, clipped, array_clipped;
 real real_bit;
 analog begin count=-3; words[-2]=-3; words[-1]=5; end
 initial begin
   prefix=prefix+1; bit=31; real_bit=30.5;
   whole=count; widened=count[31:28];
   sign=count[bit]; rounded=count[real_bit]; clipped=count[33:30];
   invalid=count[99]; unknown_bit=count[unknown_index]; parameter_read=P[7];
   begin : shadow
     integer count;
     count=1; local_read=count[0];
   end
   word=-2; captured=words[word][3:0];
   word=-2; array_sign=words[word][31]; array_clipped=words[word][33:30];
   #1; after=words[word][bit];
 end
endmodule
"#,
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    assert_eq!(
        h.plan.analog_probes.len(),
        3,
        "one scalar and one two-word binding group"
    );
    h.set("prefix", "00000000");
    let first = expect_suspended(h.start(0));
    assert_eq!(
        first.wait(),
        &DigitalWaitRequest::AnalogSample(h.probe("count"))
    );
    assert_eq!(h.get("prefix"), "00000001");
    h.set_analog("count", -3.0);
    let array = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(
        array.wait(),
        &DigitalWaitRequest::AnalogSample(h.probe("words[-2]"))
    );
    assert_eq!(h.get("whole"), format!("{:064b}", u64::MAX - 2));
    assert_eq!(
        h.get("widened"),
        format!("{:064b}", 15),
        "packed selections are unsigned"
    );
    for name in ["sign", "rounded", "local_read", "parameter_read"] {
        assert_eq!(h.get(name), "1", "{name}");
    }
    assert_eq!(h.get("clipped"), "xx11");
    assert_eq!(h.get("invalid"), "x");
    assert_eq!(h.get("unknown_bit"), "x");
    // The word selector was already evaluated at the sample barrier.
    h.set("word", &format!("{:032b}", -1i32 as u32));
    h.set_analog("words[-2]", -3.0);
    h.set_analog("words[-1]", 5.0);
    let delayed = expect_suspended(h.resume(0, array.resume_state()));
    assert_eq!(h.get("captured"), "1101");
    assert_eq!(h.get("array_sign"), "1");
    assert_eq!(h.get("array_clipped"), "xx11");
    assert_eq!(h.get("prefix"), "00000001");
    h.set("word", &format!("{:032b}", -1i32 as u32));
    h.set("bit", &format!("{:032b}", 2));
    h.set_analog("words[-1]", 1.0);
    expect_finished(h.resume(0, delayed.resume_state()));
    assert_eq!(
        h.get("after"),
        "0",
        "the next activation reads the current sample"
    );

    for (word, sample) in [(99, 1.0), (-1, 0.5)] {
        h.set("word", &format!("{:032b}", word as u32));
        h.set_analog("words[-1]", sample);
        let error = resume(
            &h.plan,
            &h.plan.processes[0],
            delayed.resume_state(),
            &mut h.store,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            DigitalEvalError::InvalidNumericConversion { .. }
        ));
        assert_eq!(
            h.get("after"),
            "0",
            "a failed read must not publish a result"
        );
    }
}

#[test]
fn analog_integer_packed_reads_validate_types_and_ownership() {
    for (body, diagnostic) in [
        (
            "integer count; reg q; analog count=-1; initial q=count[0:31];",
            "direction",
        ),
        (
            "integer count, bit; reg q; analog count=-1; initial begin bit=0; q=count[bit:0]; end",
            "constant",
        ),
        (
            "integer count; reg q; analog count=-1; initial q=count[2147483647:0];",
            "wider than a vector can be",
        ),
        (
            "real value; reg q; analog value=V(p); initial q=value[0];",
            "no bits",
        ),
        (
            "real value[0:1]; reg q; analog begin value[0]=V(p); value[1]=0; end initial q=value[0][0];",
            "integer",
        ),
        (
            "integer count; analog count=-1; initial count[0]=0;",
            "both",
        ),
        (
            "integer values[-1:0]; analog begin values[-1]=-1; values[0]=0; end initial values[-1][3]=0;",
            "both",
        ),
        (
            "integer values[-1:0]; reg q; analog begin values[-1]=-1; values[0]=0; end initial q=values[0:-1];",
            "slice",
        ),
    ] {
        let source = format!("module invalid(p); inout p; electrical p; {body} endmodule");
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .map(|_| ())
            .expect_err("invalid packed read/write");
        assert!(error.to_string().contains(diagnostic), "{body}: {error}");
    }
}

#[test]
fn analog_variable_reads_retain_real_values_signed_width_and_resampling() {
    let mut harness = Harness::from_source(
        r#"
module variable_reader(p); inout p; electrical p;
real measured, captured; integer count; reg [63:0] wide; reg negative;
analog begin measured=2*V(p); count=-3; I(p)<+V(p)/1000; end
initial begin captured=measured; wide=count; negative=(count<0); #1 captured=measured; end
endmodule
"#,
    );
    let unavailable = expect_suspended(harness.start(0));
    assert_eq!(
        unavailable.wait(),
        &DigitalWaitRequest::AnalogSample(harness.probe("measured"))
    );
    harness.set_analog("measured", 2.25);
    harness.set_analog("count", -3.0);
    let wait = expect_suspended(harness.resume(0, unavailable.resume_state()));
    assert_eq!(harness.get_real("captured"), 2.25);
    assert_eq!(harness.get("wide"), format!("{:064b}", u64::MAX - 2));
    assert_eq!(harness.get("negative"), "1");
    harness.set_analog("measured", 4.5);
    expect_finished(harness.resume(0, wait.resume_state()));
    assert_eq!(harness.get_real("captured"), 4.5);
    harness.set_analog("count", -3.5);
    assert!(matches!(
        start(
            &harness.plan,
            &harness.plan.processes[0],
            &mut harness.store
        ),
        Err(DigitalEvalError::InvalidNumericConversion { .. })
    ));
}

#[test]
fn analog_sample_barriers_preserve_expression_operands_and_prefix_effects() {
    let mut harness = Harness::from_source(
        r#"
module barrier(p); inout p; electrical p;
real a,b,captured,bias; reg choose; reg [7:0] prefix,deferred;
analog begin a=V(p); b=2*V(p); I(p)<+V(p)/1000; end
initial begin : work
  integer local;
  prefix=prefix+1; bias=2; local=7; deferred<=19;
  captured=bias+(choose ? a+b : 9.0)+local;
  #1; captured=captured+a;
end
endmodule
"#,
    );
    harness.set("prefix", "00000000");
    harness.set("choose", "1");
    harness.set_real("bias", 2.0);
    let first = expect_suspended(harness.start(0));
    assert_eq!(
        first.wait(),
        &DigitalWaitRequest::AnalogSample(harness.probe("a"))
    );
    assert!(first.resume_state().analog_instruction().is_some());
    assert_eq!(harness.get("prefix"), "00000001");
    assert_eq!(harness.deferred_count(), 1);

    // Other work at the barrier may change a signal. Already-read operands
    // and the chosen branch still belong to the suspended expression.
    harness.set("prefix", "01100100");
    harness.set("choose", "0");
    harness.set_real("bias", 100.0);
    harness.set_analog("a", 3.0);
    let second = expect_suspended(harness.resume(0, first.resume_state()));
    assert_eq!(
        second.wait(),
        &DigitalWaitRequest::AnalogSample(harness.probe("b"))
    );
    let still_waiting = expect_suspended(harness.resume(0, second.resume_state()));
    assert_eq!(second, still_waiting);
    harness.set_analog("a", 100.0);
    harness.set_analog("b", 4.0);
    let delay = expect_suspended(harness.resume(0, still_waiting.resume_state()));
    assert!(matches!(delay.wait(), DigitalWaitRequest::Delay(_)));
    assert_eq!(harness.get_real("captured"), 16.0);
    assert_eq!(harness.get("prefix"), "01100100");
    assert_eq!(harness.deferred_count(), 1);
    harness.flush_nonblocking();
    assert_eq!(harness.get("deferred"), "00010011");
    harness.set_analog("a", 5.0);
    expect_finished(harness.resume(0, delay.resume_state()));
    assert_eq!(harness.get_real("captured"), 21.0);
}

#[test]
fn analog_sample_barriers_preserve_loop_locals_and_skip_untaken_reads() {
    let mut harness = Harness::from_source(
        r#"
module loops(p); inout p; electrical p;
real sample,total; reg choose;
analog begin sample=V(p); I(p)<+V(p)/1000; end
initial begin : work
  integer i; total=0;
  for (i=0; i<3; i=i+1) begin
    total=total+(choose ? sample : 10.0)+i;
    #0;
  end
end
endmodule
"#,
    );
    harness.set("choose", "0");
    let first_delay = expect_suspended(harness.start(0));
    assert_eq!(first_delay.wait(), &DigitalWaitRequest::Delay(0));
    assert_eq!(harness.get_real("total"), 10.0);
    harness.set("choose", "1");
    let read = expect_suspended(harness.resume(0, first_delay.resume_state()));
    assert_eq!(
        read.wait(),
        &DigitalWaitRequest::AnalogSample(harness.probe("sample"))
    );
    harness.set_analog("sample", 2.0);
    let second_delay = expect_suspended(harness.resume(0, read.resume_state()));
    assert_eq!(harness.get_real("total"), 13.0);
    let probe = usize::from(harness.probe("sample"));
    harness.store.analog[probe] = None;
    let next_read = expect_suspended(harness.resume(0, second_delay.resume_state()));
    harness.set_analog("sample", 4.0);
    let final_delay = expect_suspended(harness.resume(0, next_read.resume_state()));
    assert_eq!(harness.get_real("total"), 19.0);
    expect_finished(harness.resume(0, final_delay.resume_state()));
}

#[test]
fn module_integer_ownership_executes_signed_state_nba_and_partial_writes() {
    let mut harness = Harness::from_source(
        r#"
module counter;
integer state; reg signed [63:0] wide; reg msb,was_unknown;
initial begin
  was_unknown=(state===32'bx);
  state=32'sh7fffffff;
  state<=state+1;
  #1;
  wide=state; msb=state[31]; state[7:0]=8'hff;
  #1;
end
endmodule
"#,
    );
    let state = expect_suspended(harness.start(0)).resume_state().clone();
    assert_eq!(harness.get("was_unknown"), "1");
    assert_eq!(harness.get("state"), format!("{:032b}", i32::MAX));
    harness.flush_nonblocking();
    assert_eq!(harness.get("state"), format!("{:032b}", 0x80000000_u32));
    expect_suspended(harness.resume(0, &state));
    assert_eq!(
        harness.get("wide"),
        format!("{:064b}", (i32::MIN as i64) as u64)
    );
    assert_eq!(harness.get("msb"), "1");
    assert_eq!(harness.get("state"), format!("{:032b}", 0x800000ff_u32));
}

/// IEEE 1364-2005 5.1.5, 5.5.1 and table 5-22: independent exponent typing.
#[test]
fn integer_power_preserves_context_sign_wide_bits_and_unknowns() {
    use rspice_veriloga::canonical_ir::cfg::{CfgValueKind, CfgValueType};
    let mut h = Harness::from_source(
        r#"
module powers;
 reg [3:0] base;
 reg [5:0] exponent;
 reg signed [3:0] negative;
 reg signed [2:0] reciprocal;
 reg [15:0] contextual, isolated, chained, grouped;
 reg [7:0] negative_odd, negative_even, unsigned_reciprocal, minus_one_odd,
   minus_one_even, zero_zero, zero_negative, positive_reciprocal, negative_reciprocal,
   exponent_wrap, unknown_base, unknown_exponent, high_impedance, unary_power, narrow_huge;
 reg [159:0] wide_base, wide_result, huge, huge_odd, huge_even;
 reg signed [159:0] wide_minus_one, wide_negative_exponent, wide_negative_result;
 reg signed [63:0] signed_boundary;
 reg [63:0] unsigned_boundary;
 reg [7:0] selected, data;
 reg signed_result;
 real fractional, integral_to_real, real_chain, real_group;
 initial begin
   base=15; exponent=10;
   contextual=base**exponent; isolated={base**exponent};
   negative=-2; exponent=3; reciprocal=-1;
   negative_odd=negative**exponent; negative_even=negative**2;
   signed_result=(negative**exponent < 0);
   unsigned_reciprocal=4'd2**reciprocal;
   minus_one_odd=(-4'sd1)**(-3'sd3);
   minus_one_even=(-4'sd1)**(-3'sd2);
   zero_zero=4'd0**0; zero_negative=4'd0**reciprocal;
   positive_reciprocal=4'd1**reciprocal;
   negative_reciprocal=negative**reciprocal;
   exponent_wrap=4'd3**(2'b11+2'b01);
   unknown_base=4'bx001**0; unknown_exponent=1**4'b00x0;
   high_impedance=4'b000z**2;
   chained=2**3**2; grouped=2**(3**2); unary_power=-2**2;
   wide_base=160'h10000000000000001; wide_result=wide_base**2;
   huge=160'h8000000000000000000000000000000000000001;
   huge_odd=160'd3**huge; huge_even=160'd2**huge; narrow_huge=8'd2**huge;
   wide_minus_one=-1; wide_negative_exponent=huge;
   wide_negative_result=wide_minus_one**wide_negative_exponent;
   signed_boundary=64'sh8000000000000000**3;
   unsigned_boundary=64'hffffffffffffffff**3;
   data=8'ha5; selected=data[2**3-1:2**2];
   fractional=2**(-1.0); integral_to_real=2**(-1);
   real_chain=4.0**0.5**2; real_group=4.0**(0.5**2);
 end
endmodule
"#,
    );
    h.plan = serde_json::from_str(&serde_json::to_string(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let power = h.plan.processes[0]
        .function
        .values
        .iter()
        .position(|value| matches!(value.kind, CfgValueKind::DigitalPower { .. }))
        .unwrap();
    for bad_type in [
        CfgValueType::Real,
        CfgValueType::FourState { width: 0 },
        CfgValueType::FourState { width: 1 },
    ] {
        let mut invalid = h.plan.clone();
        invalid.processes[0].function.values[power].value_type = bad_type;
        let errors = invalid.validate().unwrap_err();
        assert!(
            format!("{errors:?}").contains("digital power"),
            "{errors:?}"
        );
    }
    expect_finished(h.start(0));
    for (name, value, width) in [
        ("contextual", 0xac61_u64, 16),
        ("isolated", 1, 16),
        ("chained", 64, 16),
        ("grouped", 512, 16),
        ("negative_odd", 248, 8),
        ("negative_even", 4, 8),
        ("unsigned_reciprocal", 0, 8),
        ("minus_one_odd", 255, 8),
        ("minus_one_even", 1, 8),
        ("zero_zero", 1, 8),
        ("positive_reciprocal", 1, 8),
        ("negative_reciprocal", 0, 8),
        ("narrow_huge", 0, 8),
        ("exponent_wrap", 1, 8),
        ("unary_power", 4, 8),
        ("selected", 10, 8),
        ("signed_boundary", 0, 64),
        ("unsigned_boundary", u64::MAX, 64),
    ] {
        assert_eq!(h.get(name), format!("{value:0width$b}"), "{name}");
    }
    for name in [
        "zero_negative",
        "unknown_base",
        "unknown_exponent",
        "high_impedance",
    ] {
        assert_eq!(h.get(name), "xxxxxxxx", "{name}");
    }
    assert_eq!(h.get("signed_result"), "1");
    // (2^64+1)^2 = 2^128 + 2^65 + 1, beyond floating-point/u128 precision.
    let mut expected = FourStateValue::from_u64(160, 1);
    expected.set_bit(128, FourStateBit::One);
    expected.set_bit(65, FourStateBit::One);
    assert_eq!(h.get("wide_result"), expected.spelling());
    // 3^(2^159+1) mod 2^160 = 3; 2^(2^159+1) mod 2^160 = 0.
    assert_eq!(h.get("huge_odd"), format!("{}11", "0".repeat(158)));
    assert_eq!(h.get("huge_even"), "0".repeat(160));
    assert_eq!(h.get("wide_negative_result"), "1".repeat(160));
    assert_eq!(h.get_real("fractional"), 0.5);
    assert_eq!(h.get_real("integral_to_real"), 0.0);
    assert_eq!(h.get_real("real_chain"), 4.0);
    assert!((h.get_real("real_group") - 2.0_f64.sqrt()).abs() < 1e-14);
}

#[test]
fn integer_power_captures_deferred_values_and_tracks_driver_inputs() {
    let mut h = Harness::from_source(
        r#"
module power_timing;
 reg [7:0] base, exponent, captured, resumed, recomputed;
 wire [7:0] driven;
 initial begin
   base=3; exponent=3;
   captured<=base**exponent;
   resumed=#1 base**2;
   #1; recomputed=base**exponent;
 end
 assign driven=base**exponent;
endmodule
"#,
    );
    let state = expect_suspended(h.start(0)).into_parts().1;
    let driver_state = expect_suspended(h.start(1)).into_parts().1;
    h.resolve_drivers();
    assert_eq!(h.get("driven"), "00011011");
    h.set("base", "00000101");
    h.set("exponent", "00000010");
    h.flush_nonblocking();
    assert_eq!(h.get("captured"), "00011011");
    let state = expect_suspended(h.resume(0, &state)).into_parts().1;
    assert_eq!(h.get("resumed"), "00001001");
    expect_suspended(h.resume(1, &driver_state));
    h.resolve_drivers();
    assert_eq!(h.get("driven"), "00011001");
    expect_finished(h.resume(0, &state));
    assert_eq!(h.get("recomputed"), "00011001");
}

#[test]
fn local_arrays_preserve_typed_elements_deferred_targets_and_events() {
    let mut h = Harness::from_source(
        r#"
module local_arrays;
 parameter integer HI=5, LO=4;
 integer slot;
 reg [7:0] captured, observed, altered_unknown, shadow_value, invalid, finished, implicit_value;
 reg [31:0] signed_value, rounded_value;
 reg ascending_bit, defaults_ok;
 real real_result;
 initial begin : work
   integer ints[3:2]='{-1,2.5};
   reg signed [7:0] memory[HI:LO]='{-2,8'bx001z010};
   reg [0:7] ascending[-1:0]='{8'h80,0};
   real gains[-2:-1]='{0.5,-2.0};
   integer default_int[0:0];
   real default_real[0:0];
   signed_value=ints[3]; rounded_value=ints[2];
   defaults_ok=(default_int[0]===32'bx) && (default_real[0]==0.0);
   ascending_bit=ascending[-1][0];
   slot=HI; memory[slot][3:0]<=4'h3; slot=LO;
   memory[5][7:4]=4'ha; memory[4][7:4]=4'h4;
   memory[99]=0; memory[1'bx]=0; invalid=memory[99];
   altered_unknown=memory[4];
   gains[-1]<=gains[-2]+1.25;
   begin : nested
     integer memory[0:1]='{11,12};
     shadow_value=memory[1];
   end
   captured=#1 memory[5];
   observed=memory[5]; real_result=gains[-1];
   memory[4]<=#1 8'h66;
   @(memory[4]); finished=memory[4];
   @* implicit_value=memory[slot]+ints[2];
 end
endmodule
"#,
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let array = h.plan.arrays[0].storage;
    let first = usize::from(array.base);
    for corrupt in 0..4 {
        let mut invalid = h.plan.clone();
        match corrupt {
            0 => {
                invalid.arrays.remove(0);
            }
            1 => invalid.signals[first].local.as_mut().unwrap().element = Some(99),
            2 => {
                invalid.signals[first + 1]
                    .local
                    .as_mut()
                    .unwrap()
                    .declaration = 999_usize.into()
            }
            _ => invalid.signals[first].local.as_mut().unwrap().element = None,
        }
        assert!(
            invalid.validate().is_err(),
            "malformed local array {corrupt}"
        );
    }
    let first_wait = expect_suspended(h.start(0));
    assert_eq!(h.get("signed_value"), "1".repeat(32));
    assert_eq!(h.get("rounded_value"), format!("{:032b}", 3));
    assert_eq!(h.get("defaults_ok"), "1");
    assert_eq!(h.get("ascending_bit"), "1");
    assert_eq!(h.get("altered_unknown"), "0100z010");
    assert_eq!(h.get("invalid"), "xxxxxxxx");
    assert_eq!(h.get("shadow_value"), "00001100");
    h.flush_nonblocking();
    let second = expect_suspended(h.resume(0, first_wait.resume_state()));
    assert_eq!(
        h.get("captured"),
        "10101110",
        "blocking RHS precedes the NBA"
    );
    assert_eq!(
        h.get("observed"),
        "10100011",
        "captured word selector and live packed merge"
    );
    assert_eq!(h.get_real("real_result"), 1.75);
    let (DigitalWaitRequest::Expressions(mut event), state) = second.into_parts() else {
        panic!("local array element event");
    };
    let updates = std::mem::take(&mut h.store.deferred);
    assert_eq!(updates.len(), 1);
    let element = h
        .plan
        .signals
        .iter()
        .find(|signal| {
            signal
                .local
                .as_ref()
                .is_some_and(|local| local.name == "memory" && local.element == Some(4))
        })
        .unwrap()
        .id;
    apply_deferred(&h.plan, &mut h.store, &updates[0]).unwrap();
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    assert!(
        event
            .observe(&h.plan, element, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    let third = expect_suspended(h.resume(0, &state));
    assert_eq!(h.get("finished"), "01100110");
    let DigitalWaitRequest::Event(terms) = third.wait() else {
        panic!("implicit local array dependencies");
    };
    assert_eq!(
        terms.len(),
        5,
        "two memory cells, two integer cells and slot"
    );
    assert!(terms.iter().any(|term| term.signal == element));
    expect_finished(h.resume(0, third.resume_state()));
    assert_eq!(h.get("implicit_value"), "01101001");
}

#[test]
fn local_arrays_remain_static_and_independent_in_linked_instances() {
    let mut h = Harness::from_module(
        r#"
module counters(output reg [31:0] q, output real r);
 parameter integer FIRST=-2, LAST=-1;
 always begin : work
   integer counts[FIRST:LAST]='{1,100};
   real samples[1:0]='{0.5,0.0};
   #1;
   counts[FIRST]=counts[FIRST]+1;
   samples[1]=samples[1]+0.25;
   q=counts[FIRST]; r=samples[1];
 end
endmodule
module top; counters a(); counters b(); endmodule
"#,
        Some("top"),
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let mut states: Vec<_> = (0..2)
        .map(|process| expect_suspended(h.start(process)).resume_state().clone())
        .collect();
    for (process, name, expected, real) in [
        (0, "a", 2, 0.75),
        (0, "a", 3, 1.0),
        (1, "b", 2, 0.75),
        (0, "a", 4, 1.25),
    ] {
        states[process] = expect_suspended(h.resume(process, &states[process]))
            .resume_state()
            .clone();
        assert_eq!(h.get(&format!("{name}.q")), format!("{expected:032b}"));
        assert_eq!(h.get_real(&format!("{name}.r")), real);
    }
    assert_eq!(h.get("b.q"), format!("{:032b}", 2));
}

#[test]
fn integer_output_ports_preserve_types_initializers_and_hierarchy_conversion() {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let source = r#"
module ansi(output integer a=START, b=-3, unused,
            output reg [7:0] tag=8'h9a, input wire clk);
 parameter START=-2;
 always @(posedge clk) begin a<=-4; b<=8'bz; end
endmodule
module legacy(a,b); output integer a=-2,b=-3;
 initial #1 a=-5;
endmodule
module split_decl(a); output a; integer a=-2;
 initial #1 a=-6;
endmodule
module top(input wire clk);
 parameter START=99;
 wire [39:0] wide; wire [3:0] small; wire [0:47] sliced;
 wire [31:0] legacy_a,legacy_b,split_a;
 ansi u(.a(wide),.b(small),.unused(),.tag(),.clk(clk));
 ansi v(.a(sliced[4:43]),.b(),.unused(),.tag(),.clk(clk));
 legacy w(legacy_a,legacy_b); split_decl x(split_a);
endmodule
"#;
    let mut design = Design::new(source, "top");
    for name in ["u.a", "u.b", "u.unused", "v.a", "w.a", "w.b", "x.a"] {
        let signal = design.plan.signal(design.signal(name)).unwrap();
        assert_eq!(signal.width, 32, "{name}");
        assert_eq!(signal.bounds, Some((31, 0)), "{name}");
        assert!(
            signal.integer && signal.signed && signal.procedurally_assignable,
            "{name}"
        );
    }
    for signal in &design.plan.signals {
        if let Some(DigitalInitialValue::FourState(value)) = &signal.initial_value {
            design.store.values[usize::from(signal.id)] = value.clone();
        }
    }
    assert_eq!(design.get("u.a"), format!("{:032b}", -2i32 as u32));
    assert_eq!(design.get("u.tag"), "10011010");
    assert_eq!(design.get("u.unused"), "x".repeat(32));
    design.set("clk", "0");
    design.start_all();
    design.settle();
    assert_eq!(design.get("wide"), format!("{}10", "1".repeat(38)));
    assert_eq!(design.get("small"), "1101");
    assert_eq!(
        design.get("sliced"),
        format!("zzzz{}10zzzz", "1".repeat(38))
    );
    assert_eq!(design.get("legacy_a"), format!("{:032b}", -2i32 as u32));
    assert_eq!(design.get("legacy_b"), format!("{:032b}", -3i32 as u32));
    assert_eq!(design.get("split_a"), format!("{:032b}", -2i32 as u32));
    design.transition("clk", "1");
    assert_eq!(design.get("wide"), format!("{}00", "1".repeat(38)));
    assert_eq!(design.get("small"), "zzzz");
    assert_eq!(
        design.get("sliced"),
        format!("zzzz{}00zzzz", "1".repeat(38))
    );
    assert_eq!(
        design.get("w.a"),
        format!("{:032b}", -2i32 as u32),
        "instances remain independent"
    );
    let encoded = serde_json::to_string(&design.plan).unwrap();
    let decoded: CanonicalDigitalPlan = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, design.plan);
    decoded.validate().unwrap();

    // A constant or unwritten integer port is still a signed variable, even
    // when the entire module contains no digital process.
    for source in [
        "module constant(output integer q=-7, empty); endmodule",
        "module constant(q,empty); output integer q=-7,empty; endmodule",
        "module constant(q,empty); output q,empty; integer q=-7,empty; endmodule",
    ] {
        let h = Harness::from_source(source);
        let q = h.plan.signal(h.signal("q")).unwrap();
        assert!(q.integer && q.signed && q.procedurally_assignable);
        assert_eq!(
            q.initial_value,
            Some(DigitalInitialValue::FourState(
                FourStateValue::from_integer(32, -7)
            ))
        );
        assert_eq!(h.get("empty"), "x".repeat(32));
    }
}

#[test]
fn integer_output_ports_reject_invalid_declarations_and_keep_ownership_diagnostics() {
    for source in [
        "module invalid(input integer q); endmodule",
        "module invalid(inout integer q); endmodule",
        "module invalid(output integer signed q); endmodule",
        "module invalid(output integer [31:0] q); endmodule",
        "module invalid(output integer electrical q); endmodule",
        "module invalid(output integer q[0:1]); endmodule",
        "module invalid(output integer q); integer q; endmodule",
        "module invalid(output wire q=1); endmodule",
        "module invalid(input reg q=1); endmodule",
        "module invalid(output integer q=other); integer other; initial other=1; endmodule",
        "module invalid(output integer q=$time); endmodule",
        "module invalid(q); input q; integer q; initial q=1; endmodule",
        "module invalid(q); inout q; integer q; endmodule",
        "module invalid(q); integer q; initial q=1; endmodule",
        "module invalid(q); output [7:0] q; integer q; initial q=1; endmodule",
        "module invalid(q); output q; integer q[0:1]; initial q[0]=1; endmodule",
    ] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir(source)
            .expect_err(source)
            .to_string();
        assert!(!error.contains("Internal error"), "{source}: {error}");
    }
    // Written by the analog body alone, the port is driven by it.
    let owned = VerilogACompiler::default()
        .compile_canonical_ir("module owned(output integer q); analog q=1; endmodule")
        .unwrap();
    let [driver] = owned.hir.analog_drivers.as_slice() else {
        panic!("one analog driver: {:?}", owned.hir.analog_drivers);
    };
    assert_eq!(driver.signal, "q");
    assert_eq!(owned.hir.variables[usize::from(driver.variable)].name, "q");
    for (body, expected) in [
        (
            "analog q=1; initial q=2;",
            "written by both the analog body and a discrete process",
        ),
        ("electrical q; initial q=2;", "Integer port"),
    ] {
        let source = format!("module invalid(output integer q); {body} endmodule");
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{source}: {error}");
    }
    // IEEE 1364-2005 A.2.1.2 and section 12.3.3: `time` is the other
    // output-variable type, with the same form: output only, and no
    // discipline, sign or range.
    for source in [
        "module invalid(input time q); endmodule",
        "module invalid(inout time q); endmodule",
        "module invalid(output time signed q); endmodule",
        "module invalid(output time [63:0] q); endmodule",
        "module invalid(output time electrical q); endmodule",
        "module invalid(output time q); time q; endmodule",
        "module invalid(q); output time q; time q; endmodule",
    ] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir(source)
            .expect_err(source)
            .to_string();
        assert!(!error.contains("Internal error"), "{source}: {error}");
        assert!(!error.contains("not yet supported"), "{source}: {error}");
    }
    // A signed integer read in analog code must retain integer identity,
    // rather than hit the 31-bit packed-vector read restriction.
    let artifact = VerilogACompiler::default().compile_canonical_ir(
        "module mixed(p,q); inout p; electrical p; output integer q=-2; initial #1 q=-4; analog I(p)<+(V(p)-q)/1000; endmodule"
    ).unwrap();
    let q = artifact
        .digital
        .signals
        .iter()
        .find(|signal| signal.name == "q")
        .unwrap();
    assert!(q.integer && q.signed);
    artifact.digital.validate().unwrap();
}

#[test]
fn digital_child_overrides_rebuild_shapes_constants_and_generated_instances() {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let source = r#"
module leaf(output reg [WIDTH-1:0] word=VALUE, output integer count=0,
            output real level=STEP, input wire clk);
 parameter integer WIDTH=4 from [1:32]; parameter integer VALUE=0;
 parameter real STEP=1.0;
 parameter integer OFFSET=WIDTH+1 from [WIDTH:WIDTH+2];
 localparam integer LIMIT=OFFSET+1;
 aliasparam SIZE=WIDTH;
 reg [WIDTH-1:0] memory[1:WIDTH];
 wire [WIDTH-1:0] mirror; integer branch;
 assign mirror=word;
 genvar i;
 generate
   for(i=0;i<WIDTH;i=i+1) begin : bits
     initial memory[i+1]=VALUE+i;
   end
   if(WIDTH>7) begin : wide
     initial branch=WIDTH;
   end else begin : narrow
     initial branch=-WIDTH;
   end
 endgenerate
 always @(posedge clk) begin word<=word+1; count<=LIMIT; level<=STEP+0.5; end
endmodule
module wrapper(output wire [WIDTH-1:0] q,input wire clk);
 parameter integer WIDTH=4,VALUE=0;
 leaf #(.WIDTH(WIDTH),.VALUE(VALUE+1),.STEP(1.25)) child(.word(q),.count(),.level(),.clk(clk));
endmodule
module wide(output reg [159:0] q=DATA);
 parameter DATA=0;
endmodule
module top(input wire clk);
 parameter integer WIDTH=12;
 wire [11:0] a_word,a2_word; wire [4:0] b_word; wire [6:0] c_word;
 leaf #(.SIZE(WIDTH),.VALUE(8'd255+8'd1),.STEP(3.25)) a(.word(a_word),.count(),.level(),.clk(clk));
 leaf #(.WIDTH(WIDTH),.VALUE(256),.STEP(3.25)) a2(.word(a2_word),.count(),.level(),.clk(clk));
 leaf #(5,-2,2.5) b(.word(b_word),.count(),.level(),.clk(clk));
 wrapper #(.WIDTH(7),.VALUE(9)) c(c_word,clk);
 wide #(.DATA(160'hfedcba98765432100123456789abcdef0123456789)) w();
 genvar j;
 generate for(j=-1;j<1;j=j+1) begin : copies
   wide #(.DATA(j)) row();
 end endgenerate
endmodule
"#;
    let mut design = Design::new(source, "top");
    for signal in &design.plan.signals {
        match &signal.initial_value {
            Some(DigitalInitialValue::FourState(value)) => {
                design.store.values[usize::from(signal.id)] = value.clone()
            }
            Some(DigitalInitialValue::Real(value)) => {
                design.store.reals[usize::from(signal.id)] = *value
            }
            None => {}
        }
    }
    for (name, width) in [
        ("a.word", 12),
        ("a2.word", 12),
        ("b.word", 5),
        ("c.child.word", 7),
    ] {
        assert_eq!(
            design.plan.signal(design.signal(name)).unwrap().width,
            width,
            "{name}"
        );
    }
    assert_eq!(
        design.get("a.word"),
        "000100000000",
        "integer assignment context must preserve carry"
    );
    assert_eq!(design.get("b.word"), "11110");
    assert_eq!(design.get("c.child.word"), "0001010");
    let expected_wide =
        rspice_veriloga::four_state::decode("160'hfedcba98765432100123456789abcdef0123456789")
            .unwrap();
    assert_eq!(
        design.get("w.q"),
        FourStateValue::from_literal(&expected_wide).spelling()
    );
    design.set("clk", "0");
    design.start_all();
    design.settle();
    assert_eq!(design.get("a.memory[12]"), "000100001011");
    assert_eq!(design.get("b.memory[5]"), "00010");
    assert_eq!(design.get("c.child.memory[7]"), "0010000");
    assert_eq!(design.get("copies[-1].row.q"), "1".repeat(160));
    assert_eq!(design.get("copies[0].row.q"), "0".repeat(160));
    assert_eq!(design.get("a.branch"), format!("{:032b}", 12));
    assert_eq!(design.get("b.branch"), format!("{:032b}", -5i32 as u32));
    for (prefix, width) in [("a", 12), ("a2", 12), ("b", 5), ("c.child", 7)] {
        assert_eq!(
            design.get(&format!("{prefix}.mirror")),
            design.get(&format!("{prefix}.word"))
        );
        assert!(
            design
                .plan
                .signals
                .iter()
                .any(|signal| signal.name == format!("{prefix}.memory[{width}]"))
        );
        assert!(
            !design
                .plan
                .signals
                .iter()
                .any(|signal| signal.name == format!("{prefix}.memory[{}]", width + 1))
        );
    }
    assert_eq!(design.get_real("a.level"), 3.25);
    design.transition("clk", "1");
    assert_eq!(design.get("a_word"), "000100000001");
    assert_eq!(design.get("a2_word"), "000100000001");
    assert_eq!(design.get("b_word"), "11111");
    assert_eq!(design.get("c_word"), "0001011");
    for (name, value) in [
        ("a.count", 14),
        ("a2.count", 14),
        ("b.count", 7),
        ("c.child.count", 9),
    ] {
        assert_eq!(design.get(name), format!("{value:032b}"), "{name}");
    }
    assert_eq!(design.get_real("a.level"), 3.75);
    assert_eq!(design.get_real("b.level"), 3.0);
    assert_eq!(design.get_real("c.child.level"), 1.75);
    let encoded = serde_json::to_string(&design.plan).unwrap();
    let decoded: CanonicalDigitalPlan = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, design.plan);
    decoded.validate().unwrap();
}

#[test]
fn digital_child_overrides_reject_invalid_binding_and_runtime_values() {
    for parameters in [
        ".MISSING(3)",
        ".WIDTH(3),.SIZE(4)",
        "3,4,5",
        ".WIDTH(runtime)",
        ".WIDTH($time)",
        ".WIDTH(4),3",
        ".WIDTH(33)",
        ".WIDTH(32)",
        ".WIDTH(8),.VALUE(9)",
    ] {
        let source = format!(
            r#"
module leaf(output reg [WIDTH-1:0] q);
 parameter integer WIDTH=4 from [1:32] exclude 32; parameter integer VALUE=0 from [0:WIDTH]; aliasparam SIZE=WIDTH;
 initial q=VALUE;
endmodule
module top; integer runtime; initial runtime=3;
 leaf #({parameters}) child();
endmodule
"#
        );
        let error = VerilogACompiler::default()
            .compile_canonical_ir_module(&source, Some("top"))
            .expect_err(&source)
            .to_string();
        assert!(!error.contains("Internal error"), "{error}");
    }
    // The generate evaluator must use typed four-state arithmetic rather than
    // a second i64/f64 evaluator with different overflow and shift behavior.
    let mut design = Design::new(
        r#"
module leaf(output integer q);
 parameter N=8'd255+8'd1;
 generate if(N==0) begin : wrapped initial q=1; end
 else begin : wrong initial q=2; end endgenerate
endmodule
module top; parameter K=8'd255+8'd2; leaf a(); leaf #(.N(K)) b(); endmodule
"#,
        "top",
    );
    design.start_all();
    assert_eq!(design.get("a.q"), format!("{:032b}", 1));
    assert_eq!(design.get("b.q"), format!("{:032b}", 2));
}

#[test]
fn recursive_digital_generate_specializations_execute_independently() {
    let source = r#"
module tree(output wire [31:0] q, input wire clk);
 parameter integer DEPTH=3, BASE=2;
 wire [31:0] left_value,right_value;
 reg [31:0] value;
 initial value=BASE;
 always @(posedge clk) value<=value+1;
 generate if(DEPTH>0) begin : children
   tree #(.DEPTH(DEPTH-1),.BASE(2*BASE)) left(left_value,clk);
   tree #(.DEPTH(DEPTH-1),.BASE(2*BASE+1)) right(right_value,clk);
   assign q=left_value+right_value;
 end else begin : leaf
   assign q=value;
 end endgenerate
endmodule
module top(input wire a_clk,b_clk);
 wire [31:0] a_value,b_value;
 tree a(a_value,a_clk);
 tree #(.DEPTH(3),.BASE(2)) b(b_value,b_clk);
endmodule
"#;
    let mut design = Design::new(source, "top");
    design.set("a_clk", "0");
    design.set("b_clk", "0");
    design.start_all();
    design.settle();
    assert_eq!(design.get("a_value"), format!("{:032b}", 156));
    assert_eq!(design.get("b_value"), format!("{:032b}", 156));
    let left_leaf = "children.left.children.left.children.left.value";
    assert_eq!(
        design.get(&format!("a.{left_leaf}")),
        format!("{:032b}", 16)
    );
    assert_eq!(
        design.get(&format!("b.{left_leaf}")),
        format!("{:032b}", 16)
    );
    design.transition("a_clk", "1");
    assert_eq!(design.get("a_value"), format!("{:032b}", 164));
    assert_eq!(design.get("b_value"), format!("{:032b}", 156));
    assert_eq!(
        design.get(&format!("a.{left_leaf}")),
        format!("{:032b}", 17)
    );
    assert_eq!(
        design.get(&format!("b.{left_leaf}")),
        format!("{:032b}", 16)
    );
    design.transition("b_clk", "1");
    assert_eq!(design.get("b_value"), format!("{:032b}", 164));
    let encoded = serde_json::to_string(&design.plan).unwrap();
    let decoded: CanonicalDigitalPlan = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, design.plan);
    decoded.validate().unwrap();

    // The selected root participates in recursion too. An empty override key
    // must describe its own default structure, not every instance of its module.
    let mut root = Design::new(source, "tree");
    root.set("clk", "0");
    root.start_all();
    root.settle();
    assert_eq!(root.get("q"), format!("{:032b}", 156));
    root.transition("clk", "1");
    assert_eq!(root.get("q"), format!("{:032b}", 164));

    // Indirect recursion with changing parameters must terminate just as direct
    // recursion does; independent siblings can reuse the same templates.
    let mut mutual = Design::new(
        r#"
module first(output wire q,input wire clk);
 parameter integer N=0;
 generate if(N>0) begin : descend
   second #(.N(N-1)) next(q,clk);
 end else begin : leaf assign q=clk; end endgenerate
endmodule
module second(output wire q,input wire clk);
 parameter integer N=0;
 generate if(N>0) begin : descend
   first #(.N(N-1)) next(q,clk);
 end else begin : leaf assign q=clk; end endgenerate
endmodule
module top(input wire clk);
 wire a,b; first #(.N(4)) x(a,clk); second #(.N(5)) y(b,clk);
endmodule
"#,
        "top",
    );
    mutual.set("clk", "0");
    mutual.start_all();
    mutual.settle();
    assert_eq!(mutual.get("a"), "0");
    assert_eq!(mutual.get("b"), "0");
    mutual.transition("clk", "1");
    assert_eq!(mutual.get("a"), "1");
    assert_eq!(mutual.get("b"), "1");
}

#[test]
fn recursive_digital_generate_rejects_cycles_and_bounds_expansion() {
    for source in [
        // Same value through a different binding spelling must not evade the
        // cycle guard: aliases bind to the same parameter index.
        r#"module loop;
            parameter integer N=1; aliasparam COUNT=N;
            reg q; initial q=N;
            loop #(.COUNT(N)) again();
           endmodule"#,
        // Repeating a specialization after several different values is a cycle.
        r#"module loop;
            parameter integer N=0;
            reg q; initial q=N;
            loop #(.N(1-N)) again();
           endmodule"#,
        r#"module loop;
            parameter integer N=1; reg q; initial q=N;
            other #(.N(N)) next();
           endmodule
           module other;
            parameter integer N=1; reg q; initial q=N;
            loop #(.N(N)) next();
           endmodule"#,
    ] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir_module(source, Some("loop"))
            .expect_err("a repeated specialization cannot terminate")
            .to_string();
        assert!(error.contains("Circular dependency"), "{error}");
        assert!(error.contains("specialization repeats ancestor"), "{error}");
        assert!(error.contains("instance"), "{error}");
    }
    // Distinct values do not prove termination. Also refuse a finite hierarchy
    // over the resource bound explicitly, without calling it a circular design.
    for stop in ["1", "N<258"] {
        let source = format!(
            r#"
module loop;
 parameter integer N=0; reg q; initial q=N;
 generate if({stop}) begin : level
   loop #(.N(N+1)) next();
 end endgenerate
endmodule
"#
        );
        let error = VerilogACompiler::default()
            .compile_canonical_ir_module(&source, Some("loop"))
            .expect_err("resource bounds must stop excessive expansion")
            .to_string();
        assert!(error.contains("depth limit of 256"), "{error}");
        assert!(!error.contains("Circular dependency"), "{error}");
        assert!(!error.contains("Internal error"), "{error}");
    }
}

#[test]
fn mixed_parameter_defaults_share_typed_constant_semantics() {
    let source = r#"
module typed_defaults(p);
 inout p; electrical p;
 parameter K=8'd255+8'd2;
 parameter real R=8'd255+8'd1;
 parameter integer CARRY=8'd255+8'd1;
 parameter SHIFT=8'd1<<8;
 parameter integer SHIFT_CARRY=8'd1<<8;
 parameter SIGNED=8'sh80+8'sd0;
 parameter WIDE=64'h1_0000_0000+64'd1;
 parameter real NEGATED=-(-2147483648);
 parameter COMPARE=(9007199254740992+1)>9007199254740992;
 parameter real DEP=CARRY+K;
 localparam LOCAL=8'd255+8'd2;
 reg [63:0] k_value,r_value,carry_value,shift_value,shift_carry_value,signed_value,wide_value,local_value,negated_value,compare_value;
 real dependent;
 initial begin
   k_value=K; r_value=R; carry_value=CARRY; shift_value=SHIFT;
   shift_carry_value=SHIFT_CARRY; signed_value=SIGNED; wide_value=WIDE;
   local_value=LOCAL; dependent=DEP; negated_value=NEGATED; compare_value=COMPARE;
 end
 analog I(p)<+(K+R+CARRY+LOCAL)*V(p);
endmodule
"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap();
    let mut h = Harness::from_source(source);
    expect_finished(h.start(0));
    for (name, signal, expected) in [
        ("K", "k_value", 1_i64),
        ("R", "r_value", 0),
        ("CARRY", "carry_value", 256),
        ("SHIFT", "shift_value", 0),
        ("SHIFT_CARRY", "shift_carry_value", 256),
        ("SIGNED", "signed_value", -128),
        ("WIDE", "wide_value", 4_294_967_297),
        ("NEGATED", "negated_value", 2_147_483_648),
        ("COMPARE", "compare_value", 1),
    ] {
        assert_eq!(
            h.get(signal),
            format!("{:064b}", expected as u64),
            "{name}: digital value"
        );
        let parameter = artifact
            .hir
            .parameters
            .iter()
            .find(|p| p.name == name)
            .unwrap();
        assert_eq!(
            parameter.default,
            Some(expected as f64),
            "{name}: analog value"
        );
    }
    assert_eq!(h.get("local_value"), format!("{:064b}", 1));
    assert_eq!(h.get_real("dependent"), 257.0);
    let dependent = artifact
        .hir
        .parameters
        .iter()
        .find(|p| p.name == "DEP")
        .unwrap();
    assert!(
        dependent.default.is_none(),
        "dependent default must not freeze"
    );
    assert!(
        dependent.default_expr.is_some(),
        "retain its executable dependency"
    );
    // Long scalar and packed operator chains share the iterative typed path.
    for literal in ["1", "8'd1"] {
        let expression = vec![literal; 160].join("+");
        let source = format!(
            "module long_default(p); inout p; electrical p; parameter real N={expression}; analog I(p)<+N; endmodule"
        );
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap();
        assert_eq!(artifact.hir.parameters[0].default, Some(160.0));
    }
}
#[test]
fn iterative_typed_operator_chains_preserve_contexts() {
    // 1,199 AST nodes exceeds the former 256-node closed-default limit.
    let packed = vec!["8'd1"; 600].join("+");
    let runtime = vec!["one"; 600].join("+");
    let source = format!(
        r#"module long_typed(p);
        inout p; electrical p;
        parameter N={packed};
        parameter integer CARRY={packed};
        parameter real R={packed};
        parameter real CALLED=max({packed},100.0);
        parameter CHOSEN=1'b1 ? ({packed}) : 8'bx;
        reg [7:0] one;
        reg [31:0] runtime_value, n_value, carry_value, chosen_value;
        real runtime_real, default_real;
        initial begin
          runtime_value={runtime};
          runtime_real={runtime};
          n_value=N; carry_value=CARRY; chosen_value=CHOSEN; default_real=R;
        end
        analog I(p)<+(N+CARRY+R+CALLED+CHOSEN)*V(p);
        endmodule"#
    );
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(&source)
        .unwrap();
    for (name, expected) in [
        ("N", 88.0),
        ("CARRY", 600.0),
        ("R", 88.0),
        ("CALLED", 100.0),
        ("CHOSEN", 88.0),
    ] {
        assert_eq!(
            artifact
                .hir
                .parameters
                .iter()
                .find(|p| p.name == name)
                .unwrap()
                .default,
            Some(expected),
            "{name}"
        );
    }
    let mut h = Harness::from_source(&source);
    h.set("one", "00000001");
    expect_finished(h.start(0));
    for (name, expected) in [
        ("runtime_value", 600),
        ("n_value", 88),
        ("carry_value", 600),
        ("chosen_value", 88),
    ] {
        assert_eq!(h.get(name), format!("{expected:032b}"), "{name}");
    }
    assert_eq!(h.get_real("runtime_real"), 88.0);
    assert_eq!(h.get_real("default_real"), 88.0);
}

#[test]
fn comparisons_contextualize_arithmetic_before_evaluation() {
    let mut h = Harness::from_source(
        r#"
        module compare_context;
          reg [7:0] a,b;
          reg signed [7:0] negative, signed_zero;
          reg [15:0] wide;
          reg [7:0] unknown_bits;
          reg [7:0] results;
          parameter CONSTANT=(8'd255+8'd1)==16'd256;
          parameter CASE_CONSTANT=(8'd255+8'd1)===16'd256;
          initial begin
            results[0]=(a+b)==wide;
            results[1]=(a+b)>=wide;
            results[2]=(a+b)!==wide;
            results[3]=(a+b)===wide;
            results[4]=(negative+signed_zero)<16'sd0;
            results[5]=(negative+signed_zero)<16'd0;
            results[6]=(unknown_bits|8'b0)===16'b0000000010xx0101;
            results[7]=CONSTANT && CASE_CONSTANT;
          end
        endmodule
    "#,
    );
    h.set("a", "11111111");
    h.set("b", "00000001");
    h.set("wide", "0000000100000000");
    h.set("negative", "10000000");
    h.set("signed_zero", "00000000");
    h.set("unknown_bits", "10xz0101");
    expect_finished(h.start(0));
    assert_eq!(h.get("results"), "11011011");
}
#[test]
fn logical_short_circuit_skips_invalid_real_operands() {
    for (operator, controlling, expected) in [("&&", "0", "0"), ("||", "1", "1")] {
        let source = format!(
            "module lazy_logical; reg gate,q; reg [1199:0] poison;\n\
             initial q=gate {operator} (poison+0.0); endmodule"
        );
        let mut h = Harness::from_source(&source);
        // Past the finite real range, so converting it fails.
        h.set("poison", &"1".repeat(1200));
        h.set("gate", controlling);
        expect_finished(h.start(0));
        assert_eq!(
            h.get("q"),
            expected,
            "{operator}: unused unknown-to-real conversion"
        );
        for required in ["0", "1", "x", "z"]
            .into_iter()
            .filter(|value| *value != controlling)
        {
            h.set("gate", required);
            assert!(
                matches!(
                    start(&h.plan, &h.plan.processes[0], &mut h.store),
                    Err(DigitalEvalError::InvalidNumericConversion { .. })
                ),
                "{required} {operator}: required operand still reports its error"
            );
        }
    }
}

#[test]
fn logical_short_circuit_preserves_four_state_truth_tables() {
    let mut h = Harness::from_source(
        "module truth; reg a,b; reg both,either,constant_and,constant_or; reg [63:0] wide;\n\
         parameter A=1'b0 && (8'bx+0.0); parameter O=1'b1 || $bitstoreal(64'bx);\n\
         initial begin both=a&&b; either=a||b; wide=a||b; constant_and=A; constant_or=O; end endmodule",
    );
    // Rows/columns are 0,1,X,Z. Unknown left operands must evaluate the right
    // operand because its controlling value can still determine the result.
    let and_table = ["0000", "01xx", "0xxx", "0xxx"];
    let or_table = ["01xx", "1111", "x1xx", "x1xx"];
    for (row, a) in ["0", "1", "x", "z"].into_iter().enumerate() {
        for (col, b) in ["0", "1", "x", "z"].into_iter().enumerate() {
            h.set("a", a);
            h.set("b", b);
            expect_finished(h.start(0));
            assert_eq!(h.get("constant_and"), "0");
            assert_eq!(h.get("constant_or"), "1");
            let both = &and_table[row][col..col + 1];
            let either = &or_table[row][col..col + 1];
            assert_eq!(h.get("both"), both, "{a} && {b}");
            assert_eq!(h.get("either"), either, "{a} || {b}");
            assert_eq!(h.get("wide"), format!("{}{either}", "0".repeat(63)));
        }
    }
}

#[test]
fn logical_short_circuit_preserves_analog_barriers_and_prefix_effects() {
    let mut h = Harness::from_source(
        r#"
module logical_barrier(p); inout p; electrical p;
real a,b; reg choose,skipped,captured,after; reg [7:0] prefix,deferred;
analog begin a=V(p); b=2*V(p); I(p)<+V(p)/1000; end
initial begin
  prefix=prefix+1; deferred<=19;
  skipped=(0 && a) || (1 || b);
  captured=choose && ((a>0.0) || (b>0.0));
  after=1;
end
endmodule
"#,
    );
    h.set("choose", "1");
    h.set("prefix", "00000000");
    let first = expect_suspended(h.start(0));
    assert_eq!(
        first.wait(),
        &DigitalWaitRequest::AnalogSample(h.probe("a"))
    );
    assert_eq!(h.get("skipped"), "1");
    assert_eq!(h.get("prefix"), "00000001");
    assert_eq!(h.deferred_count(), 1);
    // A suspended operator has already captured the left operand.
    h.set("choose", "0");
    h.set_analog("a", 0.0);
    let second = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(
        second.wait(),
        &DigitalWaitRequest::AnalogSample(h.probe("b"))
    );
    h.set_analog("a", 100.0);
    h.set_analog("b", 2.0);
    expect_finished(h.resume(0, second.resume_state()));
    assert_eq!(h.get("captured"), "1");
    assert_eq!(h.get("after"), "1");
    assert_eq!(h.get("prefix"), "00000001");
    assert_eq!(h.deferred_count(), 1);
    h.flush_nonblocking();
    assert_eq!(h.get("deferred"), "00010011");
    h.store.analog.fill(None);
    expect_finished(h.start(0));
    assert_eq!(
        h.get("captured"),
        "0",
        "false left operand must bypass all analog reads"
    );
}

#[test]
fn logical_short_circuit_lowers_long_chains_iteratively() {
    let chain = vec!["gate"; 600].join("&&");
    let source = format!(
        "module logical_chain; reg gate,q; reg [1199:0] poison; initial q=({chain}) && (poison+0.0); endmodule"
    );
    let mut h = Harness::from_source(&source);
    h.set("poison", &"1".repeat(1200));
    h.set("gate", "0");
    expect_finished(h.start(0));
    assert_eq!(h.get("q"), "0");
    h.set("gate", "1");
    assert!(matches!(
        start(&h.plan, &h.plan.processes[0], &mut h.store),
        Err(DigitalEvalError::InvalidNumericConversion { .. })
    ));
}
#[test]
fn logical_short_circuit_drivers_reenter_the_guard_after_wakeup() {
    let mut h = Harness::from_source(
        "module logical_drivers; reg gate; reg [95:0] poison; wire both,either;\n\
         assign both=gate && (poison+0.0); assign either=!gate || (poison+0.0); endmodule",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    h.set("gate", "0");
    let mut waits = (0..2)
        .map(|i| expect_suspended(h.start(i)))
        .collect::<Vec<_>>();
    h.resolve_drivers();
    assert_eq!(h.get("both"), "0");
    assert_eq!(h.get("either"), "1");
    for (gate, poison, both, either) in [
        ("1", format!("{:096b}", 1), "1", "1"),
        ("1", format!("{:096b}", 0), "0", "0"),
        ("0", "z".repeat(96), "0", "1"),
    ] {
        h.set("gate", gate);
        h.set("poison", &poison);
        for (i, wait) in waits.iter_mut().enumerate() {
            *wait = expect_suspended(h.resume(i, wait.resume_state()));
        }
        h.resolve_drivers();
        assert_eq!(h.get("both"), both);
        assert_eq!(h.get("either"), either);
    }
}
#[test]
fn real_negation_preserves_sign_and_payload_bits() {
    let mut h = Harness::from_source(
        r#"
module negate_bits;
 reg [63:0] pattern,flipped,restored,parameter_negative,parameter_positive,integer_zero;
 real input_value;
 parameter real NEGATIVE=-0.0;
 parameter real POSITIVE=-(-0.0);
 initial begin
   input_value=$bitstoreal(pattern);
   flipped=$realtobits(-input_value);
   restored=$realtobits(-(-input_value));
   parameter_negative=$realtobits(NEGATIVE);
   parameter_positive=$realtobits(POSITIVE);
   integer_zero=$realtobits(-0);
 end
endmodule
"#,
    );
    // Transport the actual artifact, not a manually constructed arithmetic node.
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    for pattern in [
        0_u64,
        0x8000_0000_0000_0000,
        1,
        0x8000_0000_0000_0001,
        0x3ff8_0000_0000_0000,
        0xbff8_0000_0000_0000,
        0x7fef_ffff_ffff_ffff,
        0xffef_ffff_ffff_ffff,
        0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000,
        0x7ff8_0000_0000_0042,
        0xfff8_0000_0000_0042,
        0x7ff0_0000_0000_0042,
        0xfff0_0000_0000_0042,
    ] {
        h.set("pattern", &format!("{pattern:064b}"));
        expect_finished(h.start(0));
        assert_eq!(
            h.get("flipped"),
            format!("{:064b}", pattern ^ (1_u64 << 63)),
            "negating {pattern:016x}"
        );
        assert_eq!(
            h.get("restored"),
            format!("{pattern:064b}"),
            "double negation {pattern:016x}"
        );
        assert_eq!(h.get("parameter_negative"), format!("{:064b}", 1_u64 << 63));
        assert_eq!(h.get("parameter_positive"), "0".repeat(64));
        assert_eq!(
            h.get("integer_zero"),
            "0".repeat(64),
            "integral negation precedes conversion to real"
        );
    }
}
#[test]
fn real_negation_event_bits_detect_signed_zero_changes() {
    let mut h = Harness::from_source(
        "module negated_event; real r; reg q; initial begin r=0.0; q=0; @($realtobits(-r)) q=1; end endmodule",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    h.set_real("r", 0.0);
    let suspension = expect_suspended(h.start(0));
    let (DigitalWaitRequest::Expressions(mut wait), resume) = suspension.into_parts() else {
        panic!("computed event");
    };
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    let r = h.signal("r");
    h.set_real("r", -0.0);
    assert!(
        wait.observe(&h.plan, r, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    expect_finished(h.resume(0, &resume));
    assert_eq!(h.get("q"), "1");
}

#[test]
fn real_negation_rejects_malformed_process_and_event_types() {
    use rspice_veriloga::canonical_ir::{CfgValueKind, CfgValueType};
    let h = Harness::from_source(
        "module negate_types; real r; reg [63:0] bits; initial begin r=0.0; bits=$realtobits(-r); @($realtobits(-r)) bits=0; end endmodule",
    );
    for nested in [false, true] {
        for input_type in [false, true] {
            let mut plan = h.plan.clone();
            let function = &mut plan.processes[0].function;
            let function = if nested {
                function
                    .values
                    .iter_mut()
                    .find_map(|v| match &mut v.kind {
                        CfgValueKind::DigitalExpression { function, .. } => Some(&mut **function),
                        _ => None,
                    })
                    .expect("event expression")
            } else {
                function
            };
            let (result, input) = function
                .values
                .iter()
                .find_map(|v| match v.kind {
                    CfgValueKind::DigitalRealNegate { input } => Some((v.id, input)),
                    _ => None,
                })
                .expect("negation");
            let corrupt = if input_type { input } else { result };
            function.values[usize::from(corrupt)].value_type =
                CfgValueType::FourState { width: 64 };
            let error = format!("{:?}", plan.validate().unwrap_err());
            assert!(
                error.contains("real negation"),
                "{nested}/{input_type}: {error}"
            );
        }
    }
}

#[test]
fn iterative_concat_defaults_and_nested_selectors_preserve_values() {
    let packed = vec!["8'd1"; 600].join("+");
    let index = vec!["zero"; 600].join("+");
    let source = format!(
        r#"
module concat_typed(p);
 inout p; electrical p;
 parameter N={{4'h3,({packed})}};
 parameter integer I={{4'h3,({packed})}};
 parameter real R={{4'h3,({packed})}};
 parameter W={{{{2{{2'b11}}}}{{1'b1}}}};
 reg [87:0] repeated;
 reg [15:0] result, constant_value, exact;
 reg [7:0] zero, words[0:1], indices[0:1], keys[0:1];
 reg [127:0] data;
 reg [3:0] selected;
 reg [14:0] nested;
 reg [7:0] pattern;
 real real_value;
 initial begin
   zero=0; data=128'h0123456789abcdef0123456789abcdef;
   words[0]=8'h81; words[1]=8'h42; indices[0]=1; keys[0]=0;
   result={{4'h3,({packed})}};
   constant_value=N; real_value=R;
   repeated={{({packed}){{1'b1}}}};
   nested=W;
   selected=data[{{1{{({packed})}}}}:{{1{{({packed})}}}}-3];
   exact=words[indices[keys[{index}]]][6:0];
   pattern={{2{{2'bxz,{{2{{1'b1}}}}}}}};
 end
 analog I(p)<+(N+I+R)*V(p);
endmodule"#
    );
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(&source)
        .unwrap();
    for name in ["N", "I", "R"] {
        assert_eq!(
            artifact
                .hir
                .parameters
                .iter()
                .find(|p| p.name == name)
                .unwrap()
                .default,
            Some(856.0),
            "{name}"
        );
    }
    let mut h = Harness::from_source(&source);
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    expect_finished(h.start(0));
    assert_eq!(h.get("result"), format!("{:016b}", 856));
    assert_eq!(h.get("constant_value"), format!("{:016b}", 856));
    assert_eq!(h.get_real("real_value"), 856.0);
    assert_eq!(h.get("repeated"), "1".repeat(88));
    assert_eq!(h.get("nested"), "1".repeat(15));
    assert_eq!(h.get("pattern"), "xz11xz11");
    assert_eq!(h.get("selected"), "1101");
    assert_eq!(h.get("exact"), format!("{:016b}", 0x42));
}

#[test]
fn iterative_concat_replication_samples_each_operand_once_including_zero() {
    use rspice_veriloga::canonical_ir::CfgValueKind;
    let mut h = Harness::from_source(
        r#"
module replication_samples(p); inout p; electrical p;
 integer a,b,c, words[0:1], word, bit;
 reg [3:0] repeated; reg kept, selected; reg [7:0] prefix;
 analog begin a=1; b=0; c=1; words[0]=2; words[1]=0; end
 initial begin
   prefix=prefix+1;
   repeated={2{a[0],b[0]}};
   kept={{0{c[0]}},1'b1};
   word=0; bit=1; selected=words[word][bit];
 end
endmodule"#,
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    let samples = h.plan.processes[0]
        .function
        .values
        .iter()
        .filter(|value| matches!(value.kind, CfgValueKind::DigitalAnalogVariable { .. }))
        .count();
    assert_eq!(samples, 4, "one evaluation of a, b, c and the array word");
    h.set("prefix", "00000000");
    let a = expect_suspended(h.start(0));
    assert_eq!(a.wait(), &DigitalWaitRequest::AnalogSample(h.probe("a")));
    h.set_analog("a", 1.0);
    let b = expect_suspended(h.resume(0, a.resume_state()));
    assert_eq!(b.wait(), &DigitalWaitRequest::AnalogSample(h.probe("b")));
    h.set_analog("b", 0.0);
    let c = expect_suspended(h.resume(0, b.resume_state()));
    assert_eq!(c.wait(), &DigitalWaitRequest::AnalogSample(h.probe("c")));
    assert_eq!(h.get("repeated"), "1010");
    h.set_analog("c", 1.0);
    let words = expect_suspended(h.resume(0, c.resume_state()));
    assert_eq!(
        words.wait(),
        &DigitalWaitRequest::AnalogSample(h.probe("words[0]"))
    );
    assert_eq!(h.get("kept"), "1");
    h.set("word", &format!("{:032b}", 1));
    h.set_analog("words[0]", 2.0);
    h.set_analog("words[1]", 0.0);
    expect_finished(h.resume(0, words.resume_state()));
    assert_eq!(
        h.get("selected"),
        "1",
        "word index captured before sampling"
    );
    assert_eq!(h.get("prefix"), "00000001");
}

#[test]
fn iterative_concat_rejects_invalid_counts_and_unbounded_widths() {
    for expression in [
        "{-1{1'b1}}",
        "{1'bx{1'b1}}",
        "{1'bz{1'b1}}",
        "{0{1'b1}}",
        "{131073{1'b1}}",
        "{4294967296{1'b1}}",
        "{65537{2'b10}}",
        "{{0{1'b1}}, {0{1'b0}}}",
        "{{{0{1'b1}}}, 1'b1}",
        "{count{1'b1}}",
    ] {
        let source =
            format!("module invalid; integer count; reg q; initial q={expression}; endmodule");
        assert!(
            VerilogACompiler::default()
                .compile_canonical_ir(&source)
                .is_err(),
            "{expression}"
        );
    }
}

#[test]
fn iterative_concat_zero_count_preserves_operand_errors() {
    let mut h = Harness::from_source(
        "module zero_errors; reg q; reg [1199:0] poison;\n\
         initial q={{0{$realtobits(poison+0.0)}},1'b1}; endmodule",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    // Past the finite real range, so converting it fails.
    h.set("poison", &"1".repeat(1200));
    assert!(matches!(
        start(&h.plan, &h.plan.processes[0], &mut h.store),
        Err(DigitalEvalError::InvalidNumericConversion { .. })
    ));
    assert_eq!(
        h.get("q"),
        "x",
        "failed operand must not publish the assignment"
    );
}

#[test]
fn multidimensional_arrays_execute_source_coordinates_initializers_and_waits() {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let mut h = Harness::from_source(
        r#"
module matrix;
 reg signed [7:0] memory[1:0][-1:1]='{'{8'h80,2,3},'{4,5,6}};
 integer codes[3:2][0:1]='{'{-1,2.5},'{7,8}};
 real weights[1:0][4:5]='{'{0.25,0.5},'{1.5,2.0}};
 integer row, col; reg [31:0] wide, rounded, local_value;
 reg [7:0] part, invalid, captured, observed, event_value, exact_value;
 reg real_index_ok, code_sign; real result;
 initial begin : work
   integer cube[1:0][-1:0][2:1]='{'{'{1,2},'{3,4}},'{'{5,6},'{7,8}}};
   real local_weights[2:1][-2:-1]='{'{0.5,0.75},'{1.0,1.25}};
   reg [7:0] exact[64'sd9007199254740992:64'sd9007199254740993][-1:0];
   codes[3][0]=codes[3][0]; weights[1][4]=weights[1][4];
   wide=memory[1][-1]; rounded=codes[3][1]; code_sign=codes[3][0][31];
   local_value=cube[0][0][1]; result=weights[0][5]+local_weights[1][-1];
   exact[64'sd9007199254740992][-1]=12;
   exact[64'sd9007199254740993][-1]=34;
   exact_value=exact[64'sd9007199254740992][-1];
   part=memory[1][-1][7:4]; real_index_ok=(memory[0.6][-0.6]===8'h80);
   memory[0][2]=99; memory[1'bx][0]=99; invalid=memory[0][2];
   row=1; col=-1; memory[row][col]<=#3 8'ha5; row=0; col=1;
   local_weights[1][-1]<=0.75;
   memory[0][0][3:0]=9;
   captured=#4 memory[1][-1]; observed=memory[1][-1];
   result=weights[0][5]+local_weights[1][-1];
   @(memory[row][col]); event_value=memory[row][col];
 end
endmodule
"#,
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    for signal in &h.plan.signals {
        match &signal.initial_value {
            Some(DigitalInitialValue::FourState(value)) => {
                h.store.values[usize::from(signal.id)] = value.clone()
            }
            Some(DigitalInitialValue::Real(value)) => {
                h.store.reals[usize::from(signal.id)] = *value
            }
            None => {}
        }
    }
    let wait = expect_suspended(h.start(0));
    assert_eq!(h.get("wide"), format!("{:032b}", -128i32 as u32));
    assert_eq!(h.get("rounded"), format!("{:032b}", 3));
    assert_eq!(h.get("local_value"), format!("{:032b}", 8));
    assert_eq!(h.get("code_sign"), "1");
    assert_eq!(h.get("part"), "00001000");
    assert_eq!(h.get("real_index_ok"), "1");
    assert_eq!(h.get("exact_value"), "00001100");
    assert_eq!(h.get_real("result"), 3.25);
    assert_eq!(h.get("invalid"), "xxxxxxxx");
    assert_eq!(
        h.get("memory[0][1]"),
        "00000110",
        "out-of-range axis must not alias a different row"
    );
    let updates = std::mem::take(&mut h.store.deferred);
    assert_eq!(updates.len(), 2);
    for update in &updates {
        apply_deferred(&h.plan, &mut h.store, update).unwrap();
    }
    let wait = expect_suspended(h.resume(0, wait.resume_state()));
    assert_eq!(h.get_real("result"), 2.75);
    assert_eq!(h.get("memory[0][0]"), "00001001");
    assert_eq!(h.get("captured"), "10000000");
    assert_eq!(
        h.get("observed"),
        "10100101",
        "NBA captures both original coordinates"
    );
    let (DigitalWaitRequest::Expressions(mut event), state) = wait.into_parts() else {
        panic!("array event")
    };
    h.set("memory[0][1]", "00110011");
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    let element = h.signal("memory[0][1]");
    assert!(
        event
            .observe(&h.plan, element, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );
    expect_finished(h.resume(0, &state));
    assert_eq!(h.get("event_value"), "00110011");
}

#[test]
fn multidimensional_arrays_preserve_hierarchy_parameters_and_local_shadowing() {
    let mut h = Harness::from_module(
        r#"
module child(output reg [31:0] q);
 parameter integer LAST=1;
 reg [7:0] memory[LAST:0][-1:0];
 initial begin : work
   integer memory[1:0][3:2]='{'{10,11},'{20,21}};
   #1; q=memory[LAST][2]; memory[LAST][2]=q+1;
   #1; q=memory[LAST][2];
 end
 initial begin memory[LAST][-1]=99; memory[0][0]=88; end
endmodule
module top; child a(); child #(.LAST(0)) b(); endmodule
"#,
        Some("top"),
    );
    h.plan.validate().unwrap();
    let mut waiting = Vec::new();
    for process in 0..h.plan.processes.len() {
        if let DigitalProcessOutcome::Suspended(wait) = h.start(process) {
            waiting.push((process, wait.resume_state().clone()));
        }
    }
    assert_eq!(waiting.len(), 2);
    for (process, state) in &mut waiting {
        *state = expect_suspended(h.resume(*process, state))
            .resume_state()
            .clone();
    }
    assert_eq!(h.get("a.q"), format!("{:032b}", 11));
    assert_eq!(h.get("b.q"), format!("{:032b}", 21));
    for (process, state) in waiting {
        expect_finished(h.resume(process, &state));
    }
    assert_eq!(h.get("a.q"), format!("{:032b}", 12));
    assert_eq!(h.get("b.q"), format!("{:032b}", 22));
    assert_eq!(h.get("a.memory[1][-1]"), "01100011");
    assert_eq!(h.get("b.memory[0][-1]"), "01100011");
}

#[test]
fn multidimensional_arrays_diagnose_rank_shape_and_storage_errors() {
    for (body, expected) in [
        (
            "reg [7:0] m[0:1][0:2]; reg q; initial q=m[0];",
            "needs 2 unpacked indices",
        ),
        (
            "reg m[0:1][0:2]; initial m[0]=1;",
            "needs 2 unpacked indices",
        ),
        (
            "reg m[0:1][0:2][0:1]; reg q; initial q=m[0][0];",
            "needs 3 unpacked indices",
        ),
        (
            "reg m[0:1][0:2]; reg q; initial q=m[0][0][0][0];",
            "needs 2 unpacked indices",
        ),
        (
            "reg m[0:1][0:2]='{'{1,0},'{0,1}};",
            "dimension 2 requires 3 elements",
        ),
        (
            "initial begin : b real m[0:1][0:1]='{'{1.0,2.0},3.0}; end",
            "dimension 2 requires an array literal",
        ),
        (
            "reg m[0:1048575][0:1048575];",
            "more than this computer's memory holds",
        ),
        (
            "real m[0:1][0:1]; reg q; analog m[0][0]=1; initial @(m[0][0]) q=1;",
            "is also assigned outside analog event statements",
        ),
        (
            "real m[0:1][0:1]; wire q; analog m[0][0]=1; assign q=m[0][0];",
            "is also assigned outside analog event statements",
        ),
        (
            "electrical p; reg [7:0] m[0:1][0:1]; initial m[0][0]=1; analog I(p)<+m[0];",
            "must be indexed in every unpacked dimension",
        ),
        (
            "electrical p; real m[0:1][0:1]; initial m[0][0]=1; analog I(p)<+m[0][0][7:4];",
            "selects bits of the real `m`",
        ),
        (
            "parameter N=2; initial begin : b integer N; reg m[0:N][0:1]; end",
            "bounds must be constant",
        ),
    ] {
        let source = format!("module invalid; {body} endmodule");
        let error = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(&source)
            .expect_err(body)
            .to_string();
        assert!(
            error.contains(expected),
            "{body}: expected {expected}: {error}"
        );
        assert!(!error.contains("Internal error"), "{error}");
    }
}

// ===========================================================================
// System tasks, system functions and the IEEE 1800 statement forms
// ===========================================================================

fn four_state(scalar: &DigitalScalar) -> String {
    match scalar {
        DigitalScalar::FourState(value) => value.spelling(),
        other => panic!("expected a four-state operand, got {other:?}"),
    }
}

/// The host receives a task's operands evaluated where the enable stands,
/// each self-determined (IEEE 1364-2005 section 17.1.1.1), in argument order.
#[test]
fn a_display_hands_the_host_its_operands_evaluated_in_place() {
    let mut harness = Harness::new(
        "    reg [3:0] q;\n\
         \x20   initial begin q = 4'b10x1; $display(\"%b %d\", q, q + 1); q = 0; end",
    );
    expect_finished(harness.run());
    let [(site, args)] = harness.store.calls.as_slice() else {
        panic!("expected one call, got {:?}", harness.store.calls);
    };
    assert_eq!(site.index(), 0);
    assert_eq!(four_state(&args[0]), "10x1");
    assert_eq!(four_state(&args[1]), "x".repeat(32));
    assert_eq!(harness.get("q"), "0000");
}

/// IEEE 1364-2005 section 17.4.2: `$finish` ends the thread where it stands;
/// the statements after it never run.
#[test]
fn a_halting_task_ends_the_thread_where_it_stands() {
    let mut harness = Harness::new(
        "    reg q;\n\
         \x20   initial begin q = 0; $finish(2); q = 1; end",
    );
    let outcome = harness.run();
    let DigitalProcessOutcome::Halted(site) = outcome else {
        panic!("expected a halt, got {outcome:?}");
    };
    assert_eq!(site, harness.plan.system_calls[0].id);
    assert_eq!(harness.get("q"), "0");
}

/// IEEE 1364-2005 section 17.9.1: `$random(seed)` reads the seed and writes
/// the next one back, and the function value lands in the target.
#[test]
fn the_random_seed_is_read_and_written_back_through_the_call() {
    let mut harness = Harness::new(
        "    integer seed, r;\n\
         \x20   initial begin seed = 5; r = $random(seed); end",
    );
    expect_finished(harness.run());
    let [(_, args)] = harness.store.calls.as_slice() else {
        panic!("expected one call");
    };
    assert_eq!(four_state(&args[0]), format!("{:032b}", 5));
    assert_eq!(harness.get("seed"), format!("{:032b}", 100));
    assert_eq!(harness.get("r"), format!("{:032b}", 42));
}

/// The pure functions compute in the interpreter; the host never sees them.
#[test]
fn pure_system_functions_compute_without_the_host() {
    let mut harness = Harness::rnm(
        "module pure;\n\
         \x20 reg [7:0] q; reg [3:0] n; integer c, z, x, t, s; real r, h;\n\
         \x20 initial begin\n\
         \x20   q = 8'd17; n = 4'b1111; c = $clog2(q); z = $clog2(0); x = $clog2(8'bx);\n\
         \x20   t = $rtoi(-2.7); s = $signed(n); r = $sqrt(16.0) + $itor(c); h = $pow(2.0, 10);\n\
         \x20 end\n\
         endmodule",
    );
    expect_finished(harness.run());
    assert!(harness.store.calls.is_empty());
    assert_eq!(harness.get("c"), format!("{:032b}", 5));
    assert_eq!(harness.get("z"), "0".repeat(32));
    assert_eq!(harness.get("x"), "x".repeat(32));
    assert_eq!(harness.get("t"), format!("{:032b}", -2i32));
    assert_eq!(
        harness.get("s"),
        "1".repeat(32),
        "a signed operand extends its sign"
    );
    assert_eq!(harness.get_real("r"), 9.0);
    assert_eq!(harness.get_real("h"), 1024.0);
}

/// IEEE 1364-2005 §17.8 specifies conversion of an integral value, without
/// a width for a packed operand. RSpice preserves its own width and sign,
/// as Verilator does. Icarus 13 converts through a signed 32-bit integer
/// even for a direct vector argument. Explicit integer storage requests
/// that conversion in either profile, including Verilog-AMS §9.11.
#[test]
fn itor_distinguishes_packed_operands_from_integer_storage() {
    let mut h = Harness::from_source(
        "module convert;
            reg [31:0] a; reg [63:0] b; reg signed [7:0] c;
            integer ai, bi, ci;
            real x,y,z,xi,yi,zi;
            initial begin
                a=32'hffffffff; b=64'h0000000100000003; c=-5;
                ai=a; bi=b; ci=c;
                x=$itor(a); y=$itor(b); z=$itor(c);
                xi=$itor(ai); yi=$itor(bi); zi=$itor(ci);
            end
         endmodule",
    );
    expect_finished(h.run());
    assert_eq!(
        ["x", "y", "z"].map(|name| h.get_real(name)),
        [4_294_967_295.0, 4_294_967_299.0, -5.0]
    );
    assert_eq!(
        ["xi", "yi", "zi"].map(|name| h.get_real(name)),
        [-1.0, 3.0, -5.0]
    );
}

/// IEEE 1364-2005 section 17.8: `$itor` takes an integer, so a real argument
/// first converts as an assignment to an `integer` does (section 4.8.2):
/// rounded half away from zero to 32 bits. A NaN or infinity has no integer
/// and converts to `x`, whose bits read as 0 on the way back to a real.
#[test]
fn itor_rounds_a_real_argument_to_an_integer() {
    let mut harness = Harness::rnm(
        "module itor;\n\
         \x20 real a, b, c, d, e, f, g, h; real v;\n\
         \x20 initial begin\n\
         \x20   a = $itor(10.4); b = $itor(10.5); c = $itor(-1.4); d = $itor(-1.5);\n\
         \x20   e = $itor(0.0 / 0.0); f = $itor(1.0 / 0.0); g = $itor((33'b1 << 32) + 3.0);\n\
         \x20   v = 2.5; h = $itor(v);\n\
         \x20 end\n\
         endmodule",
    );
    expect_finished(harness.run());
    assert_eq!(harness.get_real("a"), 10.0);
    assert_eq!(harness.get_real("b"), 11.0);
    assert_eq!(harness.get_real("c"), -1.0);
    assert_eq!(harness.get_real("d"), -2.0);
    assert_eq!(harness.get_real("e"), 0.0);
    assert_eq!(harness.get_real("f"), 0.0);
    assert_eq!(
        harness.get_real("g"),
        3.0,
        "2**32 + 3 keeps its low 32 bits"
    );
    assert_eq!(harness.get_real("h"), 3.0);
}

/// IEEE 1800-2017 sections 11.4.1-2: each compound or step form executes as
/// the blocking assignment it abbreviates, including as a `for` step.
#[test]
fn compound_and_step_assignments_execute_as_their_expansion() {
    let mut harness = Harness::rnm(
        "module steps;\n\
         \x20 reg [7:0] q; reg signed [7:0] s; integer i;\n\
         \x20 initial begin\n\
         \x20   q = 8'd3; q += 5; q <<= 2; q -= 1; q ^= 8'h0f; q[7:4] |= 4'h5;\n\
         \x20   s = -8; s >>>= 1;\n\
         \x20   i = 0; i++; ++i; i--;\n\
         \x20   for (i = 0; i < 4; i++) q = q + 1;\n\
         \x20 end\n\
         endmodule",
    );
    expect_finished(harness.run());
    // 3 + 5 = 8, << 2 = 32, - 1 = 31, ^ 0x0f = 0x10, | 0x50 = 0x50, + 4 = 0x54.
    assert_eq!(harness.get("q"), format!("{:08b}", 0x54));
    assert_eq!(harness.get("s"), format!("{:08b}", -4i8));
    assert_eq!(harness.get("i"), format!("{:032b}", 4));
}

/// Corpus design C3's `delay.v` (`tests/mixed-corpus/c03-dcosim/net`): a
/// five-stage Johnson counter written with `<<=` and closed with
/// `endmodule;`. Each `#1` step shifts the inverted MSB in.
#[test]
fn corpus_c3_delay_counts_through_its_johnson_sequence() {
    let mut harness = Harness::rnm(
        "`timescale 1us/100ns\n\
         module delay(out);\n\
         \x20  output reg [4:0] out;\n\
         \x20  reg t;\n\
         \x20  initial out = 0;\n\
         \x20  always begin\n\
         \x20     #1;\n\
         \x20     t = out[4];\n\
         \x20     out <<= 1;\n\
         \x20     out[0] = ~t;\n\
         \x20  end\n\
         endmodule; // delay\n",
    );
    expect_finished(harness.start(0));
    let mut suspension = expect_suspended(harness.start(1));
    let mut sequence = Vec::new();
    for _ in 0..10 {
        suspension = expect_suspended(harness.resume(1, suspension.resume_state()));
        sequence.push(harness.get("out"));
    }
    assert_eq!(
        sequence,
        [
            "00001", "00011", "00111", "01111", "11111", "11110", "11100", "11000", "10000",
            "00000"
        ]
    );
}

/// Corpus design C3's `pwm.v`: `++` statements, `$sin` and `$rtoi`. After the
/// first full cycle the width is `$rtoi(1000 * (1 + sin(2 pi / 1000)) / 2)`,
/// which is 503.
#[test]
fn corpus_c3_pwm_computes_its_next_width_from_the_sine() {
    let mut harness = Harness::rnm(
        "`timescale 1us/100ns\n\
         `define M_TWO_PI 6.28318530717958647652\n\
         module pwm(out);\n\
         \x20  output reg out;\n\
         \x20  parameter  Cycles = 1000, Samples = 1000;\n\
         \x20  integer    i, j, width;\n\
         \x20  real       sine;\n\
         \x20  initial begin i = 0; j = 0; width = Cycles / 2; out = 0; end\n\
         \x20  always begin\n\
         \x20     #1;\n\
         \x20     ++i;\n\
         \x20     if (i == width) out = 0;\n\
         \x20     if (i == Cycles) begin\n\
         \x20        i = 0;\n\
         \x20        ++j;\n\
         \x20        if (j == Samples) j = 0;\n\
         \x20        sine = $sin(j * `M_TWO_PI / Samples);\n\
         \x20        width = $rtoi(Samples * (1.0 + sine) / 2.0);\n\
         \x20        out = (width == 0) ? 0 : 1;\n\
         \x20     end\n\
         \x20  end\n\
         endmodule // pwm\n",
    );
    expect_finished(harness.start(0));
    let mut suspension = expect_suspended(harness.start(1));
    for _ in 0..1000 {
        suspension = expect_suspended(harness.resume(1, suspension.resume_state()));
    }
    assert_eq!(harness.get("width"), format!("{:032b}", 503));
    assert_eq!(harness.get("j"), format!("{:032b}", 1));
    assert_eq!(harness.get("i"), "0".repeat(32));
    assert_eq!(harness.get("out"), "1");
    for _ in 0..503 {
        suspension = expect_suspended(harness.resume(1, suspension.resume_state()));
    }
    assert_eq!(harness.get("out"), "0", "the pulse ends at the new width");
}

/// IEEE 1364-2005 section 17.1.3: the process registers a `$monitor`; its
/// observer evaluates the operands, on demand, against the current values.
#[test]
fn a_monitor_observer_evaluates_its_operands_on_demand() {
    let mut harness = Harness::new(
        "    reg a; reg [1:0] b;\n\
         \x20   initial $monitor(\"%b %d\", a, b + 1);",
    );
    expect_finished(harness.run());
    assert_eq!(harness.store.calls.len(), 1);
    assert!(
        harness.store.calls[0].1.is_empty(),
        "registration carries no operands"
    );
    harness.set("a", "1");
    harness.set("b", "01");
    let mut scratch = DigitalEvaluatorScratch::default();
    DigitalEvaluator::new(&harness.plan)
        .run_observer(&harness.plan, 0, &mut harness.store, &mut scratch)
        .expect("the observer runs");
    let (site, args) = &harness.store.calls[1];
    assert_eq!(*site, harness.plan.system_calls[0].id);
    assert_eq!(four_state(&args[0]), "1");
    assert_eq!(four_state(&args[1]), format!("{:032b}", 2));
}

/// Linking relocates the site table, the scopes and the observers of every
/// instance, and an instance's scope root takes the instance's name, which is
/// what `%m` prints for it.
#[test]
fn linking_relocates_sites_scopes_and_observers_per_instance() {
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};
    let base = Harness::from_source(
        "module watch; reg q; initial begin : blk $display(\"%m\"); $monitor(q); end endmodule",
    );
    let linked = link_digital_plans(
        &[
            DigitalLinkInstance {
                name: "xb",
                plan: &base.plan,
                ports: &[],
            },
            DigitalLinkInstance {
                name: "xa",
                plan: &base.plan,
                ports: &[],
            },
        ],
        &[],
        &rspice_veriloga::NoPipelineControl,
    )
    .unwrap();
    let plan = &linked.plan;
    plan.validate().expect("the linked plan validates");
    let paths: Vec<&str> = plan
        .scopes
        .iter()
        .map(|scope| scope.path.as_str())
        .collect();
    assert_eq!(paths, ["xa", "xa.blk", "xb", "xb.blk"]);
    assert_eq!(plan.scopes[3].parent, Some(plan.scopes[2].id));
    for (index, call) in plan.system_calls.iter().enumerate() {
        assert_eq!(call.id.index(), index);
    }
    let scopes: Vec<_> = plan
        .system_calls
        .iter()
        .map(|call| call.scope.index())
        .collect();
    assert_eq!(scopes, [1, 1, 3, 3]);
    assert_eq!(plan.observers.len(), 2);
    for (observer, instance) in plan.observers.iter().zip(&linked.instances) {
        assert!(plan.system_calls[observer.site.index()].observer.is_some());
        assert!(instance.processes.contains(&observer.process));
        assert_eq!(observer.dependencies.len(), 1);
        assert!(instance.signals.contains(&observer.dependencies[0]));
    }
    assert_ne!(plan.observers[0].site, plan.observers[1].site);
}

/// IEEE 1364-2005 section 12.3.3: only an output port may be a variable. The
/// linker copies an output variable onto its net, and refuses a variable bound
/// as an input, which analysis already rejects in the source.
#[test]
fn linking_copies_an_output_variable_onto_its_net_and_refuses_an_input_one() {
    use rspice_veriloga::canonical_ir::digital_link::{
        DigitalLinkDirection, DigitalLinkInstance, DigitalLinkNet, DigitalLinkPort,
        link_digital_plans,
    };
    let base = Harness::from_source("module drive(q); output q; reg q; initial q = 1; endmodule");
    let q = base.signal("q");
    let nets = [DigitalLinkNet {
        name: "n".into(),
        ports: vec![("a".into(), "q".into())],
    }];
    let link = |direction| {
        let ports = [DigitalLinkPort {
            name: "q".into(),
            signal: q,
            direction,
        }];
        link_digital_plans(
            &[DigitalLinkInstance {
                name: "a",
                plan: &base.plan,
                ports: &ports,
            }],
            &nets,
            &rspice_veriloga::NoPipelineControl,
        )
    };
    let linked = link(DigitalLinkDirection::Output).unwrap();
    linked.plan.validate().expect("the linked plan validates");
    assert_eq!(linked.instances[0].connection_processes.len(), 1);
    assert_ne!(linked.signal_names["a.q"], linked.signal_names["n"]);
    for (direction, kind) in [
        (DigitalLinkDirection::Input, "input"),
        (DigitalLinkDirection::Inout, "bidirectional"),
    ] {
        let Err(errors) = link(direction) else {
            panic!("a variable {kind} port must not link");
        };
        assert_eq!(
            errors[0].message,
            format!("{kind} digital port 'a.q' must be a net")
        );
    }
}

#[test]
fn omitted_parameter_overrides_keep_defaults_and_ordered_positions() {
    let mut h = Harness::from_module(
        r#"
module child #(parameter a=1,b=2,c=3) ();
 reg [11:0] result;
 initial result=a*256+b*16+c;
endmodule
module top;
 child #(.a(4),.b(),.c(5)) named();
 child #(,6,) ordered();
endmodule"#,
        Some("top"),
    );
    expect_finished(h.start(0));
    expect_finished(h.start(1));
    assert_eq!(h.get("named.result"), "010000100101");
    assert_eq!(h.get("ordered.result"), "000101100011");
}

#[test]
fn escaped_scalar_and_memory_word_remain_separately_addressable() {
    let mut h = Harness::from_source(
        r#"
module collision;
 reg [7:0] mem[1:0];
 reg \mem[0] ;
 reg \mem[1] ;
 reg [17:0] result;
 initial begin
   mem[0]=8'hf0; mem[1]=8'h0f; \mem[0] = 1; \mem[1] = 0;
   result={mem[0],mem[1],\mem[0] ,\mem[1] };
 end
endmodule"#,
    );
    expect_finished(h.run());
    assert_eq!(h.get("result"), "111100000000111110");
}

#[test]
fn scalar_parameter_bit_selections_use_elaborated_values_in_each_instance() {
    let mut h = Harness::from_module(
        r#"
module picks;
 parameter value=2'b10, index=1;
 parameter a=value[0], b=value[1], c=value[index];
 reg [2:0] result;
 initial result={a,b,c};
endmodule
module top;
 picks first();
 picks #(.value(2'b01),.index(0)) second();
endmodule"#,
        Some("top"),
    );
    expect_finished(h.start(0));
    expect_finished(h.start(1));
    assert_eq!(h.get("first.result"), "011");
    assert_eq!(h.get("second.result"), "101");
}

#[test]
fn multiple_packed_dimensions_report_the_unsupported_declaration() {
    let error = VerilogACompiler::default()
        .compile_canonical_ir_module("module m; reg [1:4][7:0] x; endmodule", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("multiple packed dimensions"), "{error}");
}

#[test]
fn empty_parameter_slots_specialize_unused_input_vector_widths() {
    let mut h = Harness::from_module(
        r#"
module leaf(clock, data);
 parameter mode=3, width=32;
 input clock;
 input [width-1:0] data;
endmodule
module top;
 reg clock; reg [3:0] data; reg [7:0] result;
 leaf #(,4) u(clock,data);
 initial result=u.mode*16+u.width;
endmodule"#,
        Some("top"),
    );
    expect_finished(h.run());
    assert_eq!(h.get("result"), "00110100");
}

#[test]
fn case_equality_gives_unbased_literals_the_width_of_the_other_operand() {
    for bit in ['0', '1', 'x', 'z'] {
        let mut h = Harness::from_source(&format!(
            "module fills; reg [36:0] word; reg [3:0] memory[0:1];
             reg left,right,different,selected,reverse,bit_match;
             initial begin
                word=37'b{full}; memory[0]=4'b000x;
                left=('{bit}===word); right=(word==='{bit}); different=('{bit}!==word);
                case(word) '{bit}: selected=1; default: selected=0; endcase
                case('{bit}) word: reverse=1; default: reverse=0; endcase
                bit_match=(memory[0][0]===1'bx);
             end endmodule",
            full = bit.to_string().repeat(37)
        ));
        expect_finished(h.start(0));
        for name in ["left", "right", "selected", "reverse", "bit_match"] {
            assert_eq!(h.get(name), "1", "{name}, fill {bit}");
        }
        assert_eq!(h.get("different"), "0");
    }
}

#[test]
fn unbased_case_operands_use_the_widest_label() {
    let mut h = Harness::from_source(
        "module widths; reg [3:0] word; reg [1:0] a,b;
       initial begin
         word=4'hf;
         case (word) '1: a=1; 8'hff: a=2; default: a=3; endcase
         case ('1) 4'hf: b=1; 8'hff: b=2; default: b=3; endcase
       end endmodule",
    );
    expect_finished(h.start(0));
    assert_eq!(h.get("a"), "11");
    assert_eq!(h.get("b"), "10");
}

#[test]
fn digital_instance_ranges_union_from_intervals_and_subtract_exclusions() {
    fn source(kind: &str, bounds: &str, selection: &str) -> String {
        format!(
            "module leaf(output real answer);
            parameter {kind} level=0 {bounds};
            parameter {kind} bias=0 from (-inf:0];
            initial answer=level+bias;
            endmodule
            module top;
              leaf #(.bias(-5),.level({selection})) sub();
            endmodule"
        )
    }
    for kind in ["integer", "real"] {
        for (bounds, good, bad) in [
            ("from [-10:10] exclude [1:2)", 2, 1),
            ("from [-10:10] exclude (1:2]", 1, 2),
            ("from [-10:10] exclude [-3:-1)", -1, -3),
            ("from [-10:0] from [2:4] exclude 3", 4, 3),
            ("from [-10:0] from [2:4]", -10, 1),
            ("exclude [-4:-1]", -5, -2),
        ] {
            let text = source(kind, bounds, &good.to_string());
            let mut design = Design::new(&text, "top");
            design.start_all();
            assert_eq!(design.get_real("sub.answer"), f64::from(good - 5), "{text}");
            let rejected = source(kind, bounds, &bad.to_string());
            let error = VerilogACompiler::default()
                .compile_canonical_ir_module(&rejected, Some("top"))
                .expect_err(&rejected)
                .to_string();
            assert!(
                error.contains("level") && error.contains("range"),
                "{rejected}: {error}"
            );
        }
    }
    let excluded = source("real", "from [-10:10] exclude [1:2)", "1.5");
    let error = VerilogACompiler::default()
        .compile_canonical_ir_module(&excluded, Some("top"))
        .expect_err(&excluded)
        .to_string();
    assert!(
        error.contains("level") && error.contains("range"),
        "{error}"
    );
}

#[test]
fn discrete_ams_math_preserves_small_changes_in_constant_and_live_calls() {
    let mut h = Harness::from_source(
        r#"
module m;
 localparam real a=ln1p(1e-20);
 localparam real b=expm1(-1e-20);
 real x, delta, shifted, ca, cb;
 initial begin
   x=1e-20;
   ca=a; cb=b;
   delta=$expm1(x);
   shifted=$ln1p(-x);
 end
endmodule
"#,
    );
    expect_finished(h.start(0));
    for (name, expected) in [
        ("ca", 1e-20),
        ("cb", -1e-20),
        ("delta", 1e-20),
        ("shifted", -1e-20),
    ] {
        assert_eq!(h.get_real(name), expected, "{name}");
    }
}

#[test]
fn discrete_ams_math_tracks_integral_and_real_domains() {
    // Verilog-AMS 2.4 §4.3. Integral abs/min/max retain their four-state
    // operands. A mixed expression converts to real, as does the $ spelling.
    let mut h = Harness::from_source(
        r#"
module m;
 reg signed [7:0] a;
 reg [7:0] unknowns, bad_conversion;
 reg [8:0] widened;
 reg [7:0] magnitude, lower, upper;
 real mixed, transcendental;
 initial begin
   a=-7;
   magnitude=abs(a);
   lower=min(a,8'sd5);
   upper=max(a,8'sd5);
   mixed=min(a,-6.75)+max(-2.5,abs(a));
   transcendental=log(100.0)+sin(0)+pow(2,3)+hypot(3,4);
   a=8'sh80;
   widened=abs(a);
   a=8'bzzzz0011;
   unknowns=abs(a);
   bad_conversion=sqrt(-1.0);
 end
endmodule
"#,
    );
    expect_finished(h.start(0));
    assert_eq!(h.get("magnitude"), "00000111");
    assert_eq!(h.get("lower"), "11111001");
    assert_eq!(h.get("upper"), "00000101");
    assert_eq!(h.get("widened"), "010000000");
    assert_eq!(h.get("unknowns"), "xxxxxxxx");
    assert_eq!(h.get("bad_conversion"), "xxxxxxxx");
    assert_eq!(h.get_real("mixed"), 0.);
    assert_eq!(h.get_real("transcendental"), 15.);
}

#[test]
fn discrete_ams_math_resolves_constants_and_respects_local_routines() {
    let mut h = Harness::from_source(
        r#"
module m;
 function [7:0] magnitude(input signed [7:0] x);
   magnitude=abs(x);
 endfunction
 function real root(input real x);
   root=sqrt(abs(x));
 endfunction
 function integer sin(input integer x);
   sin=x+1;
 endfunction
 localparam [7:0] MAG=magnitude(-8'sd5);
 localparam real ROOT=root(-16.0);
 reg [7:0] result;
 real ratio;
 initial begin result=MAG+sin(0); ratio=ROOT/2; end
endmodule
"#,
    );
    expect_finished(h.start(0));
    assert_eq!(h.get("result"), "00000110");
    assert_eq!(h.get_real("ratio"), 2.);
}

#[test]
fn discrete_ams_math_checks_arity_and_resolves_its_operands() {
    for (expr, detail) in [
        ("abs(1,2)", "takes 1 argument"),
        ("atan2(1)", "takes 2 argument"),
        ("sqrt(no_such_input)", "no_such_input"),
    ] {
        let error = VerilogACompiler::default()
            .compile_canonical_ir_module(
                &format!("module m; real y; initial y={expr}; endmodule"),
                None,
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains(detail), "{expr}: {error}");
    }
}

#[test]
fn implicit_generate_items_elaborate_their_own_scopes() {
    // IEEE 1364-2005 §12.4. Icarus -g2005 prints 0110.
    let mut design = Design::new(
        r#"
module top;
 genvar k;
 for(k=0;k<4;k=k+1) begin : lane
   wire y;
   if(k<2) begin : low
     begin : inner wire value=k; end
     assign y=inner.value;
   end else case(k)
     2: assign y=1;
     3: assign y=0;
     default: ;
   endcase
 end
endmodule
"#,
        "top",
    );
    design.start_all();
    design.settle();
    for (index, expected) in ["0", "1", "1", "0"].into_iter().enumerate() {
        assert_eq!(design.get(&format!("lane[{index}].y")), expected);
    }
    let error = VerilogACompiler::default()
        .compile_canonical_ir("module top(input a,output b); if (a) assign b=1'b1; endmodule")
        .unwrap_err()
        .to_string();
    assert!(error.contains("generate if condition"), "{error}");
}

#[test]
fn real_case_converts_every_operand_and_stops_at_the_first_match() {
    let mut h = Harness::from_source(
        r#"
module m;
 real d;
 reg [3:0] answer;
 reg [3:0] mask;
 reg [2:0] x;
 initial begin
 d=1.5; x=3'bx01;
 case(d)
  1, 2: answer=1;
  1.5: answer=2;
  default: answer=3;
 endcase
 case(x)
  1.0: mask=1;
  3'bx01: mask=2;
  default: mask=3;
 endcase
 end
endmodule
"#,
    );
    expect_finished(h.start(0));
    assert_eq!(h.get("answer"), "0010");
    assert_eq!(h.get("mask"), "0001");

    let mut h = Harness::from_source(
        r#"
module m;
 integer seen;
 real d;
 reg matched;
 function real read; input real x;
  begin seen=seen+1; read=x; end
 endfunction
 initial begin
  seen=0; d=1.5;
  case(read(d))
    1,1.5,read(3.0): matched=1;
    read(4.0): matched=0;
    default: matched=0;
  endcase
 end
endmodule
"#,
    );
    expect_finished(h.start(0));
    assert_eq!(h.get("seen"), format!("{:032b}", 1));
    assert_eq!(h.get("matched"), "1");

    // Skipping an unreachable comparison must not suppress diagnostics.
    let error = VerilogACompiler::default()
        .compile_canonical_ir(
            "module m; reg q; initial case(1.5) 1.5,unknown_label: q=1; endcase endmodule",
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown_label"), "{error}");
}

#[test]
fn case_labels_supply_one_context_to_selector_and_each_other() {
    // Icarus 13 in 2005 mode prints 2 1 1 2 1.
    let mut h = Harness::from_source(
        r#"
module m;
 reg signed [3:0] a; reg signed [7:0] b; reg [7:0] u;
 reg [1:0] p,q,r,s,t;
 initial begin
  a=-1; b=-1; u=8'd128;
  case (a) b:p=1; 8'sd15:p=2; u:p=3; default:p=0; endcase
  case (a) b:q=1; 8'sd15:q=2; default:q=0; endcase
  casez(a) 4'sb111z:r=1; u:r=2; default:r=0; endcase
  case(2'd3+2'd1) 2'd0:s=1; 8'd4:s=2; default:s=0; endcase
  casex(8'd4) 2'd3+2'd1:t=1; 8'bxxx00100:t=2; default:t=0; endcase
 end
endmodule
"#,
    );
    expect_finished(h.start(0));
    for (name, expected) in [
        ("p", "10"),
        ("q", "01"),
        ("r", "01"),
        ("s", "10"),
        ("t", "01"),
    ] {
        assert_eq!(h.get(name), expected, "{name}");
    }
}

#[test]
fn packed_offsets_and_shifts_above_sixteen_bits_do_not_wrap() {
    let mut h = Harness::from_source(
        "module dut;
           reg [131071:0] word;
           integer n;
           reg first, shifted, last, alias_bit;
           initial begin
             n=65536;
             word[0]=0;
             word[n]=1;
             word[131071]=1;
             first=word[n];
             shifted=word>>n;
             last=word>>131071;
             alias_bit=word[0];
           end
         endmodule",
    );
    assert!(matches!(h.start(0), DigitalProcessOutcome::Finished));
    for bit in ["first", "shifted", "last"] {
        assert_eq!(h.get(bit), "1", "{bit}");
    }
    assert_eq!(h.get("alias_bit"), "0");
}
