//! Four-state real resolution, events and exact state transport.

use super::*;
use rspice_veriloga_runtime::real_net::RealSlot;

#[test]
fn signed_zero_refreshes_continuous_assignments_without_firing_numeric_events() {
    let source = r#"module tb;
  real x;
  wreal phase;
  wire [63:0] bits;
  integer wakes = 0;
  assign bits = $realtobits(x);
  assign phase = $atan2(x, -1.0);
  always @(x) wakes = wakes + 1;
  initial begin
    x = 0.0;
    #1 x = -0.0;
    #1 $display("%h %b %0d", bits, phase < 0.0, wakes);
    x = 0.0;
    #1 $display("%h %b %0d", bits, phase < 0.0, wakes);
  end
endmodule"#;
    assert_eq!(
        both_orders(source),
        "8000000000000000 1 0\n0000000000000000 0 0\n"
    );
}

#[test]
fn real_state_macros_keep_their_semantics_without_a_four_state_net() {
    let source = r#"module tb;
  real z, x, fault;
  function real plus_one(input real arg);
    plus_one=arg+1.0;
  endfunction
  initial begin
    z=`wrealZState;
    x=`wrealXState;
    fault=0.0/0.0;
    $display("%g %b %b %b %g %g %g", z, z==`wrealZState, z!=`wrealZState, z<1.0, z+1.0, 1.0-z, -z);
    $display("%g %b %b %b %g %g %g", x, x==`wrealXState, x!=z, 1.0>=x, x*2.0, 1.0/z, plus_one(z));
    $display("%b %b %b %b %b", fault==fault, fault!=fault, fault==x, fault==z, fault<1.0);
    $display("%g %g %b", plus_one(2.0), -1.5, -0.0==0.0);
  end
endmodule"#;
    for declaration in ["", "wreal4state unused;"] {
        let design = source.replace("module tb;", &format!("module tb; {declaration}"));
        assert_eq!(
            both_orders(&design),
            "z 1 0 x x x x\nx 1 1 x x x x\n0 1 0 0 0\n3 -1.5 1\n"
        );
    }
}

#[test]
fn numeric_undriven_and_z_are_distinct_from_ordinary_wreal_zero() {
    let source = "module dut(input d, output wreal4state n, output wreal4state open_net, output wreal ordinary); assign n=1.0; endmodule";
    let stimulus = DigitalStimulus {
        module: None,
        inputs: vec![port("d", 1)],
        outputs: vec![real_port("n"), real_port("open_net"), real_port("ordinary")],
        clock: None,
        step: 10,
        settle: 5,
        vectors: vectors(&[&["0"]]),
    };
    assert_eq!(
        rows(&run_digital_verilog(source, &stimulus).unwrap()),
        ["n=1.0 open_net=z ordinary=0.0"]
    );
}

const SOURCE: &str = r#"`timescale 1ns/1ns
module source(inout wreal4state p,input on,input bad);
  assign p=on ? (bad ? 2.0 : 1.0) : `wrealZState;
endmodule
module tb;
  wreal4state shared;
  reg a=0,b=0,bad=0,inject=0;
  source left(shared,a,1'b0);
  source right(shared,b,bad);
  assign shared=inject ? `wrealXState : `wrealZState;
  initial begin
    #1 a=1;
    #1 b=1;
    #1 bad=1;
    #1 a=0;
    #1 inject=1;
    #1 b=0;
    #1 inject=0;
    #1 a=1;
  end
  always @(shared) $display("%0d %0g %b %b",$time,shared,shared==`wrealXState,shared==`wrealZState);
endmodule"#;

#[test]
fn ambiguous_real_branches_keep_equal_tags_and_distinguish_ordinary_numeric_results() {
    let source = r#"module tb;
  reg guard;
  wreal4state a,b,c;
  wreal plain;
  assign a=guard ? `wrealZState : `wrealZState;
  assign b=guard ? 1.0 : `wrealZState;
  assign c=guard ? `wrealXState : 2.0;
  assign plain=guard ? 1.0 : 2.0;
  initial #1 $display("%0g %0g %0g %0g",a,b,c,plain);
endmodule"#;
    assert_eq!(both_orders(source), "z x x 0\n");
}

#[test]
fn equal_and_conflicting_drivers_warn_and_only_state_changes_wake() {
    let report = bench(SOURCE, &[]);
    assert_eq!(
        stdout(&report),
        "1 1 0 0\n3 x 1 0\n4 2 0 0\n5 x 1 0\n7 z 0 1\n8 1 0 0\n"
    );
    let warnings: Vec<_> = report
        .records
        .iter()
        .filter(|r| r.text.contains("multiple non-Z drivers"))
        .map(|r| r.tick)
        .collect();
    assert_eq!(warnings, [2, 3, 5]);
    assert_eq!(both_orders(SOURCE), stdout(&report));
}

#[test]
fn simultaneous_nba_changes_release_conflicting_drivers_and_recover() {
    let source = r#"module tb;
  reg left=0, right=0;
  wreal4state bus;
  assign bus = left ? 0.0 : `wrealZState;
  assign bus = right ? 1.5 : `wrealZState;
  initial begin
    #1 left <= 1; right <= 1;
    #1 $display("%0g",bus); left <= 0; right <= 0;
    #1 $display("%0g",bus); left <= 1;
    #1 $display("%0g",bus); left <= 0; right <= 1;
    #1 $display("%0g",bus);
  end
endmodule"#;
    assert_eq!(both_orders(source), "x\nz\n0\n1.5\n");
}

#[test]
fn dumpvars_uses_a_separate_state_code_and_preserves_colliding_names() {
    use super::files::{bench_in, run_directory, written};
    use crate::io::vcd::{VcdBit, VcdValue, parse_vcd_bytes_with_limits};
    let dir = run_directory("real-states");
    let source = r#"`timescale 1ns/1ns
module tb;
  reg d, fault, n$state;
  wreal4state n;
  assign n=n$state ? (1.0/0.0) : (fault ? `wrealXState : (d ? 1.5 : `wrealZState));
  initial begin
    d=0; fault=0; n$state=0;
    $dumpfile("states.vcd"); $dumpvars(0,n,n$state);
    #1 d=1; #1 d=0; #1 d=1; #1 fault=1; #1 n$state=1;
  end
endmodule"#;
    let report = bench_in(&dir, source, false);
    let text = written(&report, "states.vcd");
    let trace =
        parse_vcd_bytes_with_limits(text.as_bytes(), crate::resource::ResourceLimits::default())
            .unwrap();
    let changes = |name: &str| {
        trace
            .signals
            .iter()
            .find(|s| s.variables.iter().any(|v| v.name == name))
            .unwrap_or_else(|| panic!("missing {name}: {text}"))
            .changes
            .iter()
            .map(|c| (c.tick, c.value.clone()))
            .collect::<Vec<_>>()
    };
    let logic = |bit| VcdValue::Logic(vec![bit]);
    assert_eq!(
        changes("n"),
        [(1, VcdValue::Real(1.5)), (3, VcdValue::Real(1.5))]
    );
    assert_eq!(
        changes("n$state"),
        [(0, logic(VcdBit::Zero)), (5, logic(VcdBit::One))]
    );
    assert_eq!(
        changes("n$state$"),
        [
            (0, logic(VcdBit::HighImpedance)),
            (1, logic(VcdBit::One)),
            (2, logic(VcdBit::HighImpedance)),
            (3, logic(VcdBit::One)),
            (4, logic(VcdBit::Unknown)),
            (5, logic(VcdBit::Zero)),
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tagged_drives_and_net_state_restore_together() {
    let plan = rspice_veriloga::VerilogACompiler::default()
        .compile_canonical_ir_module(SOURCE, Some("tb"))
        .unwrap()
        .digital;
    let mut host = DigitalHost::new(
        &plan,
        TimeResolution::new(-9).unwrap(),
        SchedulerLimits::default(),
    );
    host.start().unwrap();
    let net = host.signal("shared").unwrap();
    host.advance_to(3).unwrap();
    host.drain_hdl_output();
    let image = host.checkpoint(Default::default()).unwrap();
    let bytes = serde_json::to_string(&image).unwrap();
    assert!(
        bytes.contains("RealUnknown") && bytes.contains("RealHighImpedance"),
        "{bytes}"
    );
    let saved = serde_json::from_str(&bytes).unwrap();
    let mut resumed = host
        .fresh()
        .restored_checkpoint(&saved, Default::default())
        .unwrap();
    for (tick, expected) in [
        (3, RealSlot::X),
        (4, RealSlot::from_abi(2.0)),
        (5, RealSlot::X),
        (6, RealSlot::X),
        (7, RealSlot::Z),
        (8, RealSlot::from_abi(1.0)),
    ] {
        host.advance_to(tick).unwrap();
        resumed.advance_to(tick).unwrap();
        for h in [&host, &resumed] {
            assert_eq!(
                RealSlot::from_abi(h.read_real(net).unwrap()),
                expected,
                "tick {tick}"
            );
        }
        assert_eq!(host.drain_hdl_output(), resumed.drain_hdl_output());
    }
}
