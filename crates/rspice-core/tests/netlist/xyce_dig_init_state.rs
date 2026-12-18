//! Xyce `.OPTIONS DEVICE DIGINITSTATE` and the IC1/IC2 output states of the
//! DIG flip-flops and latch, at the operating point, through the engine.
//!
//! Xyce's `setIC` (N_DEV_Digital.C:2627-2678) runs after the truth table on
//! every DCOP load: an output's own IC wins, then DIGINITSTATE 0 clears and 1
//! sets, and 2 and 3 keep the truth table's value. DIGINITSTATE 2 also drives
//! an output with no IC of its own to both rails for the operating point,
//! through S0RLO low and S1RHI high (N_DEV_Digital.C:1090-1097).

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;

/// The corpus DIG card: 5 Ω to the driven rail and 200 Ω to the other.
const DIG_CARD: &str = ".model dmod dig (clo=1p chi=1p cload=1p rload=1k \
     s0rlo=5 s0rhi=200 s0tsw=5n s0vlo=-1 s0vhi=1.8 \
     s1rlo=200 s1rhi=5 s1tsw=5n s1vlo=1 s1vhi=3 delay=20n)";

/// Every output carries a 100 kΩ load to ground; the supply is 3 V.
const G_LOAD: f64 = 1.0 / 100.0e3;
const VDD: f64 = 3.0;

/// The output voltage of a divider that pulls to the 3 V rail through
/// `r_high` and to ground through `r_low`, into the 100 kΩ load.
fn divider(r_high: f64, r_low: f64) -> f64 {
    VDD / r_high / (1.0 / r_high + 1.0 / r_low + G_LOAD)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Level {
    Low,
    High,
    Unknown,
}

impl Level {
    fn volts(self) -> f64 {
        match self {
            Self::High => divider(5.0, 200.0),
            Self::Low => divider(200.0, 5.0),
            // S1RHI to the rail, S0RLO to ground.
            Self::Unknown => divider(5.0, 5.0),
        }
    }
}

/// The engine's own absolute Newton tolerance, VNTOL: the networks are linear
/// once the logic states settle, so the solve lands within it.
const VNTOL: f64 = 1.0e-6;

/// One of each sequential part, every one with an asserted clear (CLRB low,
/// PREB high) and the TFF with T high, so the truth table gives Q low for the
/// DFF, latch and JKFF and Q high for the TFF.
fn deck(option: &str, extra: &str) -> String {
    format!(
        "* DIGINITSTATE at the operating point\n\
         {option}\n\
         vdpwr dpwr 0 3\n\
         vpre pre 0 3\n\
         vclr clr 0 0\n\
         vclk clk 0 0\n\
         vd d 0 3\n\
         vk k 0 0\n\
         udff dff dpwr 0 pre clr clk d dq dqb dmod\n\
         udl dltch dpwr 0 pre clr clk d lq lqb dmod\n\
         ujk jkff dpwr 0 pre clr clk d k jq jqb dmod\n\
         utff tff dpwr 0 d clk tq tqb dmod\n\
         {extra}\n\
         rdq dq 0 100k\n rdqb dqb 0 100k\n\
         rlq lq 0 100k\n rlqb lqb 0 100k\n\
         rjq jq 0 100k\n rjqb jqb 0 100k\n\
         rtq tq 0 100k\n rtqb tqb 0 100k\n\
         {DIG_CARD}\n\
         .op\n\
         .end\n"
    )
}

fn op_voltages(deck: &str, nodes: &[&str]) -> Vec<f64> {
    let netlist = Netlist::parse(deck).unwrap_or_else(|err| panic!("deck parses: {err}"));
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("operating point solves");
    nodes
        .iter()
        .map(|node| {
            op.try_voltage_named(node)
                .unwrap_or_else(|| panic!("node {node} missing from {:?}", op.node_names))
        })
        .collect()
}

fn assert_levels(deck: &str, expected: &[(&str, Level)], label: &str) {
    let nodes = expected.iter().map(|(node, _)| *node).collect::<Vec<_>>();
    for ((node, level), volts) in expected.iter().zip(op_voltages(deck, &nodes)) {
        assert!(
            (volts - level.volts()).abs() <= VNTOL,
            "{label}: {node} is {volts} V, expected {level:?} at {} V",
            level.volts()
        );
    }
}

#[test]
fn dig_init_state_sets_every_flip_flop_and_latch_at_the_operating_point() {
    use Level::{High, Low, Unknown};
    let truth = [
        ("dq", Low),
        ("dqb", High),
        ("lq", Low),
        ("lqb", High),
        ("jq", Low),
        ("jqb", High),
        ("tq", High),
        ("tqb", Low),
    ];
    let every = |q: Level, qb: Level| {
        ["d", "l", "j", "t"]
            .iter()
            .flat_map(|part| [(format!("{part}q"), q), (format!("{part}qb"), qb)])
            .collect::<Vec<_>>()
    };
    let cases = [
        (
            "",
            truth
                .map(|(node, level)| (node.to_string(), level))
                .to_vec(),
        ),
        (
            ".options device diginitstate=3",
            truth
                .map(|(node, level)| (node.to_string(), level))
                .to_vec(),
        ),
        (".options device diginitstate=0", every(Low, High)),
        (".options device diginitstate=1", every(High, Low)),
        (".options device diginitstate=2", every(Unknown, Unknown)),
    ];
    for (option, expected) in cases {
        let expected = expected
            .iter()
            .map(|(node, level)| (node.as_str(), *level))
            .collect::<Vec<_>>();
        assert_levels(&deck(option, ""), &expected, option);
    }
}

#[test]
fn an_output_ic_overrides_dig_init_state_and_the_list_form_sets_both() {
    use Level::{High, Low, Unknown};
    // IC1 alone sets Q; QBAR still follows DIGINITSTATE.
    let one = deck(
        ".options device diginitstate=0",
        "udff2 dff dpwr 0 pre clr clk d xq xqb dmod ic1=true\n\
         utff2 tff dpwr 0 d clk yq yqb dmod ic2=true\n\
         rxq xq 0 100k\n rxqb xqb 0 100k\n ryq yq 0 100k\n ryqb yqb 0 100k",
    );
    assert_levels(
        &one,
        &[("xq", High), ("xqb", High), ("yq", Low), ("yqb", High)],
        "IC1/IC2 over DIGINITSTATE=0",
    );
    // IC=<Q>,<QBAR> is Xyce's vector form of IC1 and IC2; under
    // DIGINITSTATE=2 an output with its own IC leaves the X state.
    let list = deck(
        ".options device diginitstate=2",
        "udff2 dff dpwr 0 pre clr clk d xq xqb dmod ic=true,true\n\
         ujk2 jkff dpwr 0 pre clr clk d k yq yqb dmod ic2=false\n\
         rxq xq 0 100k\n rxqb xqb 0 100k\n ryq yq 0 100k\n ryqb yqb 0 100k",
    );
    assert_levels(
        &list,
        &[("xq", High), ("xqb", High), ("yq", Unknown), ("yqb", Low)],
        "IC list form under DIGINITSTATE=2",
    );
}

#[test]
fn an_invalid_dig_init_state_is_warned_and_runs_as_the_default() {
    let deck = deck(".options device diginitstate=4", "");
    let netlist = Netlist::parse(&deck).expect("deck parses");
    assert_eq!(netlist.options.digital_init_state, Some(3));
    assert!(
        netlist.diagnostics.iter().any(|diagnostic| diagnostic
            .message
            .contains("Invalid DIGINITSTATE: 4. Setting to default DIGINITSTATE: 3")),
        "{:?}",
        netlist.diagnostics
    );
}
