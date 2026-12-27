//! Tasks and functions executed by the interpreter (IEEE 1364-2005 section
//! 10). Expected values are what Icarus Verilog 13.0 computes for the same
//! source.

use super::*;
use rspice_veriloga::canonical_ir::digital_eval::{MAX_CALL_DEPTH, start_with_limit};
use rspice_veriloga::device::VerilogADevice;

/// A task that suspends keeps its caller's frame: the suspension resumes
/// inside the task, and its outputs copy back only when it ends (section
/// 10.2.2). A static task's variables are signals; an automatic one's live in
/// the activation's frame.
#[test]
fn a_task_suspends_inside_its_body_and_copies_its_outputs_back_at_the_end() {
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 reg [7:0] a, b;\n\
         \x20 task t(input [7:0] v, output [7:0] o);\n\
         \x20   reg [7:0] x;\n\
         \x20   begin x = v + 1; o = x; #5 o = x + 1; end\n\
         \x20 endtask\n\
         \x20 task automatic u(input [7:0] v, output [7:0] o);\n\
         \x20   begin #1 o = v * 2; end\n\
         \x20 endtask\n\
         \x20 initial begin a = 0; t(8'd3, a); u(a, b); end\n\
         endmodule\n",
    );
    let suspension = expect_suspended(harness.run());
    assert!(matches!(suspension.wait(), DigitalWaitRequest::Delay(_)));
    let state = suspension.resume_state();
    let routine = state.routine().expect("suspended inside a task");
    assert_eq!(harness.plan.routines[routine.index()].name, "t");
    assert_eq!(state.callers().len(), 1, "the process frame waits below it");
    assert_eq!(
        harness.get("t.x"),
        "00000100",
        "a static variable is a signal"
    );
    assert_eq!(harness.get("a"), "00000000", "nothing copied back yet");

    let suspension = expect_suspended(harness.resume(0, state));
    let state = suspension.resume_state();
    let routine = state.routine().expect("suspended inside the second task");
    assert!(harness.plan.routines[routine.index()].automatic);
    assert_eq!(state.slots().len(), 2, "v and o live in the frame");
    assert_eq!(harness.get("a"), "00000101", "t's output copied back");

    expect_finished(harness.resume(0, state));
    assert_eq!(harness.get("b"), "00001010");
}

fn checkpoint_round_trip(
    plan: &CanonicalDigitalPlan,
    state: &DigitalResumeState,
    edit: impl FnOnce(&mut serde_json::Value),
) -> DigitalResumeState {
    use rspice_veriloga::canonical_ir::digital_eval::checkpoint::{
        DigitalCheckpointLimits, DigitalCheckpointReader, DigitalResumeCheckpoint,
    };
    let mut image = serde_json::to_value(DigitalResumeCheckpoint::capture(state)).unwrap();
    edit(&mut image);
    let image: DigitalResumeCheckpoint = serde_json::from_value(image).unwrap();
    DigitalCheckpointReader::new(plan, DigitalCheckpointLimits::default())
        .unwrap()
        .restore_thread_resume(&image, false)
        .unwrap()
}

/// A continuation suspended two task frames deep, with an automatic frame's
/// slots, survives a checkpoint; a version 1 image of a process frame reads
/// as a frame with no routine.
#[test]
fn a_checkpoint_keeps_the_task_frames_of_a_suspended_process() {
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 integer r;\n\
         \x20 task automatic inner(input integer v, output integer o);\n\
         \x20   integer w;\n\
         \x20   begin w = v + 1; #2 o = w * 10; end\n\
         \x20 endtask\n\
         \x20 task outer(output integer o);\n\
         \x20   integer t;\n\
         \x20   begin inner(4, t); #1 o = t + 1; end\n\
         \x20 endtask\n\
         \x20 initial begin #1 outer(r); end\n\
         endmodule\n",
    );
    let first = expect_suspended(harness.run());
    let restored = checkpoint_round_trip(&harness.plan, first.resume_state(), |image| {
        image["header"]["version"] = serde_json::json!(1);
    });
    assert_eq!(&restored, first.resume_state(), "a version 1 process frame");
    let inside = expect_suspended(harness.resume(0, &restored));
    assert_eq!(inside.resume_state().callers().len(), 2);
    let restored = checkpoint_round_trip(&harness.plan, inside.resume_state(), |_| {});
    assert_eq!(&restored, inside.resume_state());
    let next = expect_suspended(harness.resume(0, &restored));
    expect_finished(harness.resume(0, next.resume_state()));
    assert_eq!(harness.get("r"), format!("{:032b}", 51));
}

/// `fork` hands the kernel one start state per branch, in source order, and
/// the state that resumes at the join (section 9.8.2). A
/// branch runs in the forking task's frame and ends at its own end; the join
/// keeps the process frame below the task.
#[test]
fn a_fork_hands_the_kernel_its_branches_in_source_order_and_its_join() {
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 reg [7:0] a, b, c;\n\
         \x20 task t; fork a = 1; b = 2; join endtask\n\
         \x20 initial begin a = 0; b = 0; t; c = a + b; end\n\
         endmodule\n",
    );
    let DigitalProcessOutcome::Forked(fork) = harness.run() else {
        panic!("expected the process to fork");
    };
    let [first, second] = fork.branches() else {
        panic!("one start state per branch");
    };
    assert_eq!(
        fork.join().callers().len(),
        1,
        "the process frame waits below"
    );
    for branch in [first, second] {
        let routine = branch.routine().expect("a branch runs in the task's frame");
        assert_eq!(harness.plan.routines[routine.index()].name, "t");
        assert!(
            branch.callers().is_empty(),
            "a branch's end ends its thread"
        );
    }
    expect_finished(harness.resume(0, first));
    assert_eq!(
        (harness.get("a"), harness.get("b")),
        ("00000001".into(), "00000000".into())
    );
    expect_finished(harness.resume(0, second));
    assert_eq!(harness.get("b"), "00000010");
    expect_finished(harness.resume(0, fork.join()));
    assert_eq!(harness.get("c"), "00000011");
}

/// A `disable` of a named block another process waits in names the block's
/// scope. The waiting thread unwinds to where it stands and, resumed, leaves
/// the block at once, skipping the rest of it; the disabling thread is not
/// inside the block and goes on (section 10.3).
#[test]
fn a_disabled_block_is_left_from_where_its_thread_waits() {
    use rspice_veriloga::canonical_ir::cfg::DigitalDisableTarget;
    use rspice_veriloga::canonical_ir::digital_eval::DigitalUnwind;
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 reg [7:0] a, b;\n\
         \x20 initial begin begin : blk a = 1; #10 a = 2; end b = 3; end\n\
         \x20 initial #5 disable blk;\n\
         endmodule\n",
    );
    let waiting = expect_suspended(harness.start(0));
    let delay = expect_suspended(harness.start(1));
    let DigitalProcessOutcome::Disabling(disable) = harness.resume(1, delay.resume_state()) else {
        panic!("expected the second process to disable");
    };
    let DigitalDisableTarget::Block(scope) = disable.target() else {
        panic!("`blk` is a named block");
    };
    assert_eq!(harness.plan.scopes[scope.index()].path, "top.blk");
    assert_eq!(
        disable
            .resume_state()
            .unwind(&harness.plan, disable.target(), true),
        DigitalUnwind::Untouched
    );
    let DigitalUnwind::Resume(unwound) =
        waiting
            .resume_state()
            .unwind(&harness.plan, disable.target(), false)
    else {
        panic!("the waiting process is inside the block");
    };
    assert_eq!(unwound.unwinding(), Some(scope));
    expect_finished(harness.resume(0, &unwound));
    assert_eq!(
        (harness.get("a"), harness.get("b")),
        ("00000001".into(), "00000011".into())
    );
    expect_finished(harness.resume(1, disable.resume_state()));
}

/// Automatic functions recurse (section 10.4.1); a static function's local
/// keeps its value between calls; recursion without end is the named error
/// rather than a host stack overflow.
#[test]
fn functions_recurse_keep_static_state_and_bound_their_depth() {
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 integer f, c;\n\
         \x20 function automatic integer fact(input integer k);\n\
         \x20   if (k <= 1) fact = 1; else fact = k * fact(k - 1);\n\
         \x20 endfunction\n\
         \x20 function integer count(input integer step);\n\
         \x20   integer total;\n\
         \x20   begin if (step == 0) total = 0; else total = total + step; count = total; end\n\
         \x20 endfunction\n\
         \x20 initial begin f = fact(10); c = count(0); c = count(2); c = count(5); end\n\
         endmodule\n",
    );
    expect_finished(harness.run());
    assert_eq!(harness.get("f"), format!("{:032b}", 3_628_800));
    assert_eq!(harness.get("c"), format!("{:032b}", 7));

    let harness = Harness::from_source(
        "module top;\n\
         \x20 integer f;\n\
         \x20 function automatic integer down(input integer k);\n\
         \x20   down = down(k + 1);\n\
         \x20 endfunction\n\
         \x20 initial f = down(0);\n\
         endmodule\n",
    );
    let mut store = harness.store;
    let error = start_with_limit(
        &harness.plan,
        &harness.plan.processes[0],
        &mut store,
        4 * MAX_CALL_DEPTH,
    )
    .expect_err("unbounded recursion is refused");
    assert_eq!(error, DigitalEvalError::CallDepth);
}

/// A parameter and a range call functions of their module at elaboration
/// (section 10.4.5): a static one with a loop and an automatic recursive one
/// that reads the first one's result. A constant function that reads a
/// signal is refused for that, as Icarus refuses it.
#[test]
fn constant_functions_fold_parameters_and_ranges() {
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 parameter N = 37;\n\
         \x20 function integer clog2(input integer v);\n\
         \x20   integer k;\n\
         \x20   begin k = v - 1; for (clog2 = 0; k > 0; clog2 = clog2 + 1) k = k >> 1; end\n\
         \x20 endfunction\n\
         \x20 function automatic integer fact(input integer n);\n\
         \x20   fact = (n > 1) ? n * fact(n - 1) : 1;\n\
         \x20 endfunction\n\
         \x20 localparam B = clog2(N);\n\
         \x20 localparam F = fact(B);\n\
         \x20 reg [B-1:0] r;\n\
         \x20 integer f;\n\
         \x20 initial begin r = ~0; f = F; end\n\
         endmodule\n",
    );
    expect_finished(harness.run());
    assert_eq!(harness.get("r"), "111111");
    assert_eq!(harness.get("f"), format!("{:032b}", 720));

    let error = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(
            "module top;\n\
             \x20 reg [3:0] s;\n\
             \x20 function integer peek(input integer v);\n\
             \x20   peek = v + s;\n\
             \x20 endfunction\n\
             \x20 localparam P = peek(1);\n\
             \x20 integer q;\n\
             \x20 initial q = P;\n\
             endmodule\n",
        )
        .expect_err("a constant function may not read a signal")
        .to_string();
    assert!(error.contains("Parameter `P`"), "{error}");
    assert!(!error.contains("Internal error"), "{error}");
}

/// A function whose body is one right-nested `?:` chain of `arms` arms over
/// its argument, `s == i ? i + 7 : ...`, ending in `-1`; and a module that
/// calls it at every `stride`-th arm and the last, at run time, and folds it
/// in constant expressions.
fn conditional_chain_module(arms: usize, stride: usize) -> String {
    let chain = |on: &str| {
        (0..arms)
            .map(|i| format!("{on} == {i} ? {} : ", i + 7))
            .collect::<String>()
    };
    let (body, folded, last) = (chain("s"), chain("K"), arms - 1);
    format!(
        "module top;\n\
         \x20 parameter K = {last};\n\
         \x20 function integer select(input integer s);\n\
         \x20   select = {body}-1;\n\
         \x20 endfunction\n\
         \x20 localparam integer FOLDED = {folded}-1;\n\
         \x20 localparam integer CONSTANT = select(K);\n\
         \x20 integer s, misses, last, past, folded, constant;\n\
         \x20 initial begin\n\
         \x20   misses = 0;\n\
         \x20   for (s = 0; s < {arms}; s = s + {stride})\n\
         \x20     if (select(s) != s + 7) misses = misses + 1;\n\
         \x20   last = select({last}); past = select({arms});\n\
         \x20   folded = FOLDED; constant = CONSTANT;\n\
         \x20 end\n\
         endmodule\n"
    )
}

/// A right-nested `?:` chain is the else-if shape generated multiplexers and
/// decoders are written in, and has no length limit (ivtest's `br_gh330` is a
/// 512-arm chain in a function), from a caller with a 1 MiB stack.
///
/// Every arm of the 512-arm chain is selected once. Selecting arm `i` walks
/// `i` conditions, so selecting every arm of the 10,000-arm chain is fifty
/// million interpreter steps; it selects every 97th arm and the last instead.
/// Both fold in a parameter and in a constant function call.
#[test]
fn a_conditional_chain_of_any_length_selects_each_arm() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            for (arms, stride) in [(512, 1), (10_000, 97)] {
                let source = conditional_chain_module(arms, stride);
                let mut harness = Harness::from_source(&source);
                expect_finished(harness.run());
                let integer = |value: i64| format!("{:032b}", value as i32);
                assert_eq!(harness.get("misses"), integer(0), "{arms} arms");
                assert_eq!(harness.get("last"), integer(arms as i64 + 6), "{arms}");
                assert_eq!(harness.get("past"), integer(-1), "{arms} arms");
                assert_eq!(harness.get("folded"), integer(arms as i64 + 6), "{arms}");
                assert_eq!(harness.get("constant"), integer(arms as i64 + 6), "{arms}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// `$clog2` (IEEE 1364-2005 section 17.11.1) is a constant system function:
/// legal in a parameter, a localparam, a range and a generate condition of a
/// digital module, where it gives the ceiling of the base-two logarithm, and
/// zero for zero and one. ivtest's `pr2139593` is the parameter case; before,
/// the analog-code refusal ("system function '$clog2' is not supported in
/// analog code") fired on each declaration.
#[test]
fn clog2_is_a_constant_in_parameters_ranges_and_generate_conditions() {
    let mut harness = Harness::from_source(
        "module top;\n\
         \x20 parameter Z = 256;\n\
         \x20 parameter integer P0 = $clog2(0), P1 = $clog2(1), P2 = $clog2(2);\n\
         \x20 parameter integer PK = $clog2(1024), PK1 = $clog2(1025);\n\
         \x20 localparam integer L64 = $clog2(64'h8000_0000_0000_0001);\n\
         \x20 localparam integer LZ = $clog2(Z);\n\
         \x20 reg [$clog2(Z)-1:0] r;\n\
         \x20 integer p0, p1, p2, pk, pk1, l64, lz, g;\n\
         \x20 generate if ($clog2(Z) == 8) begin : on\n\
         \x20   initial begin\n\
         \x20     g = 1; p0 = P0; p1 = P1; p2 = P2; pk = PK; pk1 = PK1;\n\
         \x20     l64 = L64; lz = LZ; r = ~0;\n\
         \x20   end\n\
         \x20 end else begin : off\n\
         \x20   initial g = 0;\n\
         \x20 end endgenerate\n\
         endmodule\n",
    );
    expect_finished(harness.run());
    let integer = |value: i32| format!("{value:032b}");
    for (name, value) in [
        ("g", 1),
        ("p0", 0),
        ("p1", 0),
        ("p2", 1),
        ("pk", 10),
        ("pk1", 11),
        ("l64", 64),
        ("lz", 8),
    ] {
        assert_eq!(harness.get(name), integer(value), "{name}");
    }
    assert_eq!(harness.get("r"), "11111111");
}

/// A localparam is a constant expression wherever it is declared, so a module
/// with an analog block takes `$clog2` in one too, and a range sized by it
/// gets the LRM width: `$clog2(1000)` is 10. Before, the analog prologue that
/// computes the same localparam refused it ("system function '$clog2' is not
/// supported in analog code").
#[test]
fn clog2_is_a_constant_in_a_module_with_an_analog_block() {
    let section = "  parameter integer N = 1000;\n\
                   \x20 localparam integer W = $clog2(N);\n\
                   \x20 localparam integer W64 = $clog2(64'h8000_0000_0000_0001);\n\
                   \x20 reg [W-1:0] r;\n\
                   \x20 integer w, w64;\n\
                   \x20 initial begin w = W; w64 = W64; r = ~0; end\n";
    let mut harness = Harness::new(section);
    expect_finished(harness.run());
    assert_eq!(harness.get("w"), format!("{:032b}", 10));
    assert_eq!(harness.get("w64"), format!("{:032b}", 64));
    assert_eq!(harness.get("r"), "1111111111");
    // The mixed route compiles the analog half beside the digital plan.
    VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    })
    .compile_runtime(&digital_module(section), None)
    .unwrap_or_else(|error| panic!("{error}"));
}

/// The analog prologue computes a parameter default or localparam that calls
/// a constant system function again whenever a parameter it depends on
/// changes: `$clog2` exactly, its operand read as the unsigned 32 bits it
/// holds (IEEE 1364-2005 section 17.11.1), and the section 17.11.2 math
/// functions as the analog math functions of the same meaning.
#[test]
fn clog2_in_a_declaration_is_computed_for_analog_code() {
    let report = VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(
            "module m(p, n); inout p, n; electrical p, n;\n\
             \x20 parameter integer N = 1000;\n\
             \x20 parameter integer P = $clog2(N / 2);\n\
             \x20 localparam integer W = $clog2(N), L = $clog2(64'h8000_0000_0000_0001);\n\
             \x20 localparam real S = $sqrt(16.0) + $log10(100.0);\n\
             \x20 analog I(p, n) <+ (W + 100 * P + 10000 * L + S) * V(p, n);\n\
             endmodule\n",
            None,
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let clog2 = |n: i32| 32 - (n as u32).saturating_sub(1).leading_zeros();
    let device = |canonical: bool| {
        let model = report.model.clone();
        if canonical {
            VerilogADevice::try_new_with_canonical_ir("X", model, &report.canonical_ir, &[1, 0])
        } else {
            VerilogADevice::try_new("B", model, &[1, 0])
        }
    };
    // The production device, and the bytecode one where its backend exists.
    let mut devices = vec![device(true).unwrap()];
    devices.extend(device(false).ok());
    for mut device in devices {
        for n in [
            1000,
            0,
            1,
            2,
            3,
            4,
            5,
            1024,
            1025,
            1 << 30,
            (1 << 30) + 1,
            i32::MAX,
            -1,
            -1000,
            i32::MIN + 1,
            i32::MIN,
        ] {
            device.try_set_parameter("N", f64::from(n)).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            device.try_begin_analysis(0).unwrap();
            device.update_voltages(&[1.0]);
            let expected = f64::from(clog2(n) + 100 * clog2(n / 2) + 10_000 * 64) + 6.0;
            let current = device.try_evaluate().unwrap();
            assert!(
                current.len() == 1 && (current[0] - expected).abs() < 1e-9,
                "N = {n}: {current:?}, expected {expected}"
            );
        }
    }
}

/// `$log10` in a declaration is the base-10 logarithm in analog code too: a
/// parameter operand keeps it from folding, so the device route computes it
/// whenever the parameter changes.
#[test]
fn log10_of_a_parameter_in_a_declaration_is_base_10_in_analog_code() {
    let report = VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(
            "module m(p, n); inout p, n; electrical p, n;\n\
             \x20 parameter real P = 1000.0;\n\
             \x20 localparam real L = $log10(P);\n\
             \x20 analog I(p, n) <+ L * V(p, n);\n\
             endmodule\n",
            None,
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let device = |canonical: bool| {
        let model = report.model.clone();
        if canonical {
            VerilogADevice::try_new_with_canonical_ir("X", model, &report.canonical_ir, &[1, 0])
        } else {
            VerilogADevice::try_new("B", model, &[1, 0])
        }
    };
    // The production device, and the bytecode one where its backend exists.
    let mut devices = vec![device(true).unwrap()];
    devices.extend(device(false).ok());
    for mut device in devices {
        for (p, expected) in [(1000.0, 3.0), (100.0, 2.0), (1000.0, 3.0)] {
            device.try_set_parameter("P", p).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            device.try_begin_analysis(0).unwrap();
            device.update_voltages(&[1.0]);
            let current = device.try_evaluate().unwrap();
            assert_eq!(current, [expected], "P = {p}");
        }
    }
}

#[test]
fn executable_clog2_preserves_constant_width_and_signed_integral_arguments() {
    for (operand, answer) in [
        ("4", 2.),
        ("W", 1.),
        ("8'shff", 8.),
        ("64'h8000_0000_0000_0001", 64.),
        ("64'h8000_0000_0000_0000", 63.),
    ] {
        let report = VerilogACompiler::default()
            .compile_runtime(
                &format!(
                    "module m(p,n); inout p,n; electrical p,n;
             localparam integer W=$clog2(4);
             analog I(p,n)<+$clog2({operand})*V(p,n); endmodule"
                ),
                None,
            )
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.update_voltages(&[1.]);
        assert_eq!(device.try_evaluate().unwrap()[0], answer, "{operand}");
    }
}

#[test]
fn ordinary_real_operands_preserve_tags_supplied_by_the_host() {
    use rspice_veriloga_runtime::real_net::RealSlot;
    // No macros, bit conversions or four-state nets hint at these tags.
    // The same compiled routine sees numeric values and both states.
    let mut harness = Harness::from_source(
        r#"
module dut;
 wreal w;
 real neg, added;
 reg [2:0] q;
 function real add_one(input real v);
   add_one = v + 1.0;
 endfunction
 always @(w) begin
   q = {w==w, w!=w, w<0.0};
   neg = -w;
   added = add_one(w);
 end
endmodule"#,
    );
    let mut state = expect_suspended(harness.start(0)).into_parts().1;
    for (value, expected) in [
        (RealSlot::Z.to_abi(), "10x"),
        (-1.5, "101"),
        (RealSlot::X.to_abi(), "10x"),
        (f64::NAN, "010"),
        (0.0, "100"),
    ] {
        harness.set_real("w", value);
        state = expect_suspended(harness.resume(0, &state)).into_parts().1;
        assert_eq!(harness.get("q"), expected);
        for (name, numeric) in [("neg", -value), ("added", value + 1.0)] {
            let answer = RealSlot::from_abi(harness.get_real(name));
            if RealSlot::from_abi(value).state().is_some() {
                assert_eq!(answer, RealSlot::X, "{name}");
            } else if value.is_nan() {
                assert!(answer.state().is_none() && answer.to_abi().is_nan());
            } else {
                assert_eq!(answer, RealSlot::from_abi(numeric), "{name}");
            }
        }
    }
}

#[test]
fn wreal4state_tag_comparisons_use_value_equality() {
    use rspice_veriloga_runtime::real_net::RealSlot;
    let mut harness = Harness::from_source(
        r#"
module dut;
 wreal4state w;
 reg [5:0] q;
 always @(w) q={w==`wrealZState, w!=`wrealZState, w==`wrealXState, w!=`wrealXState, w==1.5, w!=1.5};
endmodule"#,
    );
    let mut state = expect_suspended(harness.start(0)).into_parts().1;
    for (value, expected) in [
        (RealSlot::Z.to_abi(), "100101"),
        (RealSlot::X.to_abi(), "011001"),
        (1.5, "010110"),
        (-1., "010101"),
    ] {
        harness.set_real("w", value);
        state = expect_suspended(harness.resume(0, &state)).into_parts().1;
        assert_eq!(harness.get("q"), expected);
    }
    for op in ["===", "!=="] {
        let source =
            format!("module dut; wreal4state w; reg q; always @(w) q=w{op}`wrealXState; endmodule");
        let error = VerilogACompiler::default()
            .compile_canonical_ir_module(&source, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(op) && error.contains("== or !="), "{error}");
    }
}

#[test]
fn analog_event_calls_observe_transitive_inputs_without_mutating_static_storage() {
    let mut h = Harness::from_source(
        "module top(p); inout p; electrical p;
         reg [3:0] data; reg idx, idle; real count;
         function select_bit(input [1:0] pair);
           begin if (idx) select_bit=pair[1]; else select_bit=pair[0]; end
         endfunction
         function automatic sample(input enabled);
           reg tmp; begin tmp=select_bit(data[2:1]); sample=enabled ? tmp : 0; end
         endfunction
         initial begin data=0; idx=0; idle=0; end
         analog begin
           @(sample(1'b1)) count=count+1;
           @(posedge sample(1'b1)) count=count+1;
           V(p)<+count;
         end endmodule",
    );
    let [event] = h.plan.analog_event_expressions.as_slice() else {
        panic!("identical operands should have one observation");
    };
    assert_eq!(event.slots.len(), 2);
    assert_eq!(
        event.value.dependencies,
        [h.signal("data"), h.signal("idx")]
    );
    let mut scratch = DigitalEvaluatorScratch::default();
    for (data, idx, expected) in [
        ("0100", "0", "0"),
        ("0100", "1", "1"),
        ("0z00", "1", "z"),
        ("0xx0", "0", "x"),
    ] {
        h.set("data", data);
        h.set("idx", idx);
        let before = h.store.values.clone();
        let observed = DigitalEvaluator::new(&h.plan)
            .analog_event(&h.plan, 0, &mut h.store, &mut scratch)
            .unwrap();
        assert_eq!(observed, DigitalScalar::FourState(parse_value(expected)));
        assert_eq!(h.store.values, before);
    }
    let mut copy: CanonicalDigitalPlan =
        serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    copy.validate().unwrap();
    copy.analog_event_expressions[0].value.dependencies.clear();
    assert!(copy.validate().is_err(), "dependencies must be revalidated");
}

#[test]
fn analog_event_calls_refuse_recursion_side_effects_and_hidden_state() {
    for (declaration, reason) in [
        (
            "function f(input a); f = a ? f(1'b0) : a; endfunction",
            "recurs",
        ),
        (
            "function automatic f(input a); begin other=a; f=a; end endfunction",
            "pure",
        ),
        (
            "function automatic f(input a); begin $display(a); f=a; end endfunction",
            "pure",
        ),
        (
            "function f(input a); reg hold; begin if(a) hold=1; f=hold; end endfunction",
            "static",
        ),
        ("function f(input a); if(a) f=0; endfunction", "static"),
        ("function f(input a); f=a ^ f; endfunction", "static"),
    ] {
        let source = format!(
            "module top(p); inout p; electrical p;
        reg data,other; real count; {declaration}
        initial begin data=0; other=0; end
        analog begin @(f(data)) count=count+1; V(p)<+count; end endmodule"
        );
        let err = VerilogACompiler::default()
            .compile_canonical_ir_module(&source, None)
            .expect_err(declaration)
            .to_string();
        assert!(
            err.contains(reason) && err.to_ascii_lowercase().contains("event"),
            "{declaration}: {err}"
        );
    }
}

#[test]
fn analog_event_calls_resolve_child_functions_after_hierarchy_binding() {
    let mut h = Harness::from_module(
        "module sensor;
           reg [1:0] data;
           function automatic live(input i); live = data[i]; endfunction
           initial data=0;
         endmodule
         module top(p); inout p; electrical p;
           sensor a(); sensor b(); real count;
           analog begin @(a.live(1'b0)) count=count+1; V(p)<+count; end
         endmodule",
        Some("top"),
    );
    assert_eq!(
        h.plan.analog_event_expressions[0].value.dependencies,
        [h.signal("a.data")]
    );
    h.set("a.data", "01");
    let value = DigitalEvaluator::new(&h.plan)
        .analog_event(
            &h.plan,
            0,
            &mut h.store,
            &mut DigitalEvaluatorScratch::default(),
        )
        .unwrap();
    assert_eq!(value, DigitalScalar::FourState(parse_value("1")));
}

#[test]
fn analog_event_calls_track_discrete_real_values_and_guarded_inputs() {
    let mut h = Harness::from_source(
        "module top(p); inout p; electrical p;
         reg enable; real level, count;
         function automatic real observe(input flag);
           if(flag) observe=level; else observe=0.5;
         endfunction
         initial begin enable=0; level=0; end
         analog begin @(observe(enable)) count=count+1; V(p)<+count; end endmodule",
    );
    let inputs = &h.plan.analog_event_expressions[0].value.dependencies;
    assert_eq!(inputs.len(), 2);
    assert!(inputs.contains(&h.signal("level")) && inputs.contains(&h.signal("enable")));
    let mut scratch = DigitalEvaluatorScratch::default();
    for (enable, expected) in [("0", 0.5), ("1", 1.25)] {
        h.set("enable", enable);
        h.set_real("level", 1.25);
        assert_eq!(
            DigitalEvaluator::new(&h.plan)
                .analog_event(&h.plan, 0, &mut h.store, &mut scratch)
                .unwrap(),
            DigitalScalar::Real(expected)
        );
    }
}

#[test]
fn analog_events_reject_clock_reads_even_without_a_direct_call() {
    for operand in ["$time ^ data", "sample($time ^ data)", "clocked(data)"] {
        let source = format!(
            "module top(p); inout p; electrical p; reg data; real count;
            function automatic sample(input i); sample=i; endfunction
            function automatic clocked(input i); clocked=i ^ $time; endfunction
            initial data=0;
            analog begin @({operand}) count=count+1; V(p)<+count; end
        endmodule"
        );
        let error = VerilogACompiler::default()
            .compile_canonical_ir_module(&source, None)
            .expect_err(operand)
            .to_string();
        assert!(
            error.to_ascii_lowercase().contains("event") && error.contains("host state"),
            "{operand}: {error}"
        );
    }
}
