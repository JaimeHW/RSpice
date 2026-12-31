//! IEEE 1800-2017 sections 9.2.2.2 and 9.2.2.3.

use super::*;
use rspice_veriloga::ast::SourceLanguage;
use rspice_veriloga::canonical_ir::digital::DigitalSensitivityTerm;
use rspice_veriloga::canonical_ir::digital_eval::checkpoint::*;

fn fixture(body: &str) -> Harness {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let unit = compiler
        .prepare_testbench_roots(
            &[("dut.sv".into(), format!("module dut; {body} endmodule"))],
            SourceLanguage::Verilog2005,
            None,
        )
        .unwrap();
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let mut h = Harness::from_plan(unit.compile(Some("dut")).unwrap().digital);
    for (i, signal) in h.plan.signals.iter().enumerate() {
        match &signal.initial_value {
            Some(DigitalInitialValue::FourState(value)) => h.store.values[i] = value.clone(),
            Some(DigitalInitialValue::Real(value)) => h.store.reals[i] = *value,
            None if signal.kind.is_two_state() => {
                h.store.values[i] = FourStateValue::from_u64(signal.width, 0)
            }
            None => {}
        }
    }
    h
}

fn event(stop: &DigitalSuspension) -> &[DigitalSensitivityTerm] {
    let DigitalWaitRequest::Event(terms) = stop.wait() else {
        panic!("expected an event wait")
    };
    terms
}

#[test]
fn constant_body_runs_once_then_parks_and_remains_parked_after_transport() {
    let mut h = fixture("logic a, b; always_comb a=1; always @* b=1;");
    let stop = expect_suspended(h.start(0));
    let legacy = expect_suspended(h.start(1));
    assert_eq!((h.get("a"), h.get("b")), ("1".into(), "x".into()));
    assert!(event(&stop).is_empty() && event(&legacy).is_empty());
    let wait = DigitalWaitCheckpoint::capture(&h.plan, stop.wait());
    let bytes = serde_json::to_vec(&wait).unwrap();
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    assert_eq!(
        reader
            .restore_wait(&serde_json::from_slice(&bytes).unwrap())
            .unwrap(),
        *stop.wait()
    );
    reader
        .restore_thread_resume(
            &DigitalResumeCheckpoint::capture(stop.resume_state()),
            false,
        )
        .unwrap();
}

#[test]
fn enum_step_subscriptions_follow_only_evaluated_inputs() {
    let mut h = fixture(
        "typedef enum logic [2:0] {A=1,B=5,C=2} t;
         t a,b,q; logic [1:0] n,unused; logic [3:0] width;
         always_comb begin q = a.next(n); width = $bits(b.prev(unused)); end",
    );
    h.set("a", "101");
    h.set("n", "01");
    let first = expect_suspended(h.run());
    assert_eq!(h.get("q"), "010");
    assert_eq!(h.get("width"), "0011");
    let subscriptions = event(&first);
    assert_eq!(subscriptions.len(), 2);
    for name in ["a", "n"] {
        assert!(subscriptions.contains(&DigitalSensitivityTerm::whole(h.signal(name), None)));
    }
    h.set("n", "10");
    let again = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(event(&first), event(&again));
    assert_eq!(h.get("q"), "001");
}

#[test]
fn enum_array_steps_use_one_index_and_the_selected_elements_default_state() {
    let mut h = fixture(
        "typedef enum logic [2:0] {A=1,B=5,C=2} t;
         typedef enum bit [2:0] {X=0,Y=7,Z=5} u;
         typedef t entries[-1:1];
         entries a; t result,copied; u mem[2];
         int calls=0;
         logic [1:0] idx;
         logic [2:0] outside,unknown,converted;
         function automatic int pick(); calls++; return -1; endfunction
         initial begin
             a[-1]=B; result=a[pick()].next(); copied=a[-1];
             outside=a[2].prev(); idx='x;
             unknown=a[idx].next(); converted=mem[idx].prev();
         end",
    );
    assert!(matches!(h.run(), DigitalProcessOutcome::Finished));
    assert_eq!(h.get("calls"), format!("{:032b}", 1));
    assert_eq!(h.get("result"), "010");
    assert_eq!(h.get("copied"), "101");
    assert_eq!(h.get("outside"), "xxx");
    assert_eq!(h.get("unknown"), "xxx");
    assert_eq!(h.get("converted"), "101");
}

#[test]
fn enum_step_count_executes_once_except_in_an_unevaluated_query() {
    let mut h = fixture(
        "typedef enum bit [2:0] {A=3,B=7,C=0} t;
         t a,b; int calls=0; logic [3:0] width;
         function automatic int n(); calls=calls+1; return 2; endfunction
         initial begin a=C; b=a.next(n()); width=$bits(a.prev(n())); end",
    );
    assert!(matches!(h.run(), DigitalProcessOutcome::Finished));
    assert_eq!(h.get("b"), "111");
    assert_eq!(h.get("width"), "0011");
    assert_eq!(h.get("calls"), format!("{:032b}", 1));
}

#[test]
fn implicit_processes_do_not_wake_on_startup_only_reads() {
    let mut h = fixture(
        "logic x=0,y=1,z=1,comb,held;
         logic [7:0] visits;
         function automatic logic sample(); return x; endfunction
         function automatic logic inner(); return z; endfunction
         function automatic logic live(); return inner(); endfunction
         always_comb begin : captured
             static logic saved=x;
             static logic nested=x ? y : sample();
             bit [7:0] count;
             count++;
             visits=count+saved+nested;
         end
         always_comb begin : mixed
             static logic saved=sample();
             const automatic logic current=y;
             comb=current^saved^live();
         end
         always_latch begin : latch
             static logic saved=x && sample();
             if(y) held=saved^z;
         end",
    );
    let parked = expect_suspended(h.start(0));
    assert_eq!(h.get("visits"), "00000001");
    assert!(event(&parked).is_empty());
    let first = expect_suspended(h.start(1));
    let latch = expect_suspended(h.start(2));
    let expected = [
        DigitalSensitivityTerm::whole(h.signal("y"), None),
        DigitalSensitivityTerm::whole(h.signal("z"), None),
    ];
    assert_eq!(event(&first), expected);
    assert_eq!(event(&latch), expected);
    assert_eq!(h.get("comb"), "0");
    assert_eq!(h.get("held"), "1");
    h.set("x", "1");
    h.set("z", "0");
    expect_suspended(h.resume(1, first.resume_state()));
    expect_suspended(h.resume(2, latch.resume_state()));
    assert_eq!(h.get("comb"), "1");
    assert_eq!(h.get("held"), "0");
    h.plan.validate().unwrap();
}

#[test]
fn static_initialization_is_a_one_time_boundary_only_for_declared_initializers() {
    use rspice_veriloga::canonical_ir::{CfgTerminator, DigitalWait};

    let mut h = fixture(
        "bit x; logic automatic_read; logic [3:0] out;
         always_comb begin static bit [3:0] count=x; count++; out=count+x; end
         always_comb begin const automatic bit current=x; automatic_read=current; end
         initial begin logic uninitialized; uninitialized=x; end",
    );
    let plan = &h.plan;
    assert!(plan.processes[0].startup_resume().is_some());
    assert!(
        plan.processes[1..]
            .iter()
            .all(|p| p.startup_resume().is_none())
    );
    let mut broken = plan.clone();
    let function = &mut broken.processes[0].function;
    for block in &mut function.blocks {
        if let CfgTerminator::Wait {
            wait: DigitalWait::Startup,
            resume,
            ..
        } = &mut block.terminator
        {
            *resume = function.entry;
        }
    }
    assert!(broken.locate_sources(|_| None).is_err());

    // Isolated evaluation runs directly through the boundary. The next
    // input change resumes the loop with its mutated static variable.
    let first = expect_suspended(h.start(0));
    assert_eq!(h.get("out"), "0001");
    h.set("x", "1");
    expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(h.get("out"), "0011");
}

#[test]
fn writes_are_excluded_even_before_the_first_assignment() {
    let mut h = fixture("logic a,b,c; always_comb begin c=b; b=a; end");
    h.set("a", "1");
    let first = expect_suspended(h.run());
    assert_eq!(h.get("b"), "1");
    assert_eq!(h.get("c"), "x");
    assert_eq!(
        event(&first),
        [DigitalSensitivityTerm::whole(h.signal("a"), None)]
    );
    h.set("a", "0");
    let second = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(event(&first), event(&second));
    assert_eq!(h.get("b"), "0");
    assert_eq!(h.get("c"), "1");
}

#[test]
fn latch_evaluates_initial_enable_then_holds_until_enabled_again() {
    let mut h = fixture("logic d,en,q; always_latch if (en) q=d;");
    h.set("en", "1");
    h.set("d", "0");
    let open = expect_suspended(h.run());
    assert_eq!(h.get("q"), "0");
    assert_eq!(event(&open).len(), 2);
    h.set("en", "0");
    let closed = expect_suspended(h.resume(0, open.resume_state()));
    h.set("d", "1");
    let held = expect_suspended(h.resume(0, closed.resume_state()));
    assert_eq!(h.get("q"), "0");
    h.set("en", "1");
    expect_suspended(h.resume(0, held.resume_state()));
    assert_eq!(h.get("q"), "1");
}

#[test]
fn nested_function_nonlocal_reads_include_indices_and_exclude_private_storage() {
    for lifetime in ["", "automatic"] {
        let mut h = fixture(&format!(
            r#"
        logic [64:0] bus;
        logic [3:0] mask;
        logic [1:0] idx;
        logic d,y;
        function {lifetime} inner(input logic arg);
            logic tmp;
            begin tmp = arg & mask[idx]; inner = tmp; end
        endfunction
        function {lifetime} outer(input logic arg);
            outer = inner(arg) ^ bus[33];
        endfunction
        always_comb begin : work
            logic local_value;
            local_value = outer(d);
            y = local_value;
        end
        "#
        ));
        h.set("d", "1");
        h.set("mask", "0100");
        h.set("idx", "10");
        h.set("bus", &"0".repeat(65));
        let stop = expect_suspended(h.run());
        assert_eq!(h.get("y"), "1");
        let terms = event(&stop);
        assert_eq!(terms.len(), 4, "{lifetime} {terms:?}");
        for name in ["idx", "mask", "d"] {
            assert!(terms.contains(&DigitalSensitivityTerm::whole(h.signal(name), None)));
        }
        assert!(terms.contains(&DigitalSensitivityTerm {
            signal: h.signal("bus"),
            edge: None,
            bits: Some((33, 34))
        }));
        h.set("idx", "00");
        expect_suspended(h.resume(0, stop.resume_state()));
        assert_eq!(h.get("y"), "0");
    }
}

#[test]
fn narrowing_a_value_does_not_narrow_the_read_that_supplied_it() {
    for (expr, high) in [
        ("4'(x)", 8),
        ("logic'(x)", 8),
        ("bit'(x)", 8),
        ("4'(x[6:2])", 7),
        ("x[3:0]", 4),
    ] {
        let mut h = fixture(&format!(
            "logic [7:0] x; logic [3:0] out;
             always_comb begin out={expr}; x[3:0]='1; end"
        ));
        let stop = expect_suspended(h.run());
        if high == 4 {
            assert!(event(&stop).is_empty());
        } else {
            assert_eq!(
                event(&stop),
                [DigitalSensitivityTerm {
                    signal: h.signal("x"),
                    edge: None,
                    bits: Some((4, high))
                }],
                "{expr}"
            );
        }
    }
}

#[test]
fn static_reads_and_writes_are_subtracted_in_storage_order() {
    for (range, write) in [("7:0", "5:2"), ("0:7", "2:5")] {
        let mut h = fixture(&format!(
            "logic [{range}] a,b; always_comb begin b=a; a[{write}]=0; end"
        ));
        let stop = expect_suspended(h.run());
        let bits = event(&stop)
            .iter()
            .map(|t| {
                assert_eq!(t.signal, h.signal("a"));
                t.bits
            })
            .collect::<Vec<_>>();
        assert_eq!(bits, [Some((0, 2)), Some((6, 8))]);
    }
}

#[test]
fn clipped_signed_indices_preserve_the_unwritten_bits_of_a_packed_row() {
    for (base, written, untouched) in [
        ("3'sd2", (10, 16), (8, 10)),
        ("-2", (8, 13), (13, 16)),
        ("-8'sd2", (8, 13), (13, 16)),
    ] {
        let mut h = fixture(&format!(
            "logic [1:0][7:0] x; logic [7:0] out; logic [6:0] selected;
             always_comb begin out=x[1]; x[1][{base}+:7]='1; end
             always_comb selected=x[1][{base}+:7];"
        ));
        for (id, bits) in [(0, untouched), (1, written)] {
            let stop = expect_suspended(h.start(id));
            assert_eq!(
                event(&stop),
                [DigitalSensitivityTerm {
                    signal: h.signal("x"),
                    edge: None,
                    bits: Some(bits)
                }],
                "{base}"
            );
        }
    }
}

#[test]
fn part_selects_filter_both_four_state_planes_across_word_boundaries() {
    for width in [1u32, 31, 32, 33, 64, 65, 129] {
        let low = if width == 1 { 0 } else { width / 3 };
        let high = width.saturating_sub(2).max(low);
        for (range, read) in [
            (format!("{}:0", width - 1), format!("{high}:{low}")),
            (
                format!("0:{}", width - 1),
                format!("{}:{}", width - 1 - high, width - 1 - low),
            ),
            (
                format!("{}:0", width - 1),
                format!("{low} +: {}", high - low + 1),
            ),
        ] {
            let mut h = fixture(&format!(
                "logic [{range}] a; logic [{}:0] b; always_comb b=a[{read}];",
                high - low
            ));
            let stop = expect_suspended(h.run());
            let terms = event(&stop);
            assert_eq!(terms.len(), 1);
            for initial in [FourStateBit::Zero, FourStateBit::Unknown] {
                let old = FourStateValue::splat(width, initial);
                for bit in 0..width {
                    let mut new = old.clone();
                    new.set_bit(bit, FourStateBit::HighImpedance);
                    assert_eq!(
                        any_term_is_satisfied(terms, h.signal("a"), &old, &new),
                        (low..=high).contains(&bit),
                        "a[{range}] read {read}, changed {bit}, {terms:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn constant_and_dynamic_array_indices_subscribe_to_their_longest_static_prefix() {
    for (index, n) in [("1", 1), ("idx", 4)] {
        let mut h = fixture(&format!(
            "logic [7:0] mem[0:2]; logic [1:0] idx;
            logic y; always_comb y=mem[{index}][3];"
        ));
        let stop = expect_suspended(h.run());
        let terms = event(&stop);
        assert_eq!(terms.len(), n, "{index} {terms:?}");
        if index == "1" {
            assert_eq!(terms[0].signal, h.signal("mem[1]"));
            assert_eq!(terms[0].bits, Some((3, 4)));
        } else {
            assert!(terms.contains(&DigitalSensitivityTerm::whole(h.signal("idx"), None)));
            for i in 0..3 {
                assert!(terms.contains(&DigitalSensitivityTerm::whole(
                    h.signal(&format!("mem[{i}]")),
                    None
                )));
            }
        }
    }
}

#[test]
fn invalid_constant_selects_read_and_write_no_static_storage() {
    for (decl, valid, invalid) in [
        ("logic [7:0] x", "x", "x[3'bx]"),
        ("logic [7:0] x", "x", "x[3'bz +: 2]"),
        ("logic [7:0] x", "x", "x[65'h10000000000000000]"),
        ("logic [7:0] x", "x", "x[64'h7fffffffffffffff +: 2]"),
        ("logic [7:0] x[-1:1]", "x[-1]", "x[2'bz]"),
        ("logic [7:0] x[1:2]", "x[1]", "x[1][3'bx]"),
        ("logic [7:0] x[1:2][2:1]", "x[1][2]", "x[1][2'bx]"),
    ] {
        let mut h = fixture(&format!(
            "{decl}; logic [7:0] out,unused;
             always_comb begin out={valid}; {invalid}=1; end
             always_latch unused={invalid};"
        ));
        let stop = expect_suspended(h.start(0));
        assert_eq!(
            event(&stop),
            [DigitalSensitivityTerm::whole(h.signal(valid), None)],
            "{invalid}"
        );
        h.set(valid, "01100101");
        expect_suspended(h.resume(0, stop.resume_state()));
        assert_eq!(h.get("out"), "01100101");
        assert_eq!(h.get(valid), "01100101");
        let fixed = expect_suspended(h.start(1));
        assert!(event(&fixed).is_empty(), "{invalid}");
    }
}

#[test]
fn invalid_static_prefix_keeps_index_side_effects_and_runtime_reads() {
    let mut h = fixture(
        "logic [7:0] mem[1:2][2:1]; int calls; logic d,y; logic [7:0] q;
         function automatic int pick(); begin calls++; pick=d; end endfunction
         always_comb begin calls=0; y=mem[2'bx][pick()][pick()]; end
         always_comb q=mem[d][2'bx];",
    );
    let fixed = expect_suspended(h.start(0));
    assert_eq!(h.get("calls"), format!("{:032b}", 2));
    assert_eq!(h.get("y"), "x");
    assert_eq!(
        event(&fixed),
        [DigitalSensitivityTerm::whole(h.signal("d"), None)]
    );
    // A dynamic first index stops the static prefix before the invalid select.
    let dynamic = expect_suspended(h.start(1));
    assert_eq!(event(&dynamic).len(), 5);
}

#[test]
fn dynamic_second_index_reads_just_the_statically_selected_row() {
    let mut h = fixture(
        "logic mem[1:2][7:6]; logic [2:0] col; logic y;
        always_comb y=mem[2][col];",
    );
    let stop = expect_suspended(h.run());
    let terms = event(&stop);
    assert_eq!(terms.len(), 3, "{terms:?}");
    for name in ["col", "mem[2][6]", "mem[2][7]"] {
        assert!(terms.contains(&DigitalSensitivityTerm::whole(h.signal(name), None)));
    }
}

#[test]
fn a_linked_function_contributes_its_real_reads_after_relocation() {
    use rspice_veriloga::NoPipelineControl;
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};
    let compiler = VerilogACompiler::default();
    let unit = compiler.prepare_testbench_roots(&[
        ("cell.sv".into(), "module leaf; logic [15:0] sel; function logic f(input logic d); f=sel[9]^d; endfunction endmodule".into()),
        ("caller.sv".into(), "module tb; logic y, d; always_comb y=leaf.f(d); endmodule".into())
    ], SourceLanguage::Verilog2005,None).unwrap();
    let leaf = unit.compile(Some("leaf")).unwrap().digital;
    let tb = unit.compile(Some("tb")).unwrap().digital;
    let linked = link_digital_plans(
        &[
            DigitalLinkInstance {
                name: "tb",
                plan: &tb,
                ports: &[],
            },
            DigitalLinkInstance {
                name: "leaf",
                plan: &leaf,
                ports: &[],
            },
        ],
        &[],
        &NoPipelineControl,
    )
    .unwrap();
    let mut h = Harness::from_plan(linked.plan);
    h.set("leaf.sel", "0000001000000000");
    h.set("tb.d", "0");
    let stop = expect_suspended(h.run());
    assert_eq!(h.get("tb.y"), "1");
    let terms = event(&stop);
    assert_eq!(terms.len(), 2, "{terms:?}");
    assert!(terms.contains(&DigitalSensitivityTerm::whole(h.signal("tb.d"), None)));
    assert!(terms.contains(&DigitalSensitivityTerm {
        signal: h.signal("leaf.sel"),
        edge: None,
        bits: Some((9, 10))
    }));
}

#[test]
fn decoded_plan_rejects_bogus_subscriptions_and_checkpoint_bounds() {
    let mut h = fixture("logic [7:0] bus; logic q; always_comb q=bus[5];");
    let stop = expect_suspended(h.run());
    for range in [(5, 5), (0, 9), (9, 3)] {
        let mut wrong = event(&stop).to_vec();
        wrong[0].bits = Some(range);
        let image = DigitalWaitCheckpoint::capture(&h.plan, &DigitalWaitRequest::Event(wrong));
        let mut reader =
            DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
        assert!(reader.restore_wait(&image).is_err());
    }
    // A forged wait and its matching metadata could agree with each
    // other. The read in the executable body must still be decisive.
    use rspice_veriloga::canonical_ir::cfg::{CfgTerminator, DigitalWait};
    let process = &mut h.plan.processes[0];
    process.static_sensitivity.as_mut().unwrap().terms[0].bits = Some((4, 5));
    for block in &mut process.function.blocks {
        if let CfgTerminator::Wait {
            wait: DigitalWait::Event(terms),
            ..
        } = &mut block.terminator
        {
            terms[0].bits = Some((4, 5));
        }
    }
    assert!(
        h.plan
            .validate()
            .unwrap_err()
            .iter()
            .any(|d| d.message.contains("implicit sensitivity"))
    );
}

#[test]
fn locating_sources_checks_implicit_process_edges_before_resealing() {
    use rspice_veriloga::canonical_ir::{CfgTerminator, ids::BlockId};

    let plan = fixture("logic x,y,q; always_comb begin static logic s=x?y:0; q=s; end").plan;
    for resume_edge in [true, false] {
        let mut broken = plan.clone();
        let target = broken.processes[0]
            .function
            .blocks
            .iter_mut()
            .find_map(|block| match &mut block.terminator {
                CfgTerminator::Wait { resume, .. } if resume_edge => Some(resume),
                CfgTerminator::Branch { then_target, .. } if !resume_edge => Some(then_target),
                _ => None,
            })
            .unwrap();
        *target = BlockId::new(u32::MAX);
        assert!(broken.locate_sources(|_| None).is_err());
    }
}

#[test]
fn decoded_two_state_conversion_rejects_mismatched_widths_and_domains() {
    use rspice_veriloga::canonical_ir::cfg::{CfgValidationError, CfgValueKind, CfgValueType};

    let mut h = fixture("bit [2:0] v; logic [1:0] i; logic y; initial y=v[i];");
    let function = &mut h.plan.processes[0].function;
    let (result, input) = function
        .values
        .iter()
        .find_map(|value| match value.kind {
            CfgValueKind::DigitalToTwoState { input } => Some((value.id, input)),
            _ => None,
        })
        .expect("a dynamic bit-select of a two-state vector must convert an invalid read");
    let bits = |width| CfgValueType::FourState { width };
    for (source, target) in [
        (bits(2), bits(1)),
        (bits(1), bits(2)),
        (bits(0), bits(0)),
        (bits(u32::MAX), bits(u32::MAX)),
        (CfgValueType::Real, CfgValueType::Real),
        (CfgValueType::Integer, CfgValueType::Integer),
    ] {
        function.values[usize::from(input)].value_type = source;
        function.values[usize::from(result)].value_type = target;
        assert!(matches!(
            function.validate(),
            Err(CfgValidationError::DigitalToTwoStateTypeMismatch(id)) if id == result
        ));
    }
}

#[test]
fn real_casts_convert_after_sizing_the_operand_and_keep_wide_values() {
    let mut h = fixture(
        "logic [128:0] wide;
         logic signed [7:0] s;
         logic [7:0] u;
         real a,b,c,d,e,f,g,r;
         initial begin
             a=real'(wide); b=real'(s); c=realtime'(u);
             d=real'(8'hff+8'd1);
             e=real'(3)/2; f=real'(3/2);
             g=realtime'(4.25); r=real'(32'hffffffff);
         end",
    );
    h.set("wide", &format!("1{}", "0".repeat(128)));
    h.set("s", "11111011");
    h.set("u", "10x1001z");
    expect_finished(h.run());
    for (name, value) in [
        ("a", 2.0f64.powi(128)),
        ("b", -5.0),
        ("c", 146.0),
        ("d", 0.0),
        ("e", 1.5),
        ("f", 1.0),
        ("g", 4.25),
        ("r", 4294967295.0),
    ] {
        assert_eq!(h.get_real(name), value, "{name}");
    }
    assert_eq!(h.get("u"), "10x1001z");
}

#[test]
fn integral_casts_only_keep_known_ones_and_leave_the_source_intact() {
    let mut h = fixture(
        "logic [128:0] src, original;
         logic b; logic [7:0] r8; logic [15:0] r16; logic [31:0] r32; logic [63:0] r64;
         initial begin
             b=bit'(src); r8=byte'(src); r16=shortint'(src);
             r32=int'(src); r64=longint'(src); original=src;
         end",
    );
    for shift in 0..4 {
        let digits = "xz10".repeat(33);
        let input = &digits[shift..shift + 129];
        h.set("src", input);
        expect_finished(h.run());
        assert_eq!(h.get("original"), input);
        let expected = input.replace(['x', 'z'], "0");
        for (name, width) in [("b", 1), ("r8", 8), ("r16", 16), ("r32", 32), ("r64", 64)] {
            assert_eq!(h.get(name), expected[129 - width..], "{name} shift {shift}");
        }
    }
}

#[test]
fn bits_builtin_types_and_expressions_are_self_determined() {
    let mut h = fixture(
        "localparam W=7;
         logic signed [W-1:0] x;
         logic [128:0] y;
         logic [31:0] atoms, vectors, arithmetic, nested, selects;
         initial begin
             atoms=$bits(bit)+$bits(logic)+$bits(reg)+$bits(byte unsigned)
                 +$bits(shortint)+$bits(int)+$bits(integer)+$bits(longint)+$bits(time);
             vectors=$bits(logic signed [0:W-1][3:0])+$bits(bit [128:0]);
             arithmetic=$bits(x+y)+$bits(x<<y)+$bits(y==x);
             nested=$bits(byte'(x))+$bits($bits(x))+$bits({y,x});
             selects=$bits(y[7:1])+$bits(x[0])+$bits(y[5+:33]);
         end",
    );
    expect_finished(h.run());
    for (name, width) in [
        ("atoms", 219),
        ("vectors", 157),
        ("arithmetic", 137),
        ("nested", 176),
        ("selects", 41),
    ] {
        assert_eq!(h.get(name), format!("{width:032b}"), "{name}");
    }
}

#[test]
fn implicit_events_observe_automatic_initializers_in_declaration_scope() {
    let mut h = fixture(
        "logic x, y, q, fixed, forked;
         always @* begin : choose
             const automatic logic tmp=x;
             const automatic logic x=y;
             q=tmp^x;
         end
         always @* begin const automatic int width=$bits(x); fixed=width; end
         always @* fork : parallel
             const automatic logic tmp=x;
             forked=tmp;
         join",
    );
    let first = expect_suspended(h.start(0));
    assert_eq!(
        event(&first),
        [
            DigitalSensitivityTerm::whole(h.signal("x"), None),
            DigitalSensitivityTerm::whole(h.signal("y"), None),
        ]
    );
    h.set("x", "1");
    h.set("y", "0");
    let next = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(h.get("q"), "1");
    h.set("y", "1");
    expect_suspended(h.resume(0, next.resume_state()));
    assert_eq!(h.get("q"), "0");
    let fixed = expect_suspended(h.start(1));
    assert!(event(&fixed).is_empty());
    let forked = expect_suspended(h.start(2));
    assert_eq!(
        event(&forked),
        [DigitalSensitivityTerm::whole(h.signal("x"), None)]
    );
}

#[test]
fn implicit_fork_wait_observes_the_shared_activation_and_survives_restore() {
    let mut h = fixture(
        "logic [7:0] q, ext=0;
         task automatic run(input bit unused);
             bit [7:0] a[4:-2];
             fork : workers
                 @* q = a[1] ^ ext;
                 #1 a[1] = 5;
             join
         endtask
         initial run(0);",
    );
    let DigitalProcessOutcome::Forked(fork) = h.run() else {
        panic!("expected fork")
    };
    let stop = expect_suspended(h.resume(0, &fork.branches()[0]));
    let image = DigitalWaitCheckpoint::capture(&h.plan, stop.wait());
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    let DigitalWaitRequest::Expressions(mut wait) = reader.restore_wait(&image).unwrap() else {
        panic!("expected an activation-bound event")
    };
    let mut resume = reader
        .restore_thread_resume(&DigitalResumeCheckpoint::capture(stop.resume_state()), true)
        .unwrap();
    let mut parent = fork.join().clone();
    wait.bind_frame(7, parent.slots());
    let evaluator = DigitalEvaluator::new(&h.plan);
    let mut scratch = DigitalEvaluatorScratch::default();
    let ext = h.signal("ext");
    assert_eq!(wait.dependencies(), &[ext]);
    h.set("ext", "00000001");
    assert!(
        wait.observe(&h.plan, ext, &evaluator, &mut h.store, &mut scratch)
            .unwrap()
    );

    // @* observes the whole array even for a constant subscript. Slot 0
    // is the unrelated argument. Slots 1 and 7 are the endpoints.
    let value = DigitalScalar::FourState(FourStateValue::from_u64(8, 5));
    for (owner, slot, changed) in [
        (8, 7, false),
        (7, 1, true),
        (7, 7, true),
        (7, 7, false),
        (7, 4, true),
    ] {
        assert_eq!(
            wait.observe_slot(
                &h.plan,
                owner,
                slot,
                &value,
                &evaluator,
                &mut h.store,
                &mut scratch
            )
            .unwrap(),
            changed
        );
    }
    parent.write_fork_slot(4, &value).unwrap();
    resume.refresh_fork_frame(&parent).unwrap();
    expect_finished(h.resume(0, &resume));
    assert_eq!(h.get("q"), "00000100");

    let encoded = serde_json::to_string(&image).unwrap();
    let forged = encoded.replace("\"frame_count\":7", "\"frame_count\":6");
    assert_ne!(encoded, forged);
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    assert!(
        reader
            .restore_wait(&serde_json::from_str(&forged).unwrap())
            .is_err()
    );
}

#[test]
fn implicit_frame_array_ranges_require_valid_storage() {
    use rspice_veriloga::canonical_ir::{CfgTerminator, DigitalWait};
    let h = fixture(
        "logic q;
         task automatic run(input bit unused);
             logic a[2];
             fork @* q=a[1]; #1 a[0]=1; join
         endtask
         initial run(0);",
    );
    for len in [3, u32::MAX] {
        let mut plan = h.plan.clone();
        let term = plan.routines[0]
            .function
            .blocks
            .iter_mut()
            .find_map(|block| {
                if let CfgTerminator::Wait {
                    wait: DigitalWait::Expressions(terms),
                    ..
                } = &mut block.terminator
                {
                    terms.first_mut()
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(term.frame_count.unwrap().get(), 2);
        term.frame_count = std::num::NonZeroU32::new(len);
        let error = plan.validate().unwrap_err();
        assert!(format!("{error:?}").contains("valid contiguous frame range"));
    }
}

#[test]
fn implicit_task_wait_observes_block_initializers_at_entry() {
    let mut h = fixture(
        "logic x, y, q;
         task automatic run();
             @* begin integer a=x; logic b=y; q=a^b; end
         endtask
         initial run();",
    );
    let stop = expect_suspended(h.run());
    assert_eq!(
        event(&stop),
        [
            DigitalSensitivityTerm::whole(h.signal("x"), None),
            DigitalSensitivityTerm::whole(h.signal("y"), None),
        ]
    );
    h.set("x", "1");
    h.set("y", "0");
    expect_finished(h.resume(0, stop.resume_state()));
    assert_eq!(h.get("q"), "1");
}

#[test]
fn implicit_events_skip_query_operands_but_read_dynamic_dimensions() {
    let mut h = fixture(
        "logic [3:0] a; logic x; integer axis=1;
         logic [7:0] fixed, mixed, gated, sample;
         always @* fixed=$bits(a[x]);
         always @* mixed[$bits(a)+:2]=$size(a,axis)+x;
         always @* wait(a) gated=$bits(a)+x;
         initial sample<=@*($bits(a)+x);",
    );
    let fixed = expect_suspended(h.start(0));
    assert!(event(&fixed).is_empty());
    assert_eq!(h.get("fixed"), "xxxxxxxx");
    let mixed = expect_suspended(h.start(1));
    let mut expected = [h.signal("x"), h.signal("axis")];
    expected.sort();
    assert_eq!(
        event(&mixed)
            .iter()
            .map(|term| term.signal)
            .collect::<Vec<_>>(),
        expected
    );
    let gated = expect_suspended(h.start(2));
    assert_eq!(
        event(&gated),
        [DigitalSensitivityTerm::whole(h.signal("x"), None)]
    );
    expect_finished(h.start(3));
    let Some(DigitalWaitRequest::Event(sample)) = &h.store.deferred[0].wait else {
        panic!("expected implicit NBA wait")
    };
    assert_eq!(sample, event(&gated));
}

#[test]
fn bits_static_object_queries_do_not_evaluate_arguments_or_read_storage() {
    let mut h = fixture(
        "logic [6:0] bus;
         logic [7:0] mem [3][4:1];
         integer index; logic [31:0] q;
         always_comb q=$bits(bus)+$bits(mem)+$bits(mem[index])+$bits(mem[0][index]);",
    );
    let stop = expect_suspended(h.run());
    assert_eq!(h.get("q"), format!("{:032b}", 7 + 96 + 32 + 8));
    assert!(event(&stop).is_empty());
}

#[test]
fn unpacked_slice_queries_keep_directions_without_reading_the_base_or_elements() {
    let mut h = fixture(
        "byte desc [7:0][1:-1];
         logic [4:0] asc [-3:4][0:3];
         integer i;
         localparam N=$bits(desc[3:1]);
         logic [N-1:0] lanes;
         logic [31:0] bytes, fixed_bits, sub, dim, order;
         always_comb begin
             lanes='1;
             bytes=$bits(desc[i-:2]);
             fixed_bits=$bits(asc[-2:0]);
             sub=$bits(desc[3][i+:2]);
             dim=$dimensions(desc[2+:3])*10+$unpacked_dimensions(desc[2+:3]);
             order=$left(desc[2+:3])*100+$right(desc[2+:3])*10+$size(asc[i+:3]);
         end",
    );
    let stop = expect_suspended(h.run());
    assert!(event(&stop).is_empty());
    assert_eq!(h.get("lanes"), "1".repeat(72));
    for (name, value) in [
        ("bytes", 48),
        ("fixed_bits", 60),
        ("sub", 16),
        ("dim", 32),
        ("order", 423),
    ] {
        assert_eq!(h.get(name), format!("{value:032b}"), "{name}");
    }
}

#[test]
fn fixed_array_typedefs_size_each_element_and_keep_value_copies_independent() {
    let mut h = fixture(
        "typedef bit [3:0] row[1:0]; typedef row matrix[2];
         matrix src, dst;
         logic [$bits(matrix)-1:0] q;
         initial begin
            src[0][1]=4'b1xz1; src[0][0]=2;
            src[1][1]=3; src[1][0]=4;
            dst=src; src[1][1]=0;
            q={dst[0][1],dst[0][0],dst[1][1],dst[1][0]};
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("q"), "1001001000110100");
}

#[test]
fn generated_processes_and_routines_bind_locals_at_each_declaration() {
    let mut h = fixture(
        "int g=8, block_value, routine_value, loop_value, restored;
         generate for(genvar g=4; g<5; g++) begin: row
             function automatic int f();
                 real before_g=g;
                 int g=2;
                 return 10*before_g+g;
             endfunction
             initial begin
                 begin: inner
                     static int i=g, g=2;
                     block_value=10*i+g;
                 end
                 routine_value=f();
                 for(int i=g, g=i+1; i<10; i++) begin
                     loop_value=10*i+g;
                     break;
                 end
                 restored=g;
             end
         end endgenerate",
    );
    expect_finished(h.run());
    assert_eq!(h.get("block_value"), format!("{:032b}", 42));
    assert_eq!(h.get("routine_value"), format!("{:032b}", 42));
    assert_eq!(h.get("loop_value"), format!("{:032b}", 45));
    assert_eq!(h.get("restored"), format!("{:032b}", 4));
}

#[test]
fn generated_fork_bounds_see_the_genvar_and_branches_see_the_local() {
    let mut h = fixture(
        "int result;
         generate for(genvar g=4; g<5; g++) begin: row
             initial fork: worker
                 logic [g-1:0] data;
                 int g;
                 begin g=2; result=10*$bits(data)+g; end
             join
         end endgenerate",
    );
    let DigitalProcessOutcome::Forked(fork) = h.run() else {
        panic!("expected fork")
    };
    expect_finished(h.resume(0, &fork.branches()[0]));
    assert_eq!(h.get("result"), format!("{:032b}", 42));
}

#[test]
fn bits_can_size_objects_and_control_generate_loops() {
    let mut h = fixture(
        "localparam W=7; logic [W-1:0] bus; logic [W-1:0] mem [3];
         localparam N=$bits(mem);
         logic [N-1:0] q;
         logic [$bits(bus)-1:0] mask;
         genvar k;
         generate for (k=0; k<$bits(bus); k=k+1) begin : lanes
             initial mask[k]=1'b1;
         end endgenerate
         initial q='1;",
    );
    assert_eq!(h.plan.processes.len(), 8);
    for i in 0..8 {
        expect_finished(h.start(i));
    }
    assert_eq!(h.get("q"), "1".repeat(21));
    assert_eq!(h.get("mask"), "1".repeat(7));
}

#[test]
fn bits_specializes_input_types_and_does_not_execute_functions() {
    let compiler = VerilogACompiler::default();
    let source = "module leaf #(parameter W=4)(input logic [W-1:0] data);
        localparam N=$bits(data + 1'b1);
        logic called; logic [31:0] result;
        function automatic [5:0] observe(input logic x);
            begin called=1; observe=x; end
        endfunction
        initial begin called=0; result=N+$bits(observe(data[0])); end
        endmodule
        module dut; logic [64:0] x; logic [6:0] y;
            leaf #(.W(65)) a(.data(x)); leaf #(.W(7)) b(.data(y));
        endmodule";
    let unit = compiler
        .prepare_testbench_roots(
            &[("dut.sv".into(), source.into())],
            SourceLanguage::Verilog2005,
            None,
        )
        .unwrap();
    let mut h = Harness::from_plan(unit.compile(Some("dut")).unwrap().digital);
    for i in 0..h.plan.processes.len() {
        if h.plan.processes[i].kind == DigitalProcessKind::Initial {
            expect_finished(h.start(i));
        }
    }
    for (path, expected) in [("a", 71), ("b", 13)] {
        assert_eq!(h.get(&format!("{path}.result")), format!("{expected:032b}"));
        assert_eq!(h.get(&format!("{path}.called")), "0");
    }
}

#[test]
fn bits_rejects_unknown_objects_and_invalid_widths_even_in_unevaluated_operands() {
    let compiler = VerilogACompiler::default();
    for value in [
        "missing",
        "missing(1)",
        "0'(1)",
        "i'(1)",
        "8'(1.5)",
        "logic [i:0]",
        "bit [131072:0]",
        "$bits(logic [i:0])",
        "$signed()",
        "f(1,2)",
        "$missing(1)",
        "i[1.5]",
        "i[2.5+:2]",
        "mem[3:1]",
        "mem[i:1]",
        "mem[0+:i]",
        "mem[0+:0]",
        "mem[missing+:2]",
        "mem[1.5+:2]",
    ] {
        let source = format!(
            "module dut; integer i; byte mem[0:3]; function logic f(input x); f=x; endfunction
             localparam N=$bits({value}); logic [31:0] q; initial q=N; endmodule"
        );
        let result = compiler
            .prepare_testbench_roots(
                &[("dut.sv".into(), source)],
                SourceLanguage::Verilog2005,
                None,
            )
            .and_then(|unit| unit.compile(Some("dut")));
        assert!(result.is_err(), "accepted `$bits({value})`");
    }
}

#[test]
fn automatic_formals_locals_and_results_convert_at_each_boundary() {
    let mut h = fixture(
        "logic [3:0] source, arg, local_result, result, nested, invalid; logic once, twice;
         function automatic bit [3:0] sanitize(input bit [3:0] x, input logic [3:0] y);
             bit [3:0] scratch;
             begin
                 arg=x;
                 scratch=y;
                 local_result=scratch;
                 sanitize=y|4'b0001;
             end
         endfunction
         function automatic bit fresh;
             bit flag;
             begin fresh=flag; flag=1; end
         endfunction
         initial begin
             source=4'b1xz0;
             result=sanitize(source,4'bx1z0);
             once=fresh(); twice=fresh();
             begin
                 bit [3:0] tmp;
                 invalid=tmp;
                 tmp=source; nested=tmp;
             end
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("source"), "1xz0");
    assert_eq!(h.get("arg"), "1000");
    assert_eq!(h.get("local_result"), "0100");
    assert_eq!(h.get("result"), "0101");
    assert_eq!(h.get("nested"), "1000");
    assert_eq!(h.get("invalid"), "0000");
    assert_eq!(h.get("once"), "0");
    assert_eq!(h.get("twice"), "0");
}

#[test]
fn automatic_two_state_task_survives_checkpoint_and_rejects_a_corrupt_slot() {
    let mut h = fixture(
        "logic [3:0] src, q, seen, empty_slot, invalid_element;
         task automatic hold(input bit [3:0] a, output bit [3:0] b);
             bit [3:0] mem [2];
             integer bad;
             begin
                 empty_slot=b;
                 mem[1]=4'bz1x1;
                 bad=2;
                 invalid_element=mem[bad];
                 seen=a;
                 #2;
                 b=mem[1] | 4'b10x0;
             end
         endtask
         initial begin src=4'bx1z1; hold(src,q); end",
    );
    let suspended = expect_suspended(h.run());
    assert_eq!(h.get("src"), "x1z1");
    assert_eq!(h.get("seen"), "0101");
    assert_eq!(h.get("empty_slot"), "0000");
    assert_eq!(h.get("invalid_element"), "0000");
    let image = DigitalResumeCheckpoint::capture(suspended.resume_state());
    let mut encoded = serde_json::to_value(&image).unwrap();
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    let restored = reader
        .restore_thread_resume(&serde_json::from_value(encoded.clone()).unwrap(), false)
        .unwrap();
    let plane = encoded.pointer_mut("/slots/0/FourState/bval").unwrap();
    *plane = serde_json::json!([1]);
    assert!(
        reader
            .restore_thread_resume(&serde_json::from_value(encoded).unwrap(), false)
            .is_err()
    );
    expect_finished(h.resume(0, &restored));
    assert_eq!(h.get("q"), "1101");
    let routine = &mut h.plan.routines[0];
    routine.two_state_slots.pop();
    assert!(h.plan.validate().is_err());
}

#[test]
fn static_integral_function_and_constant_call_use_the_declared_types() {
    let mut h = fixture(
        "logic [63:0] r, c, unsigned_result;
         function longint extend(input byte x);
             extend=x;
         endfunction
         function int unsigned u(input logic [3:0] x);
             u={28'hfffffff,x};
         endfunction
         localparam longint K=extend(8'b1x0z0011);
         initial begin
             c=K;
             r=extend(8'b1x0z0011);
             unsigned_result=u(4'b1xz0);
         end",
    );
    expect_finished(h.run());
    let negative = format!("{}10000011", "1".repeat(56));
    assert_eq!(h.get("c"), negative);
    assert_eq!(h.get("r"), negative);
    assert_eq!(
        h.get("unsigned_result"),
        format!("{}{}1000", "0".repeat(32), "1".repeat(28))
    );
}

#[test]
fn automatic_initializers_run_in_source_order_after_argument_copy() {
    let mut h = fixture(
        "logic [15:0] a,b;
         function automatic int plus(input int value);
             int next=value+1;
             bit [15:0] combined=next<<1;
             plus=combined;
         endfunction
         initial begin a=plus(7); b=plus(12); end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("a"), format!("{:016b}", 16));
    assert_eq!(h.get("b"), format!("{:016b}", 26));
}

#[test]
fn typed_static_locals_keep_values_and_constant_initializers_across_calls() {
    let mut h = fixture(
        "logic [3:0] a, b;
         function bit [3:0] count;
             bit [3:0] n=4'b10xz;
             begin n=n+1; count=n; end
         endfunction
         initial begin a=count(); b=count(); end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("a"), "1001");
    assert_eq!(h.get("b"), "1010");
}

#[test]
fn typed_for_scopes_and_ordered_steps_survive_multiple_suspensions() {
    let mut h = fixture(
        "int i, j, total;
         initial begin
             i=97; j=21;
             repeat(2)
                 for(int i=0, j=5; i<3; ++i, j-=2) begin
                     #1 total+=j;
                 end
             total+=i+j;
         end",
    );
    let mut outcome = h.run();
    for before in [0, 5, 8, 9, 14, 17] {
        let paused = expect_suspended(outcome);
        assert_eq!(h.get("total"), format!("{before:032b}"));
        let image = DigitalResumeCheckpoint::capture(paused.resume_state());
        let restored = DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default())
            .unwrap()
            .restore_thread_resume(&image, false)
            .unwrap();
        outcome = h.resume(0, &restored);
    }
    expect_finished(outcome);
    assert_eq!(h.get("i"), format!("{:032b}", 97));
    assert_eq!(h.get("j"), format!("{:032b}", 21));
    assert_eq!(h.get("total"), format!("{:032b}", 136));
}

#[test]
fn overlapping_static_tasks_keep_declared_loop_indices_in_their_own_frames() {
    // IEEE 1800-2017 6.21 and 12.7.3. Sharing a foreach index can
    // skip its end sentinel when the other call advances it first.
    for (header, independent) in [
        ("for (int i=0; i<2; i++)", true),
        ("foreach (a[i])", true),
        ("for (i=0; i<2; i++)", false),
    ] {
        let mut h = fixture(&format!(
            "bit a[0:1]; int trace;
             task static t; int i;
                 {header} begin #2 trace=trace*10+i+1; end
             endtask
             initial t();
             initial t();"
        ));
        let left = expect_suspended(h.start(0));
        let right = expect_suspended(h.start(1));
        let saved = DigitalResumeCheckpoint::capture(left.resume_state());
        let restored = DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default())
            .unwrap()
            .restore_thread_resume(&saved, false)
            .unwrap();
        let left = expect_suspended(h.resume(0, &restored));
        let right = h.resume(1, right.resume_state());
        expect_finished(h.resume(0, left.resume_state()));
        let expected = if independent {
            expect_finished(h.resume(1, expect_suspended(right).resume_state()));
            1122
        } else {
            expect_finished(right);
            123
        };
        assert_eq!(h.get("trace"), format!("{expected:032b}"), "{header}");
    }
}

#[test]
fn typed_for_initializers_bind_in_declaration_order_on_each_entry() {
    let mut h = fixture(
        "localparam int j=4;
         function automatic int folded();
             int v=0;
             repeat(2) for(int i=j, j=i+1; i<10; i++) begin
                 v=100*v+10*i+j; break;
             end
             return v;
         endfunction
         localparam int VALUE=folded();
         int folded_value, nested, repeated;
         initial begin
             folded_value=VALUE;
             for(int j=3; j<5; j++) begin
                 for(int i=j, int j=i+1; i<10; i++) begin
                     nested=100*nested+10*i+j; break;
                 end
             end
             repeat(2) for(int i=i+1; i<2; i++) repeated++;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("folded_value"), format!("{:032b}", 4545));
    assert_eq!(h.get("nested"), format!("{:032b}", 3445));
    assert_eq!(h.get("repeated"), format!("{:032b}", 2));
}

#[test]
fn wildcard_typed_loop_keeps_outer_initializer_reads_only() {
    let mut h = fixture(
        "byte seed; int value;
         always @* begin
             for(int i=seed, int seed=i+1; i<10; i++) begin
                 value=10*i+seed; break;
             end
         end",
    );
    let wait = expect_suspended(h.run());
    assert_eq!(
        event(&wait),
        [DigitalSensitivityTerm::whole(h.signal("seed"), None)]
    );
    h.set("seed", "00000011");
    expect_suspended(h.resume(0, wait.resume_state()));
    assert_eq!(h.get("value"), format!("{:032b}", 34));
}

#[test]
fn typed_for_variables_keep_declared_sign_width_and_constant_function_scope() {
    let mut h = fixture(
        "function automatic int score(input int n);
             begin
                 score=0;
                 for(byte i=-2, int k=0; i<n; i++, k+=2)
                     score+=i+k;
             end
         endfunction
         localparam int RESULT=score(2);
         logic [31:0] c, d;
         logic [7:0] trace;
         initial begin
             c=RESULT;
             d=score(3);
             trace=0;
             for(bit [1:0] x=3; x!=2; x++) trace=(trace<<2)|x;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("c"), format!("{:032b}", 10));
    assert_eq!(h.get("d"), format!("{:032b}", 20));
    assert_eq!(h.get("trace"), "00110001");
}

#[test]
fn untyped_for_lists_evaluate_left_to_right_and_omitted_steps_do_not_assign() {
    let mut h = fixture(
        "int i, j, sum;
         initial begin
             for(i=0, j=i+2; i<3; i++, j=i+2) sum+=j;
             for(;i<5;) i++;
             for(;i<7;i++) sum+=i;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("sum"), format!("{:032b}", 20));
    assert_eq!(h.get("i"), format!("{:032b}", 7));
}

#[test]
fn indexed_updates_evaluate_each_coordinate_once_after_resume() {
    let mut h = fixture(
        "int hits;
         logic [7:0] mem [4];
         logic [7:0] seen, after, data;
         function automatic int next;
             begin next=hits; hits=hits+1; end
         endfunction
         initial begin
             mem[0]=8'h11; mem[1]=8'h22; mem[2]=8'h44; mem[3]=8'h88;
             data=8'h32;
             #2;
             mem[next()] += 3;
             mem[next()]++;
             data[next()] ^= 1'b1;
             ++data[next() +: 3];
             seen=mem[0]; after=mem[1];
         end",
    );
    let pause = expect_suspended(h.run());
    assert_eq!(h.get("hits"), "0".repeat(32));
    expect_finished(h.resume(0, pause.resume_state()));
    assert_eq!(h.get("hits"), format!("{:032b}", 4));
    assert_eq!(h.get("seen"), "00010100");
    assert_eq!(h.get("after"), "00100011");
    assert_eq!(h.get("data"), "00111110");
}

#[test]
fn indexed_updates_keep_negative_bounds_and_distinct_source_side_effects() {
    let mut h = fixture(
        "logic [7:0] m[-2:1];
         int calls;
         logic [7:0] a,b;
         function automatic int address;
             begin address=calls-2; calls++; end
         endfunction
         initial begin
             m[-2]=8'h80; m[-1]=8'h07;
             m[address()] += m[address()];
             a=m[-2]; b=m[-1];
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("calls"), format!("{:032b}", 2));
    assert_eq!(h.get("a"), "10000111");
    assert_eq!(h.get("b"), "00000111");
}

#[test]
fn frame_array_updates_share_all_subscripts_and_keep_the_operator_width() {
    let mut h = fixture(
        "int calls;
         logic [7:0] result;
         function automatic int next;
             begin next=calls; calls++; end
         endfunction
         task automatic update(output byte unsigned value);
             bit [7:0] scratch[2][2];
             begin
                 scratch[0][1]=8'h65;
                 #1;
                 scratch[next()][next()][next() +: 3] ^= 3'b101;
                 value=scratch[0][1];
             end
         endtask
         initial update(result);",
    );
    let pause = expect_suspended(h.run());
    expect_finished(h.resume(0, pause.resume_state()));
    assert_eq!(h.get("calls"), format!("{:032b}", 3));
    assert_eq!(h.get("result"), "01110001");
}

#[test]
fn structured_returns_keep_copy_out_domains_and_constant_function_results() {
    let mut h = fixture(
        "logic [7:0] early, late, folded, copied;
         function automatic byte choose(input int n);
             automatic int z=n+2;
             if(n<0) return 8'b10xz0011;
             if(n==0) return 0;
             return z;
         endfunction : choose
         localparam byte K = choose(10);
         task automatic stop_early(input bit stop, output bit [7:0] q);
             q=8'b10zz_01xx;
             #1;
             if(stop) return;
             q='1;
         endtask : stop_early
         initial begin
             early=choose(-1); late=choose(7); folded=K;
             stop_early(1,copied);
         end",
    );
    let wait = expect_suspended(h.run());
    assert_eq!(h.get("early"), "10000011");
    assert_eq!(h.get("late"), "00001001");
    assert_eq!(h.get("folded"), "00001100");
    assert_eq!(h.get("copied"), "xxxxxxxx");
    expect_finished(h.resume(0, wait.resume_state()));
    assert_eq!(h.get("copied"), "10000100");
}

#[test]
fn structured_loop_exits_target_the_innermost_step_and_survive_restore() {
    let mut h = fixture(
        "int total, visits, checks, dropped;
         initial begin
             for(int i=0; i<6; ++i) begin
                 #1;
                 if(i==1) continue;
                 if(i==4) break;
                 for(int j=0; j<4; ++j) begin
                     if(j==1) continue;
                     if(j==3) break;
                     total+=i*10+j;
                 end
                 visits++;
             end
             do begin
                 checks++;
                 if(checks<3) continue;
                 dropped++;
             end while(checks<2);
             forever begin
                 if(checks==3) break;
                 checks++;
                 continue;
                 dropped++;
             end
             repeat(3) begin
                 if(checks<5) begin checks++; continue; end
                 break;
             end
         end",
    );
    let mut outcome = h.run();
    for attempts in [0, 1, 1, 2, 3] {
        let wait = expect_suspended(outcome);
        assert_eq!(h.get("visits"), format!("{attempts:032b}"));
        let image = DigitalResumeCheckpoint::capture(wait.resume_state());
        let restored = DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default())
            .unwrap()
            .restore_thread_resume(&image, false)
            .unwrap();
        outcome = h.resume(0, &restored);
    }
    expect_finished(outcome);
    assert_eq!(h.get("total"), format!("{:032b}", 106));
    assert_eq!(h.get("checks"), format!("{:032b}", 5));
    assert_eq!(h.get("dropped"), "0".repeat(32));
}

#[test]
fn structured_loop_jumps_merge_local_values_and_do_while_runs_before_testing() {
    let mut h = fixture(
        "int actual, calls;
         function automatic int count(input int n);
             int i=0;
             int sum=1;
             do begin
                 ++i;
                 if (i==2) continue;
                 if (i>4) break;
                 sum=sum+i;
             end while (i<n);
             return sum;
         endfunction
         initial begin
             int x;
             while (x < 6) begin
                 x++;
                 if(x==2) continue;
                 if(x==5) break;
                 calls+=x;
             end
             actual=count(0)*100+count(8)+x;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("actual"), format!("{:032b}", 214));
    assert_eq!(h.get("calls"), format!("{:032b}", 8));
}

#[test]
fn structured_jumps_reject_cross_thread_transfers_and_bad_return_types() {
    let compiler = VerilogACompiler::default();
    for body in [
        "initial break;",
        "initial continue;",
        "initial return;",
        "initial repeat(3) fork break; join",
        "task automatic t; fork return; join endtask initial t();",
        "task automatic t; return 1; endtask initial t();",
        "function int f; return; endfunction initial $display(f());",
        "function int f; return 1; endfunction : wrong",
        "initial for (int i=0, i=2; i<4; i++) ;",
    ] {
        let source = format!("module tb; {body} endmodule");
        let result = compiler
            .prepare_testbench_roots(
                &[("tb.sv".into(), source)],
                SourceLanguage::Verilog2005,
                None,
            )
            .and_then(|unit| unit.compile(Some("tb")));
        assert!(result.is_err(), "accepted {body}");
    }
}

#[test]
fn disjoint_record_nbas_cross_a_word_and_preserve_intervening_writes() {
    let mut h = fixture(
        "typedef struct packed {
             logic [2:0] tag;
             logic [7:0] data;
             logic [58:0] tail;
         } packet_t;
         packet_t pkt;
         logic [7:0] src;
         initial begin
             pkt='0; src=8'b01xz1101;
             pkt.data<=src;
             pkt.tag<=3'b1zx;
             src='1;
             pkt.tail[1:0]=2'b11;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.deferred_count(), 2);
    assert_eq!(h.get("pkt"), format!("{}11", "0".repeat(68)));
    h.flush_nonblocking();
    assert_eq!(h.get("pkt"), format!("1zx01xz1101{}11", "0".repeat(57)));
}

#[test]
fn continuous_member_part_driver_uses_the_backing_vector_offset() {
    let mut h = fixture(
        "typedef struct packed {logic [1:0] head; bit [6:3] body; logic [1:0] tail;} packet_t;
         packet_t packet;
         assign packet.body[5:4]=2'b11;",
    );
    expect_finished(h.run());
    assert_eq!(h.get("packet"), "xxx11xxx");
}

#[test]
fn dynamic_packed_rows_capture_the_clipped_slice_in_a_memory_nba() {
    let mut h = fixture(
        "logic [0:1][7:4] mem[2];
         logic [3:0] observed;
         int k, row, col;
         initial begin
             mem[0]='0; mem[1]='1;
             k=0; row=0; col=3;
             mem[k][row][col+:4]<=4'b1zx1;
             observed=mem[k][row][col+:4];
             col=9; row=1; mem[k][row][col-:4]<=4'b1110;
             k=1; row=0; col=5;
             mem[0][0][7]=1;
         end",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    expect_finished(h.run());
    assert_eq!(h.get("observed"), "000x");
    assert_eq!(h.deferred_count(), 2);
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    for update in &mut h.store.deferred {
        let image = DigitalDeferredCheckpoint::capture(&h.plan, update);
        let bytes = serde_json::to_vec(&image).unwrap();
        *update = reader
            .restore_deferred(&serde_json::from_slice(&bytes).unwrap())
            .unwrap();
    }
    drop(reader);
    h.flush_nonblocking();
    assert_eq!(h.get("mem[0]"), "11zx1000");
    assert_eq!(h.get("mem[1]"), "11111111");
    use rspice_veriloga::canonical_ir::{
        cfg::CfgValueKind,
        digital::{DigitalArrayWriteSelect, IndexedOrigin},
    };
    for read in [true, false] {
        let mut plan = h.plan.clone();
        let kind = plan.processes[0]
            .function
            .values
            .iter_mut()
            .map(|value| &mut value.kind)
            .find(|kind| match kind {
                CfgValueKind::DigitalIndexedPartSelect {
                    origin: IndexedOrigin::Dynamic(_),
                    ..
                } => read,
                CfgValueKind::DigitalArrayNonblockingWrite {
                    select:
                        DigitalArrayWriteSelect::Indexed {
                            origin: IndexedOrigin::Dynamic(_),
                            ..
                        },
                    ..
                } => !read,
                _ => false,
            })
            .unwrap();
        let expected = kind.operands();
        if let CfgValueKind::DigitalArrayNonblockingWrite { select, .. } = kind {
            let mut seen = Vec::new();
            select.map_operands(&mut |id| {
                seen.push(id);
                id
            });
            assert_eq!(seen.len(), 2);
            assert!(expected.ends_with(&seen));
        }
        match kind {
            CfgValueKind::DigitalIndexedPartSelect { origin, base, .. }
            | CfgValueKind::DigitalArrayNonblockingWrite {
                select: DigitalArrayWriteSelect::Indexed { origin, base, .. },
                ..
            } => {
                let IndexedOrigin::Dynamic(row) = *origin else {
                    unreachable!()
                };
                assert!(expected.ends_with(&[row, *base]));
                *origin = IndexedOrigin::Dynamic(*base);
            }
            _ => unreachable!(),
        }
        assert!(plan.validate().is_err());
    }
}

#[test]
fn nested_format_sites_reject_corrupted_operand_windows() {
    use rspice_veriloga::canonical_ir::digital::DigitalSystemArgument as Arg;
    let h = fixture(r#"integer i; initial $display("%s %0d",$sformatf("i=%0d",i),4);"#);
    let decoded: CanonicalDigitalPlan =
        serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    decoded.validate().unwrap();
    for invalid in [0, 1, 4, u32::MAX] {
        let mut plan = decoded.clone();
        let inputs = plan.system_calls[0]
            .arguments
            .iter_mut()
            .find_map(|arg| match arg {
                Arg::Format { inputs } => Some(inputs),
                _ => None,
            })
            .unwrap();
        assert_eq!(*inputs, 2);
        *inputs = invalid;
        assert!(plan.validate().is_err());
    }
}

#[test]
fn dynamic_field_origins_validate_against_the_record_stride() {
    use rspice_veriloga::canonical_ir::{cfg::CfgValueKind, digital::IndexedOrigin};
    let mut h = fixture(
        "typedef struct packed { logic valid; logic [4:2] data; logic spare; } row_t;
         localparam row_t P[2]='{'{1,5,0},'{0,3,1}};
         logic [2:0] sample;
         integer i,j;
         initial begin
             i=1; j=1;
             sample=P[i].data[j+:3];
         end",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    expect_finished(h.run());
    assert_eq!(h.get("sample"), "11x");
    for invalid in [3, 4, 11] {
        let mut plan = h.plan.clone();
        let stride = plan.processes[0]
            .function
            .values
            .iter_mut()
            .find_map(|v| match &mut v.kind {
                CfgValueKind::DigitalIndexedPartSelect {
                    origin:
                        IndexedOrigin::Field {
                            offset: 1,
                            width: 3,
                            stride,
                            ..
                        },
                    ..
                } => Some(stride),
                _ => None,
            })
            .unwrap();
        assert_eq!(*stride, 5);
        *stride = invalid;
        assert!(plan.validate().is_err());
    }
}

#[test]
fn dynamic_rows_are_aligned_to_the_field_and_survive_deferred_restore() {
    use rspice_veriloga::canonical_ir::{cfg::CfgValueKind, digital::IndexedOrigin};
    let mut h = fixture(
        "typedef struct packed {
            logic [2:0] head;
            logic [0:1][7:4] lanes;
            logic [1:0] tail;
         } packet_t;
         packet_t word;
         logic [3:0] sample;
         integer i,j;
         initial begin
            word={3'b110,8'h00,2'b01};
            i=0; j=3;
            sample=word.lanes[i][j+:4];
            word.lanes[i][j+:4]<=4'b1zx1;
            i=1; j=9;
            word.lanes[i][j-:4]<=4'b1110;
            i='x; j=4;
            word.lanes[i][j+:4]<='1;
         end",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    expect_finished(h.run());
    assert_eq!(h.get("sample"), "000x");
    assert_eq!(h.deferred_count(), 2);
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    for update in &mut h.store.deferred {
        let image = DigitalDeferredCheckpoint::capture(&h.plan, update);
        *update = reader.restore_deferred(&image).unwrap();
    }
    drop(reader);
    h.flush_nonblocking();
    assert_eq!(h.get("word"), "11001zx100001");
    // A row must fit entirely in the field, even when the storage
    // word could accommodate more bits.
    let mut bad = h.plan.clone();
    let width = bad.processes[0]
        .function
        .values
        .iter_mut()
        .find_map(|v| match &mut v.kind {
            CfgValueKind::DigitalIndexedPartSelect {
                origin:
                    IndexedOrigin::Field {
                        offset: 2, width, ..
                    },
                ..
            } => Some(width),
            _ => None,
        })
        .unwrap();
    assert_eq!(*width, 8);
    *width = 9;
    assert!(bad.validate().is_err());
}

#[test]
fn dynamic_packed_indices_only_claim_the_statically_selected_subarray() {
    for (decl, fixed, dynamic, src, dst) in [
        ("logic [1:0][7:0] x", "x[0]", "x[1][i]", (0, 8), (8, 16)),
        ("logic [-2:-1][4:7] x", "x[-1]", "x[-2][i]", (0, 4), (4, 8)),
        (
            "logic [2:1][1:0][7:0] x",
            "x[1][1]",
            "x[2][i][2]",
            (8, 16),
            (16, 32),
        ),
        (
            "logic [2:1][1:0][7:0] x",
            "x[1][1]",
            "x[2][i][3+:2]",
            (8, 16),
            (16, 32),
        ),
        (
            "typedef struct packed {logic hi; logic [1:0][7:0] data; logic lo;} row_t; row_t x",
            "x.data[0]",
            "x.data[1][i]",
            (1, 9),
            (9, 17),
        ),
    ] {
        let mut h = fixture(&format!(
            "{decl}; int i; logic [7:0] d,out,observed;
             always_comb begin out={fixed}; {dynamic}=d; end
             always_comb observed={dynamic};
             always_comb {fixed}='1;"
        ));
        let write = expect_suspended(h.start(0));
        let read = expect_suspended(h.start(1));
        for (stop, bits) in [(&write, src), (&read, dst)] {
            let terms = event(stop);
            assert!(
                terms.contains(&DigitalSensitivityTerm {
                    signal: h.signal("x"),
                    edge: None,
                    bits: Some(bits)
                }),
                "{dynamic}: {terms:?}"
            );
            assert!(terms.contains(&DigitalSensitivityTerm::whole(h.signal("i"), None)));
        }
        expect_suspended(h.start(2));
        expect_suspended(h.resume(0, write.resume_state()));
        assert_eq!(
            h.get("out"),
            format!("{:08b}", (1u32 << (src.1 - src.0)) - 1)
        );
    }
}

#[test]
fn two_state_members_of_mixed_records_only_observe_the_selected_bits() {
    for (expr, bits) in [
        ("p.data[1]", Some((9, 17))),
        ("p.data[1][i]", Some((9, 17))),
        ("p.data[1][2]", Some((11, 12))),
        ("p.data[0][7+:3]", Some((8, 9))),
        ("p.data[1][3'bx]", None),
    ] {
        let mut h = fixture(&format!(
            "typedef struct packed {{logic hi; bit [1:0][7:0] data; logic lo;}} packet_t;
             packet_t p; int i; logic [7:0] out; always_comb out={expr};"
        ));
        let stop = expect_suspended(h.run());
        let terms = event(&stop);
        let field = terms.iter().find(|t| t.signal == h.signal("p"));
        let expected = bits.map(|bits| DigitalSensitivityTerm {
            signal: h.signal("p"),
            edge: None,
            bits: Some(bits),
        });
        assert_eq!(field, expected.as_ref(), "{expr}: {terms:?}");
        assert_eq!(
            terms.iter().any(|t| t.signal == h.signal("i")),
            expr.contains("[i]")
        );
    }
}

#[test]
fn invalid_packed_prefixes_stop_at_the_first_runtime_axis() {
    for axes in ["[0:1][0:7]", "[1:0][7:0]"] {
        let mut h = fixture(&format!(
            "logic {axes} x,out; int calls; logic d, dynamic_bit; logic [1:0] invalid;
             function automatic int pick(); begin calls++; pick=d; end endfunction
             always_comb begin calls=0; out=x; x[2][pick()]=1; end
             always_comb invalid=x[1'bx][d+:2] | x[1][9];
             always_comb dynamic_bit=x[d][4'bz];"
        ));
        h.set("x", "1010110011110000");
        let write = expect_suspended(h.start(0));
        assert_eq!(h.get("calls"), format!("{:032b}", 1));
        assert_eq!(h.get("out"), h.get("x"));
        let invalid = expect_suspended(h.start(1));
        let dynamic = expect_suspended(h.start(2));
        let d = DigitalSensitivityTerm::whole(h.signal("d"), None);
        let x = DigitalSensitivityTerm::whole(h.signal("x"), None);
        assert_eq!(event(&invalid), [d]);
        for stop in [&write, &dynamic] {
            assert_eq!(event(stop).len(), 2);
            assert!(event(stop).contains(&x) && event(stop).contains(&d));
        }
    }
}

#[test]
fn dynamic_packed_members_bound_sensitivity_and_writer_prefixes() {
    let mut h = fixture(
        "typedef struct packed {logic hi; logic [16:9] data; logic lo;} p_t;
         p_t packet;
         int k;
         logic [2:0] observed;
         always_comb observed=packet.data[k+:3];",
    );
    let stop = expect_suspended(h.run());
    let terms = event(&stop);
    assert_eq!(terms.len(), 2);
    assert!(terms.contains(&DigitalSensitivityTerm::whole(h.signal("k"), None)));
    assert!(
        terms
            .iter()
            .any(|t| t.signal == h.signal("packet") && t.bits == Some((1, 9)))
    );
    let mut h = fixture(
        "typedef struct packed {logic hi; logic [16:9] data; logic lo;} p_t;
         p_t packet;
         int k;
         always_comb packet.hi=1;
         always_comb packet.data[k+:3]='1;
         always_comb packet.lo=1;",
    );
    h.set("k", &format!("{:032b}", 8));
    for n in 0..3 {
        expect_suspended(h.start(n));
    }
    assert_eq!(h.get("packet"), "1xxxxxx111");
}

#[test]
fn indexed_member_nbas_clip_before_serialization_and_replay() {
    let mut h = fixture(
        "typedef struct packed {logic [2:0] head; logic [64:0] body; logic [2:0] tail;} packet_t;
         packet_t slots[2];
         int row, col;
         logic [3:0] saved;
         initial begin
            slots[0]='1; slots[1]='0;
            row=1; col=-2;
            slots[row].body[col+:4] <= 4'b1011;
            col=66;
            slots[row].body[col-:4] <= 4'b111z;
            saved=slots[row].body[col-:4];
            col=67; slots[row].body[col+:4] <= '1;
            slots[row].body[32]=1; slots[row].tail=3'b001;
            row=0; col=1;
         end",
    );
    h.plan = serde_json::from_slice(&serde_json::to_vec(&h.plan).unwrap()).unwrap();
    h.plan.validate().unwrap();
    expect_finished(h.run());
    assert_eq!(h.get("saved"), "xx00");
    assert_eq!(h.deferred_count(), 2);
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    for update in &mut h.store.deferred {
        let image = DigitalDeferredCheckpoint::capture(&h.plan, update);
        let bytes = serde_json::to_vec(&image).unwrap();
        *update = reader
            .restore_deferred(&serde_json::from_slice(&bytes).unwrap())
            .unwrap();
    }
    drop(reader);
    h.flush_nonblocking();
    assert_eq!(h.get("slots[0]"), "1".repeat(71));
    let middle = "0".repeat(30);
    assert_eq!(h.get("slots[1]"), format!("0001z{middle}1{middle}10001"));

    // Neither reads nor writes may use out-of-object member metadata
    // loaded from an untrusted or obsolete serialized plan.
    use rspice_veriloga::canonical_ir::{
        cfg::CfgValueKind,
        digital::{DigitalArrayWriteSelect, IndexedOrigin},
    };
    for read in [true, false] {
        let mut copy = h.plan.clone();
        let offset = copy.processes[0]
            .function
            .values
            .iter_mut()
            .find_map(|v| match &mut v.kind {
                CfgValueKind::DigitalIndexedPartSelect { origin, .. } if read => Some(origin),
                CfgValueKind::DigitalArrayNonblockingWrite {
                    select: DigitalArrayWriteSelect::Indexed { origin, .. },
                    ..
                } if !read => Some(origin),
                _ => None,
            })
            .unwrap();
        assert_eq!(*offset, IndexedOrigin::Fixed(3));
        *offset = IndexedOrigin::Fixed(u32::MAX);
        assert!(copy.validate().is_err());
    }
}

#[test]
fn dynamic_member_bit_nbas_capture_coordinates_before_checkpoint() {
    let mut h = fixture(
        "typedef struct packed {logic hi; logic [64:0] data; logic lo;} packet_t;
         packet_t slots[2];
         integer i, j;
         initial begin
             slots[0]='0; slots[1]='0;
             i=1; j=64; slots[i].data[j] <= 1;
             j=63; slots[i].data[j] <= 1'bz;
             j=-1; slots[i].data[j] <= 1;
             j=65; slots[i].data[j] <= 1;
             i=0; j=0; slots[1].data[j]=1;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.deferred_count(), 2);
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    for update in &mut h.store.deferred {
        let checkpoint = DigitalDeferredCheckpoint::capture(&h.plan, update);
        let bytes = serde_json::to_vec(&checkpoint).unwrap();
        *update = reader
            .restore_deferred(&serde_json::from_slice(&bytes).unwrap())
            .unwrap();
    }
    drop(reader);
    h.flush_nonblocking();
    assert_eq!(h.get("slots[0]"), "0".repeat(67));
    assert_eq!(h.get("slots[1]"), format!("01z{}10", "0".repeat(62)));
}

#[test]
fn record_array_member_nbas_capture_the_selected_element() {
    let mut h = fixture(
        "typedef struct packed {logic [3:0] code; logic valid;} item_t;
         item_t slots[2];
         int i;
         logic [3:0] saved;
         initial begin
             slots[0]='1; slots[1]='0;
             i=1;
             slots[i].code<=4'bz1x0;
             slots[i].valid=1;
             i=0;
             saved=slots[i].code;
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("saved"), "1111");
    assert_eq!(h.deferred_count(), 1);
    h.flush_nonblocking();
    assert_eq!(h.get("slots[0]"), "11111");
    assert_eq!(h.get("slots[1]"), "z1x01");
}

#[test]
fn foreach_keeps_each_signed_index_through_delays_and_captures_nba_targets() {
    let mut h = fixture(
        "logic [7:0] a[2:1][-1:1]; int i=27; int code, visits;
         initial begin
           foreach(a[i,j]) begin
             #1;
             visits++;
             if(j==0) continue;
             a[i][j] <= 10*i+j;
             code=code*10+(i*3+j);
             if(i==1) break;
           end
         end",
    );
    let mut outcome = h.run();
    for visits in 0..4 {
        let wait = expect_suspended(outcome);
        assert_eq!(h.get("visits"), format!("{visits:032b}"));
        let image = DigitalResumeCheckpoint::capture(wait.resume_state());
        let restored = DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default())
            .unwrap()
            .restore_thread_resume(&image, false)
            .unwrap();
        h.flush_nonblocking();
        outcome = h.resume(0, &restored);
    }
    expect_finished(outcome);
    h.flush_nonblocking();
    assert_eq!(h.get("i"), format!("{:032b}", 27));
    assert_eq!(h.get("code"), format!("{:032b}", 572));
    assert_eq!(h.get("a[2][-1]"), "00010011");
    assert_eq!(h.get("a[2][1]"), "00010101");
    assert_eq!(h.get("a[1][-1]"), "00001001");
    assert_eq!(h.get("a[1][1]"), "xxxxxxxx");
}

#[test]
fn foreach_maps_omissions_to_axes_and_iterates_packed_dimensions_in_order() {
    let mut h = fixture(
        "logic [1:0] a[0:1][3:1]; logic [1:0][3:1] x;
         int n, m, k, dropped, outer, order;
         initial begin
           foreach(a[,j]) n=n*10+j;
           foreach(a[i,]) m=m*10+(i+1);
           foreach(a[,,b]) k=k*10+(b+1);
           foreach(a[i,j,b]) outer+=1;
           foreach(a[]) dropped+=1;
           foreach(a[,,]) dropped+=1;
           foreach(x[i,j]) order=order*10+(3*i+j);
         end",
    );
    expect_finished(h.run());
    for (signal, value) in [
        ("n", 321),
        ("m", 12),
        ("k", 21),
        ("outer", 12),
        ("dropped", 0),
        ("order", 654321),
    ] {
        assert_eq!(h.get(signal), format!("{value:032b}"), "{signal}");
    }
}

#[test]
fn a_read_only_integer_indexes_zero_initialized_two_state_memory_at_time_zero() {
    let mut h = fixture(
        "integer i=1; bit [1:0] slots[2]; wire [3:0] word = {1'b1,slots[i],slots[1][0]};
         wire [1:0] fixed = slots[0];",
    );
    assert!(h.plan.analog_probes.is_empty());
    for i in 0..h.plan.processes.len() {
        h.start(i);
    }
    h.resolve_drivers();
    assert_eq!(h.get("word"), "1000");
    assert_eq!(h.get("fixed"), "00");
}

#[test]
fn expression_updates_commit_now_and_capture_the_old_value_for_nbas() {
    let mut h = fixture(
        "real x, before_step, after_step;
         logic [3:0] i, a, b;
         initial begin
             i=15; x=2.75;
             before_step=x++; a<=i++;
             #1;
             after_step=--x; b<=--i;
         end",
    );
    let wait = expect_suspended(h.run());
    assert_eq!([h.get_real("before_step"), h.get_real("x")], [2.75, 3.75]);
    assert_eq!(h.get("i"), "0000");
    h.flush_nonblocking();
    assert_eq!(h.get("a"), "1111");
    expect_finished(h.resume(0, wait.resume_state()));
    assert_eq!([h.get_real("after_step"), h.get_real("x")], [2.75, 2.75]);
    assert_eq!(h.get("i"), "1111");
    h.flush_nonblocking();
    assert_eq!(h.get("b"), "1111");
}

// IEEE 1800-2017 6.21. Slang and Verilator give automatic block
// variables their default on each entry. Icarus 13 retains uninitialized
// locals between iterations as it would in a static function.
#[test]
fn automatic_block_locals_start_fresh_on_each_entry() {
    let mut h = fixture(
        "logic [7:0] live, folded, retained;
         function automatic integer f();
             integer y;
             y=0;
             repeat (3) begin : body
                 bit [3:0] count;
                 bit [3:0] pair[2];
                 real r;
                 logic [3:0] fresh;
                 logic [3:0] words[-5:10];
                 count++;
                 r=r+1.0;
                 if (fresh===4'bx && words[4]===4'bx)
                     y=10*y+count+pair[1]+$rtoi(r)-1;
                 else y=0;
                 pair[1]=5; fresh=1; words[4]=1;
             end
             return y;
         endfunction
         function static integer keep();
             integer y;
             y=0;
             repeat (3) begin : body
                 bit [3:0] count;
                 count++;
                 y=10*y+count;
             end
             return y;
         endfunction
         localparam integer F=f();
         initial begin live=f(); folded=F; retained=keep(); end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("live"), "01101111"); // 111
    assert_eq!(h.get("folded"), h.get("live"));
    assert_eq!(h.get("retained"), "01111011"); // 123
}

#[test]
fn automatic_array_resets_keep_interpreter_steps_bounded() {
    use rspice_veriloga::canonical_ir::digital_eval::start_with_limit;
    let mut h = fixture(
        "logic [7:0] q;
         function automatic integer f();
             integer y;
             y=0;
             repeat(10) begin : body
                 bit a[255:-3];
                 if (!(a[255] | a[14] | a[-3])) y++;
                 a[255]=1; a[14]=1; a[-3]=1;
             end
             return y;
         endfunction
         initial q=f();",
    );
    let result = start_with_limit(&h.plan, &h.plan.processes[0], &mut h.store, 512).unwrap();
    expect_finished(result);
    assert_eq!(h.get("q"), "00001010");
}

#[test]
fn an_automatic_block_resets_on_entry_but_not_after_a_delay() {
    let mut h = fixture(
        "logic [7:0] q;
         task automatic run();
             repeat(2) begin : body
                 bit [3:0] count;
                 count++;
                 #1;
                 q=q*10+count;
             end
         endtask
         initial begin q=0; run(); end",
    );
    let first = expect_suspended(h.run());
    let second = expect_suspended(h.resume(0, first.resume_state()));
    assert_eq!(h.get("q"), "00000001");
    let image = DigitalResumeCheckpoint::capture(second.resume_state());
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    let restored = reader.restore_thread_resume(&image, false).unwrap();
    expect_finished(h.resume(0, &restored));
    assert_eq!(h.get("q"), "00001011");
}

#[test]
fn explicit_static_block_locals_initialize_once_across_loop_iterations() {
    let mut h = fixture(
        "logic [7:0] q;
         initial repeat (3) begin
            static integer count = 2;
            static bit flip = 0;
            count += 2;
            flip = ~flip;
            q = {flip,count[6:0]};
         end",
    );
    expect_finished(h.run());
    assert_eq!(h.get("q"), "10001000");
}
