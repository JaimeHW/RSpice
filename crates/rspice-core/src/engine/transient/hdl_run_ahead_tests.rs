//! The HDL run-ahead measured through whole transient runs: a copy of the
//! digital kernel kept from one accepted point to the next answers as one
//! taken afresh at every point.

use crate::xspice::verilog::RESTART_AHEAD_EVERY_POINT;

/// A 1 MHz counter whose bit `bit` drives an RC, with a second process
/// that reads the RC's node each microsecond and a converter on the bit.
fn run(bit: u32, restart: bool) -> super::TransientResult {
    const SOURCE: &str = "`include \"disciplines.vams\"\n\
                          `timescale 1ns/1ps\n\
                          module cnt(f, q);\n\
                          \x20 input f; output q; electrical f;\n\
                          \x20 reg clk; reg [15:0] cnt; integer seen;\n\
                          \x20 parameter integer BIT = 0;\n\
                          \x20 assign q = cnt[BIT];\n\
                          \x20 initial begin clk = 0; cnt = 0; seen = 0; end\n\
                          \x20 always #500 clk = ~clk;\n\
                          \x20 always @(posedge clk) cnt <= cnt + 1;\n\
                          \x20 always #3000 if (V(f) > 0.4) seen = seen + 1;\n\
                          endmodule\n";
    let directory = std::env::temp_dir().join(format!(
        "rspice-run-ahead-{bit}-{restart}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("cnt.vams");
    std::fs::write(&path, SOURCE).unwrap();
    let deck = format!(
        "run ahead\n.hdl \"{}\"\n.param vcc=1.8\nxc f q cnt BIT={bit}\n\
         r1 q f 10k\nc1 f 0 1n\n.tran 1u 60u\n.end\n",
        path.display().to_string().replace('\\', "/")
    );
    let netlist = crate::Netlist::parse(&deck).unwrap();
    RESTART_AHEAD_EVERY_POINT.with(|flag| flag.set(restart));
    let result = crate::Engine::default().run_tran(&netlist, 60e-6, 1e-6);
    RESTART_AHEAD_EVERY_POINT.with(|flag| flag.set(false));
    let _ = std::fs::remove_dir_all(&directory);
    result.unwrap()
}

/// A run-ahead kept from one accepted point to the next answers what one
/// started afresh at every point answers: the same points and the same
/// values, to the bit. What the wheel reports depends on the committed
/// store alone, which is what lets a resumed run take the uninterrupted
/// run's steps.
#[test]
fn a_kept_run_ahead_answers_as_one_restarted_at_every_point() {
    for bit in [0, 3, 15] {
        let kept = run(bit, false);
        let restarted = run(bit, true);
        let bits = |values: &[f64]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bits(&kept.time),
            bits(&restarted.time),
            "bit {bit}: the points"
        );
        for (column, (kept, restarted)) in kept.voltages.iter().zip(&restarted.voltages).enumerate()
        {
            assert_eq!(bits(kept), bits(restarted), "bit {bit}: column {column}");
        }
    }
}
