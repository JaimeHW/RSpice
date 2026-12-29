//! One transient deck per case, each carrying all three device families at
//! once: native SPICE primitives, XSPICE code models on event nets, and
//! Verilog-A/AMS modules on the runtime — the generated `diode_cmc` card too
//! where the build has it.
//!
//! Nothing else in the tree runs the three families together, so the cases
//! here are the only place a change that is correct for one family and wrong
//! for another shows up. Two kinds of case live in this file:
//!
//! * live assertions, which pin behaviour that is correct today, and
//! * `#[ignore]`d assertions, which state the CORRECT expectation for a defect
//!   that is open. An ignored case is expected to FAIL under `-- --ignored`
//!   until the defect is fixed; when it passes, delete the attribute.
//!
//! # The sequence golden, and what it is worth
//!
//! Decks A and C2 each pin a point count and an FNV-1a hash over the accepted
//! time grid and over every node waveform, through the one fingerprint in
//! `common/determinism_fingerprint.rs` that every mixed suite pins with. A
//! golden of this kind proves self-agreement and nothing else: it says the
//! route reproduces its own answer, not that the answer is physically right.
//! Read it as a tripwire for an unintended change of the accepted grid, never
//! as an oracle — and see the cross-process cases at the foot of this file for
//! what makes it worth more than a point count.
//!
//! ## Regenerating the goldens
//!
//! Set `RSPICE_TRI_FAMILY_EMIT=1` and run the file with `--nocapture`. Every
//! pinned quantity prints as `TRIFAMILY <key>=<value>` and no pinned equality
//! is asserted, so one run prints the complete set for the route it was built
//! with. Copy the printed values into the constants below — per route, because
//! the interpreter and the x64 JIT are separate routes and may land on
//! different grids — and re-run without the variable.

use super::determinism_fingerprint;
use super::digital_trace_invariants;

use determinism_fingerprint::{
    EMIT_ENV, Fingerprint, assert_fingerprints_survive_new_processes, assert_grid_survives_a_nudge,
    emitting, fingerprint, pin_grid,
};
use rspice_core::engine::TransientResult;
use rspice_core::xspice::DigitalState;
use rspice_core::{Engine, Netlist};
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

//=============================================================================
// Pinned values, measured on the lane base
//=============================================================================

/// Whether the generated `diode_cmc` card is in this build. The deck carries
/// the card only when it is, so the goldens below are the with-card numbers
/// and are asserted only in that configuration.
const DIODE_CMC: bool = cfg!(feature = "veriloga-model-diode-cmc");

/// Deck A's accepted grid, re-measured after R2.24 ended the last of the three
/// retry ladders the deck carried. 1458 points before R2.14, 1270 after it and
/// 1132 now, and every point either change stopped taking is accounted for
/// instant by instant in the trace.
///
/// R2.14 ended two of the ladders:
///
/// * the mixed module's D/A output left the voltage-LTE norm, which ended the
///   six ladders at its own edges (0.05, 10.05 … 50.05 ns; 54/73/56/73/55/73
///   rejections, and the 50 accepted points below ten femtoseconds they left
///   behind while doubling back up), and
/// * the native estimator now restarts predictor history at a breakpoint,
///   which ended the twelve ladders at the far end of each `y` ramp (x.x65 ns;
///   51-68 rejections and 54 more sub-femtosecond points).
///
/// R2.24 ended the third, which was that restart's own first step: one point of
/// history predicts a constant at any width, so the estimate there was the
/// step's own increment and the width that satisfied it was
/// `(abstol + reltol·|v|)/slope` rather than anything the physics asked for.
/// All 1035 rejections the deck had left were that one step, all of them on
/// `p`, and they split by the level the `y` ramp left:
///
/// * 458 on a ramp leaving 3.3 V, where `|v|` is 1.65 V and the demand is
///   1.0006e-13 s. One timepoint spent 46 retries walking 2.42e-13 s down to
///   it, because the resize law aimed at the tolerance instead of inside it,
///   and left 3 accepted points per ramp — 18 over the run.
/// * 577 on a ramp leaving 0 V, where `|curr − pred|` and the reference
///   `max(|curr|, |pred|)` are the same number, so the reference floors at
///   `abstol/reltol` and the demand is `abstol/slope` = 6.07e-17 s. These were
///   every one of the 78 accepted steps below ten femtoseconds, and left 20
///   accepted points per ramp — 120 over the run.
///
/// Both corners are now taken at the controller's own proposal, 2.42e-13 s and
/// 1.70e-13 s, and 1.697e-13 s is the smallest step the whole run accepts.
///
/// Nothing else in this file moved: deck C2 keeps its pinned point count, deck
/// E its sampled voltages, and deck A its pinned analog solution at every
/// digital instant.
///
/// Re-measured at 1139. Main had drifted to 1166 since 2f5a150284
/// gave the explicit converters root detection: `a_adc` lands its 1.6 V root
/// with V exactly at `in_low`, its move to `x` is then a root at that point
/// itself and is landed one hard minimum later, and the restart after that
/// landing was capped at twice its 1e-20 s width and doubled out of the floor
/// over 20 accepted points (D10). It now restarts from the proposal the event
/// interrupted. The left-limit D/A drive (D9) adds one landing after each of
/// the six `q` edges, where the interval leaving the edge asks its crossing
/// one hard minimum past it first. 1132 + those 7 single landings is 1139,
/// and every accepted step below 1e-14 s is one of them.
///
/// Re-measured at 1157 when zero-time D/A edges began completing at a
/// breakpoint one picosecond past their instant. Each of the six `q` edges
/// trades its hard-minimum landing for that completion, and gains three
/// points: `a_adc`'s `in_high` crossing on the clock ramp, 1.5 ps after the
/// edge, now interrupts the 2.42 ps step resumed after the completion, and
/// the restart after that root is a tenth of it, where the hard-minimum
/// landing had restored the edge's 24 ps approach. 1139 + 6 × 3 is 1157.
///
/// Re-measured at 1156 when a scaled number became the double nearest its
/// decimal: the clock's `0.1n` edges are 1e-10, where they were
/// 1.0000000000000002e-10, and its `4.9n` width 4.9e-9, where it was
/// 4.900000000000001e-9. The run with those two old doubles written into the
/// deck reproduces 1157 and the previous grid hash bit for bit. That run takes
/// one solver-floor step and dates the first `d_clk` instant 1e-20 s later;
/// the decimal deck takes none.
///
/// Re-measured at 1156 points, grid 7665aafb3056dd2f (was 4ae14cf492891c88),
/// when a coupled converter's event began to be dated at the crossing its root
/// located rather than at the landing, then one representable instant past it.
/// Every `d_clk` edge moves one ulp earlier — the 1.7 V fall that publishes
/// `x` at 6.04848484848484880e-9 s now does so at 6.04848484848484798e-9 s —
/// and the 713 points downstream of the edges (the inverter's, the DAC's
/// ramp corners, the steps between them) move by the same ulp. The count and
/// the step sequence are unchanged. Linux x64 measured the same hash.
///
/// Re-measured at 1072 points, grid c9c0f44b35dacca1, when a coupled
/// code-model event that no analog-output instance reads began landing
/// without restarting the integrator. Each of the twelve clock crossings
/// publishes `d_clk`'s `x` and then its new level 3 ps apart, and only the
/// inverter reads `d_clk`; each crossing used to restart at first order and a
/// tenth of the step, and now takes 7 fewer points in the half nanosecond
/// between the crossing and the inverter's edge. 1156 − 12 × 7 is 1072. Every
/// `d_clk` and `d_inv` event lands at the same instant, bit for bit. Linux x64
/// measured the same hash.
///
/// Re-measured at 1072 points, grid c0f4164f8b204e03 (was c9c0f44b35dacca1),
/// when a converter root began landing past its crossing by half the window an
/// interpolated crossing is trusted to (`root_landing`), not one representable
/// instant. Each of the twelve clock edges lands its first root 31 to 58 ulps
/// later, about 32 × EPSILON of its time, and the points from that landing to
/// the pulse corner 0.1 ns on move with it: 12 on a rising edge, 8 on a
/// falling one, 120 in all, 3.4e-25 s later at the first edge and 3.8e-22 s at
/// the last. The count and the step sequence are unchanged, and every `d_clk`
/// and `d_inv` event, dated at its located crossing, lands at the same
/// instant, bit for bit. The module's `clk` edges and the `q` toggles they
/// clock come from a zero-delay converter, which cannot date an edge before
/// the instant it decides on, so they move with the 1.65 V landing, now
/// where `clk` reads past the threshold. Linux x64 measured the same hash.
///
/// After a digital-only landing the controller resumes the step it cut.
/// On each of 12 clock edges, `d_clk` resolves 3.03 ps after entering X.
/// The next step is now 100 ps instead of 6.06 ps. Before the inverter
/// switches, four interior points replace eight on an otherwise flat
/// interval. All 976 other points and all 70 digital records keep their
/// exact times. Both the VM and native JIT give 1072 − 12 × 4 = 1024.
///
/// Re-measured at 1024 points, grid 8010023fa2279be5 (was 99a5f9dff6effb38),
/// when a PULSE edge began to be interpolated between its two corners on their
/// scheduled clocks. The clock's ramps round differently in the last place, and
/// so do the crossings found on them: 72 points, on the clock edges and in the
/// nanosecond after them, land one to three representable instants earlier. The
/// count and the other 952 points are unchanged. Linux x64 measured the same
/// hash.
const DECK_A_POINTS: usize = 1024;
const DECK_A_GRID_HASH: u64 = 0x8010_023f_a227_9be5;

// Deck A pins its point count and grid hash, not a hash of its node waveforms.
// Its generated diode and its sources run through the platform's libm, which
// glibc and the Windows CRT do not round alike: once the default dialect began
// solving breakpoint landings with the sources at their left limit, the
// Windows and Linux waveform hashes parted (f71957e00972fbf6 against
// 8deca2f75d04a324) on the same 1157 points and the same grid. The waveforms
// are held instead by value:
// `deck_a_digital_instants_keep_their_pre_fix_analog_solution` pins the
// analog solution at every digital instant to 1 uV, and the fresh-process
// check below still compares all three records on the platform that runs it.

const DECK_C2_POINTS: usize = 275;

/// Deck C2's accepted grid and analog solution, first measured 2026-09-13.
///
/// The point count is the one this file has pinned since R2.2; the two hashes
/// are new, and they are what turns "the load did not multiply the grid" into
/// "the unloaded deck lands on the same grid, at the same levels, every time".
/// Deck C2 carries two mixed modules and no native source at all, so it is the
/// one deck here whose whole timeline is the discrete halves' schedule.
///
/// The voltage hash was re-measured for the left-limit D/A drive:
/// the same 265 points on the same grid, every event bit-identical, and `c`
/// against its 10k-loaded drive, held from before each edge on the edge's own
/// point, worst 3.2934 V -> 6.6e-14 V.
///
/// Re-measured, 265 -> 275, when zero-time D/A edges began completing at a
/// breakpoint one picosecond past their instant: `c`'s ten edges each add
/// that completion.
///
/// The grid hash was re-measured when an HDL tick's seconds became the double
/// nearest its decimal (`ticks / 1e9` where it was `ticks * 1e-9`): the same
/// 275 points, each event and grid point at most one ulp from before, and the
/// voltage hash unchanged. The 100 ns toggle now lands on the 100 ns stop and
/// is recorded, where one ulp past it was dropped.
///
/// The deck now pins its point count and grid alone, as deck A does: when the
/// transient stopped putting the 1e-15 S nodal floor on every node, the same
/// points and grid held and only the voltage hash moved (with the floor put
/// back, the earlier hash). That hash was measured on one platform only, and
/// a voltage hash is a pin per platform ([`pin_grid`]); the deck's event and
/// level assertions hold its waveforms.
const DECK_C2_GRID_HASH: u64 = 0x82bb_8a6e_41ad_1f88;

/// Deck C2's pinned records, for the cross-process check.
fn deck_c2_records() -> Vec<(String, String)> {
    vec![
        ("deck_c2_points".to_string(), DECK_C2_POINTS.to_string()),
        (
            "deck_c2_grid_hash".to_string(),
            format!("{DECK_C2_GRID_HASH:016x}"),
        ),
    ]
}

/// Deck A's `d_clk` transitions, as the route dated them BEFORE the R2.2
/// refinement fix moved the accepted grid.
///
/// The grid is not the physics. Every quantity below is measured on the
/// pre-fix run and re-asserted after it, so a change that moves the accepted
/// timepoints has to leave the analog solution where it found it.
const DECK_A_DIGITAL_INSTANTS: &[f64] = &[
    1.05e-9,
    1.052501199058232e-9,
    6.050000000000001e-9,
    6.052545454545457e-9,
    1.1050000000000003e-8,
    1.10528973134341e-8,
    1.6050000000000005e-8,
    1.605254545454546e-8,
    2.1050000000000003e-8,
    2.105186424774527e-8,
    2.6050000000000005e-8,
    2.605254545454546e-8,
    3.105000000000001e-8,
    3.105289731343411e-8,
    3.6050000000000015e-8,
    3.605254545454548e-8,
    4.105000000000001e-8,
    4.105186424774528e-8,
    4.605000000000001e-8,
    4.6052545454545474e-8,
    5.1050000000000004e-8,
    5.1052897313434104e-8,
    5.605000000000001e-8,
    5.605254545454547e-8,
];

/// The nodes sampled at those instants, and how long after each instant.
///
/// Two and a half nanoseconds, not zero, and not half a nanosecond either.
/// `y` and `q` are D/A outputs: at the instant of an edge their value is a
/// step, and half a nanosecond later they are on the ramp the inverter's
/// `rise_delay` puts there, so a comparison at either instant would be
/// measuring which side of a moving corner the sample fell on rather than
/// whether the solution moved. Half the clock's half-period is past every
/// delay in the deck — the 0.5 ns inverter, the 0.1 ns `t_rise`, the mixed
/// module's own tick — and before the next edge, so all four nodes are flat
/// there and interpolating between two accepted points is exact whatever grid
/// they came from.
const DECK_A_INSTANT_NODES: [&str; 4] = ["A", "Y", "P", "Q"];
const DECK_A_INSTANT_OFFSET: f64 = 2.5e-9;

/// `DECK_A_INSTANT_NODES` sampled `DECK_A_INSTANT_OFFSET` after each of
/// `DECK_A_DIGITAL_INSTANTS`, four values per instant, measured pre-fix.
#[rustfmt::skip]
const DECK_A_INSTANT_VOLTAGES: &[f64] = &[
    0.6764946967126333, 0.0, 0.0, 3.2934131736526284,
    0.6764946967126333, 0.0, 0.0, 3.2934131736526293,
    0.6764946967126335, 3.3, 1.6499999999991748, 3.293413173652629,
    0.6764946967126335, 3.3, 1.6499999999991748, 3.293413173652629,
    0.6764946967126335, 0.0, 0.0, 0.0,
    0.6764946967126334, 0.0, 0.0, 0.0,
    0.6764946967126335, 3.3, 1.6499999999991748, 0.0,
    0.6764946967126335, 3.3, 1.6499999999991748, 0.0,
    0.6764946967126333, 0.0, 0.0, 3.293413173652629,
    0.6764946967126333, 0.0, 0.0, 3.293413173652629,
    0.6764946967126335, 3.3, 1.6499999999991748, 3.293413173652629,
    0.6764946967126335, 3.3, 1.6499999999991748, 3.293413173652629,
    0.6764946967126333, 0.0, 0.0, 0.0,
    0.6764946967126333, 0.0, 0.0, 0.0,
    0.6764946967126334, 3.3, 1.6499999999991748, 0.0,
    0.6764946967126334, 3.3, 1.6499999999991748, 0.0,
    0.6764946967126333, 0.0, 0.0, 3.293413173652629,
    0.6764946967126333, 0.0, 0.0, 3.293413173652629,
    0.6764946967126334, 3.3, 1.6499999999991748, 3.293413173652629,
    0.6764946967126334, 3.3, 1.6499999999991748, 3.293413173652629,
    0.6764946967126333, 0.0, 0.0, 0.0,
    0.6764946967126333, 0.0, 0.0, 0.0,
    0.6764946967126334, 3.3, 1.6499999999991748, 0.0,
    0.6764946967126334, 3.3, 1.6499999999991748, 0.0,
];

//=============================================================================
// Shared helpers
//=============================================================================

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A `.va` at a unique path, removed when the guard drops. The engine's
/// Verilog-A cache is keyed by canonical path, so a shared filename would be a
/// shared cache entry between cases.
struct ModelFile(std::path::PathBuf);

impl ModelFile {
    fn new(source: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice_tri_family_transient_{}_{}.va",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, source).expect("write model file");
        Self(path)
    }

    fn path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for ModelFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Every node waveform keyed by upper-case name, so two decks that allocate
/// their nodes in different orders still compare.
fn waveforms_by_name(result: &TransientResult) -> BTreeMap<String, Vec<f64>> {
    result
        .node_names
        .iter()
        .zip(&result.voltages)
        .map(|(name, values)| (name.to_ascii_uppercase(), values.clone()))
        .collect()
}

/// Every digital trace keyed by upper-case node name, each point rendered as
/// `time=value` so a comparison needs no ordering assumption.
fn traces_by_name(result: &TransientResult) -> BTreeMap<String, Vec<String>> {
    result
        .digital_traces
        .iter()
        .map(|trace| {
            (
                trace.node_name.to_ascii_uppercase(),
                trace
                    .points
                    .iter()
                    .map(|point| format!("{:e}={:?}", point.time, point.value))
                    .collect(),
            )
        })
        .collect()
}

/// One node's raw voltage column, empty when the run published none.
fn waveform_of<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("no node {name} in {:?}", result.node_names));
    result.voltages[index].as_slice()
}

/// One node's waveform, linearly interpolated at `time`.
///
/// Two runs on different accepted grids have no sample in common, so a
/// comparison between them has to interpolate; the decks below are sampled
/// where they are settled, so the interpolation error is the waveform's own
/// curvature over one step and not a step-sized jump.
fn sample_at(result: &TransientResult, name: &str, time: f64) -> f64 {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("no analog node {name} in {:?}", result.node_names));
    let values = &result.voltages[index];
    let position = result.time.partition_point(|sample| *sample < time);
    if position == 0 {
        return values[0];
    }
    if position >= result.time.len() {
        return *values.last().expect("a node has at least one sample");
    }
    let (before, after) = (result.time[position - 1], result.time[position]);
    let span = after - before;
    // A span that is not strictly positive — zero, negative or NaN — leaves
    // nothing to interpolate across, so the later sample stands.
    if span > 0.0 {
        let weight = (time - before) / span;
        values[position - 1] * (1.0 - weight) + values[position] * weight
    } else {
        values[position]
    }
}

fn trace_points(result: &TransientResult, name: &str) -> Vec<(f64, DigitalState)> {
    result
        .digital_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| {
            panic!(
                "no digital trace {name} in {:?}",
                result
                    .digital_traces
                    .iter()
                    .map(|trace| trace.node_name.as_str())
                    .collect::<Vec<_>>()
            )
        })
        .points
        .iter()
        .map(|point| (point.time, point.value.state))
        .collect()
}

//=============================================================================
// Deck A: the tri-family deck
//=============================================================================

const MIX_DIV: &str = r#"
`include "disciplines.vams"
module mix_div(p, n, clk, q);
    inout p, n; electrical p, n;
    input clk; output q; wire clk; reg q;
    initial q = 1'b0;
    always @(posedge clk) q <= ~q;
    analog I(p,n) <+ V(p,n)/1000.0;
endmodule
"#;

const DECK_A_TSTOP: f64 = 60e-9;
const DECK_A_STEP: f64 = 0.1e-9;

/// The analog half of deck A's Verilog-A device: a resistor, a charge, and a
/// `$bound_step` so the deck also carries the stepper-bound path.
fn bounded_rc_module() -> String {
    "`include \"disciplines.vams\"\n\
     module m(p, n);\n\
     \x20inout p, n; electrical p, n;\n\
     \x20parameter real r = 1k from (0:inf);\n\
     \x20parameter real c = 1p from [0:inf);\n\
     \x20analog begin\n\
     \x20 I(p,n) <+ V(p,n)/r + ddt(c*V(p,n));\n\
     \x20 $bound_step(2n);\n\
     \x20end\n\
     endmodule\n"
        .to_string()
}

/// Deck A. A DC rail feeds a native R/C/diode node that also carries a
/// Verilog-A conductance and, where the build has it, the generated
/// `diode_cmc` card; an XSPICE adc/inverter/dac chain turns the clock into an
/// event net and back into an analog level; and a mixed Verilog-AMS module
/// divides that clock in its discrete half while conducting in its analog
/// half.
fn deck_a() -> (Vec<ModelFile>, Netlist) {
    deck_a_nudged(&|deck| deck.to_string())
}

fn deck_a_nudged(nudge: &dyn Fn(&str) -> String) -> (Vec<ModelFile>, Netlist) {
    let analog = ModelFile::new(&bounded_rc_module());
    let mixed = ModelFile::new(MIX_DIV);
    let generated = if DIODE_CMC { "xd2 a 0 diode_cmc\n" } else { "" };
    let deck = format!(
        "* tri-family: native SPICE, XSPICE code models, Verilog-A and Verilog-AMS\n\
         .param vcc=3.3\n\
         vdd vdd 0 dc 3.3\n\
         vclk clk 0 pulse(0 3.3 0 0.1n 0.1n 4.9n 10n)\n\
         a_adc [clk] [d_clk] adc\n\
         .model adc adc_bridge(in_low=1.6 in_high=1.7)\n\
         a_inv d_clk d_inv inv\n\
         .model inv d_inverter(rise_delay=0.5n fall_delay=0.5n)\n\
         a_dac [d_inv] [y] dac\n\
         .model dac dac_bridge(out_low=0 out_high=3.3 t_rise=0.1n t_fall=0.1n)\n\
         ry y 0 10k\n\
         r1 vdd a 1k\n\
         c1 a 0 1p\n\
         d1 a 0 dnat\n\
         .model dnat d(is=1e-14)\n\
         {generated}\
         xva a 0 m r=2k c=0.5p\n\
         .va \"{}\" m\n\
         rmix y p 1k\n\
         xmix p 0 clk q mix_div\n\
         .va \"{}\" mix_div\n\
         rq q 0 10k\n\
         .end\n",
        analog.path(),
        mixed.path()
    );
    let netlist = Netlist::parse(&nudge(&deck)).expect("deck A parses");
    (vec![analog, mixed], netlist)
}

fn run_deck_a() -> TransientResult {
    let (_models, netlist) = deck_a();
    let result = Engine::default()
        .run_tran(&netlist, DECK_A_TSTOP, DECK_A_STEP)
        .expect("deck A transient");
    digital_trace_invariants::assert_one_digital_value_per_instant(&result, "deck A");
    result
}

/// Deck A's nets that carry logic and no voltage, sorted and upper-cased as
/// the result names them.
///
/// `d_clk` and `d_inv` are the adc and inverter outputs (R2.15). The other two
/// are the private event endpoints of `xmix`'s discrete ports: since 02921aeeb
/// (`q`) and ec3d55ed7 (`clk`) the electrical side of each is a shared
/// converter, and the module's event port is rebound to a node of its own that
/// nothing analog touches.
fn deck_a_digital_only_nets() -> Vec<String> {
    ["D_CLK", "D_INV", "XMIX.CLK__EVENT_0", "XMIX.Q__EVENT_0"]
        .map(String::from)
        .to_vec()
}

#[test]
fn deck_a_tri_family_transient_sequence_golden() {
    let result = run_deck_a();
    let observed = fingerprint(&result);

    // Structure first: the golden is meaningless if the run lost a family.
    assert!(
        result
            .digital_traces
            .iter()
            .any(|trace| trace.node_name.eq_ignore_ascii_case("d_clk")),
        "the XSPICE event net must reach the result, got {:?}",
        result
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        result
            .digital_traces
            .iter()
            .any(|trace| trace.node_name.eq_ignore_ascii_case("q")),
        "the mixed module's discrete output must reach the result"
    );
    assert!(
        (result.time.last().copied().unwrap_or(0.0) - DECK_A_TSTOP).abs() < DECK_A_STEP,
        "the run must reach tstop, ended at {:?}",
        result.time.last()
    );
    assert!(
        result.time.windows(2).all(|pair| pair[1] > pair[0]),
        "the accepted grid must be strictly increasing"
    );
    // What deck A's waveform hash covers, stated structurally so the hash cannot
    // quietly go back to including two columns of zeros. `d_clk` and `d_inv`
    // are the adc output and the inverter output: nothing analog touches
    // either, so neither has a voltage, and both reach the result as logic.
    // `q` and `y` are the control — discrete outputs the deck loads with
    // `rq`/`ry`, so they keep an analog channel as well as a trace.
    for digital_only in ["d_clk", "d_inv"] {
        assert!(
            waveform_of(&result, digital_only).is_empty(),
            "{digital_only} is digital-only and must publish no voltage, got {} samples",
            waveform_of(&result, digital_only).len()
        );
        assert!(
            result.digital_trace_named(digital_only).is_some(),
            "{digital_only} must still reach the result as logic"
        );
    }
    for loaded in ["q", "y"] {
        assert!(
            !waveform_of(&result, loaded).is_empty(),
            "{loaded} is loaded and must keep its analog channel"
        );
    }

    if !DIODE_CMC {
        // Without the generated card the deck is a different circuit, so the
        // pinned sequence does not apply; the structure above still does.
        println!("TRIFAMILY deck_a_points_no_diode_cmc={}", observed.points);
        return;
    }
    pin_grid("deck_a", observed, DECK_A_POINTS, DECK_A_GRID_HASH);
}

/// A digital edge must not restart the analog stepper anywhere near its floor.
///
/// The bound is ten femtoseconds rather than the picosecond this case was
/// first written with, and the difference is the deck rather than the defect:
/// ngspice's own restart policy is a tenth of the approach step capped by the
/// gap to the next breakpoint, and `a_adc` publishes `in_low` at 1.6 V and
/// `in_high` at 1.7 V, which on a 0.1 ns 3.3 V ramp are 2.5 ps apart, so the
/// restart between that pair is 0.25 ps by the rule every native deck uses.
/// Demanding a picosecond here would be demanding a different breakpoint policy
/// for every deck in the engine. Ten femtoseconds is six doublings above this
/// deck's hard floor and twenty-five times below the smallest legitimate
/// restart it takes, so it separates a ladder from a policy cleanly.
///
/// # The three mechanisms this bound has caught, measured on this deck
///
/// Two were node- and history-scoped, and
/// `deck_a_takes_a_controller_sized_step_after_every_digital_edge` pins both
/// live: the mixed module's D/A output inside the voltage-LTE norm, and
/// predictor history carried across a breakpoint.
///
/// The third was the first step after that breakpoint restart, and it owned all
/// 78 of the accepted steps this case used to find, every one of them at a `y`
/// ramp *leaving* zero volts — 6.55, 16.55 … 56.55 ns, thirteen each. There the
/// predictor is the single point it restarted from, so it holds `p` at 0 V at
/// every width while the candidate has `p` = 1.65e10·dt: `|curr − pred|` and
/// the reference are the same number, the reference floors at `abstol/reltol`
/// = 1e-3 V, and the estimate is `x/(1 + x)` with `x` = 1.65e10·dt/1e-3, which
/// reaches `reltol` at dt = 6.07e-17 s — thirteen doublings below this bound.
/// It was the estimator's own arithmetic rather than a stale-history artefact,
/// and any native `PULSE` into a divider crosses the same regime: a constant
/// predictor cannot agree with a ramp at any width, so the number it produces
/// bounds nothing. R2.24 stopped forming it, and the step after a restart is
/// now accepted on Newton convergence and the ngspice device truncation limits
/// instead — which is what `CKTterr` does, charge and flux states only.
///
/// # Landings are not restarts
///
/// A deck may take steps at its floor, and must: they are *landings*, the
/// one analog timepoint the stepper owes an event it cannot separate from the
/// point before. `a_adc` once took one at 48.48 ps: the point that lands its
/// 1.6 V root can read `in_low` exactly, where `0` holds (ngspice `cfunc.mod`),
/// and its move to `x` was then landed one minimum step later. The crossing
/// the root located now decides that landing whichever side of `in_low` its
/// sample rounds to, so this deck takes none
/// (`deck_a_grid_survives_a_one_ulp_nudge_of_its_waveforms`).
///
/// `q`'s six edges once added one each. `q` is a zero-rise D/A drive that acts
/// from the first instant after the point that steps it, and an A/D crossing
/// in the interval leaving that point used to be asked first of the point one
/// minimum step past it. The edge now completes at a breakpoint one picosecond
/// past its instant, so the step leaving it is that picosecond and nothing
/// lands at the floor (`deck_a_takes_a_controller_sized_step_after_every_digital_edge`).
///
/// What this case pins is that every landing is a single step: the step
/// after a landing restarts from the proposal the event interrupted, and is
/// controller-sized. The ladder found — the restart after the 48.48
/// ps landing capped at twice its own width by the device truncation ceiling,
/// and doubled out of the floor over twenty accepted points — is the shape this
/// fails on.
#[test]
fn deck_a_accepts_no_step_near_the_solver_floor_after_a_digital_edge() {
    const FLOOR_LADDER_BOUND: f64 = 1e-14;
    const CONTROLLER_STEP_BOUND: f64 = 1e-12;
    let result = run_deck_a();
    let steps: Vec<f64> = result
        .time
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .collect();
    // (index of the point the step lands on, where it starts, the step, the
    // step after it).
    let tiny: Vec<(usize, f64, f64, Option<f64>)> = steps
        .iter()
        .enumerate()
        .filter(|(_, step)| **step < FLOOR_LADDER_BOUND)
        .map(|(index, step)| {
            (
                index + 1,
                result.time[index],
                *step,
                steps.get(index + 1).copied(),
            )
        })
        .collect();
    let rungs: Vec<_> = tiny
        .iter()
        .filter(|(.., next)| next.is_some_and(|next| next < CONTROLLER_STEP_BOUND))
        .collect();
    println!(
        "TRIFAMILY deck_a_floor_steps={} rungs={} {tiny:?}",
        tiny.len(),
        rungs.len()
    );
    assert!(
        rungs.is_empty(),
        "a landing must restart the analog stepper from the proposal it \
         interrupted, not from its own width; {} of the {} accepted steps below \
         {FLOOR_LADDER_BOUND:e} are followed by a step below \
         {CONTROLLER_STEP_BOUND:e}: {:?}",
        rungs.len(),
        tiny.len(),
        rungs.iter().take(6).collect::<Vec<_>>()
    );
    // Each landing is owed to an event: there are no more of them than the
    // deck has digital transitions — `d_clk`'s and `q`'s.
    let events = trace_points(&result, "d_clk").len() + trace_points(&result, "q").len();
    assert!(
        tiny.len() <= events,
        "{} floor-width landings for {events} digital transitions: {tiny:?}",
        tiny.len()
    );
}

/// The two retry ladders R2.14 closed, pinned where each of them happened.
///
/// Deck A's mixed module drives `q` from its discrete half, and every flip used
/// to cost seventy-odd rejections of one timepoint: the D/A output was inside
/// the generic voltage-LTE norm, so the predictor carried the pre-edge slope
/// across the edge and reported the jump as truncation error at every candidate
/// width, down to 1.1e-18 s. The same stale history at the far end of each `y`
/// ramp cost sixty-odd more. Both are node- and breakpoint-scoped facts about
/// the accepted grid, and this case states them as such.
///
/// The edge's own transition is the separator. `q`'s edges take no time: the
/// point on an edge holds the drive from before it, and the edge completes one
/// transition later — the converter's 1 ps minimum — at a breakpoint. The
/// restart an edge earns here is 2.4 ps, longer than that transition, so the
/// step leaving an edge crosses the whole transition and lands on its
/// completion. A ladder at the edge puts its rungs inside the transition, and
/// so does any width the controller did not propose (the width-gated acceptance
/// floor R2.14 first proposed would have accepted 0.125 ps there and called the
/// ladder gone); either makes the step leaving the edge shorter than the edge's
/// own transition. The step after the completion is not bounded the same way:
/// it resumes the edge's restart, and `a_adc`'s `in_high` crossing on the clock
/// ramp, 1.5 ps after every edge, cuts it short. The second assertion is what
/// a masked ladder cannot satisfy at all: the edge is taken whole, in the
/// first accepted point past it, at the level `q` still holds 2.5 ns later.
#[test]
fn deck_a_takes_a_controller_sized_step_after_every_digital_edge() {
    /// The converter's minimum transition, which a zero-time edge completes in.
    const EDGE_TRANSITION: f64 = 1e-12;
    const CONTROLLER_STEP_BOUND: f64 = 1e-12;
    const FLOOR_LADDER_BOUND: f64 = 1e-14;
    let result = run_deck_a();
    let waveforms = waveforms_by_name(&result);
    let q = &waveforms["Q"];
    let y = &waveforms["Y"];

    let edges: Vec<usize> = (1..result.time.len())
        .filter(|index| (q[*index] - q[index - 1]).abs() > 1.0)
        .collect();
    assert_eq!(
        edges.len(),
        6,
        "the mixed module halves a 10 ns clock over 60 ns, so `q` flips six \
         times; got {:?}",
        edges
            .iter()
            .map(|index| result.time[*index])
            .collect::<Vec<_>>()
    );

    for index in edges {
        // `index` is the first point past the edge; the one before it is the
        // edge's own point.
        let edge = result.time[index - 1];
        let step = result.time[index] - edge;
        assert!(
            (step - EDGE_TRANSITION).abs() <= 1e-9 * EDGE_TRANSITION,
            "the step leaving the D/A edge at {edge:e} is {step:e}, not the edge's \
             own {EDGE_TRANSITION:e} transition: the retry ladder at the edge is \
             back, or something is accepting a width the controller did not propose"
        );
        let settled = sample_at(&result, "Q", result.time[index] + DECK_A_INSTANT_OFFSET);
        assert!(
            (q[index] - settled).abs() < 1e-6,
            "V(q) at {:e}, the first point past the edge, is {}, and the level it \
             settles at is {settled}: the edge was not taken whole",
            result.time[index],
            q[index]
        );
    }

    // Since R2.24 no step below the floor bound is a retry rung, and the only
    // ones left are landings, which
    // `deck_a_accepts_no_step_near_the_solver_floor_after_a_digital_edge`
    // accounts for. This loop is the shape check that outlives it: a landing
    // is one floor-width step between two controller-sized ones, so a returning
    // ladder on `q`, at the far end of a `y` ramp, or on a ramp leaving zero
    // volts — two sub-picosecond steps in a row anywhere — lands here and
    // fails.
    let steps: Vec<f64> = result
        .time
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .collect();
    for (index, step) in steps.iter().enumerate() {
        if *step >= FLOOR_LADDER_BOUND {
            continue;
        }
        for neighbour in [index.checked_sub(1), Some(index + 1)]
            .into_iter()
            .flatten()
            .filter_map(|neighbour| steps.get(neighbour))
        {
            assert!(
                *neighbour >= CONTROLLER_STEP_BOUND,
                "the accepted step {step:e} at {:e} is below {FLOOR_LADDER_BOUND:e} \
                 and a neighbouring step is {neighbour:e}, below \
                 {CONTROLLER_STEP_BOUND:e}: that is a rung, not a landing (V(y) {} \
                 there)",
                result.time[index],
                y[index]
            );
        }
    }
}

/// The accepted grid is allowed to move; the waveform is not.
///
/// Deck A's analog solution is sampled at the instants the pre-fix run
/// published its XSPICE event net on, so a change that ends the refinement
/// storm has to reproduce the same voltages on a grid a thousand points
/// shorter. One micro-volt is four orders of magnitude below the smallest
/// feature any of these nodes carries.
#[test]
fn deck_a_digital_instants_keep_their_pre_fix_analog_solution() {
    let result = run_deck_a();
    let instants: Vec<f64> = trace_points(&result, "d_clk")
        .into_iter()
        .map(|(time, _)| time)
        .filter(|time| *time > 0.0)
        .collect();
    println!("TRIFAMILY deck_a_digital_instants={instants:?}");
    let mut samples = Vec::new();
    for instant in DECK_A_DIGITAL_INSTANTS {
        for node in DECK_A_INSTANT_NODES {
            samples.push(sample_at(&result, node, instant + DECK_A_INSTANT_OFFSET));
        }
    }
    println!("TRIFAMILY deck_a_instant_voltages={samples:?}");
    if !DIODE_CMC || emitting() {
        // Without the generated card the deck is a different circuit and the
        // pinned samples are not its samples.
        let reason = if DIODE_CMC {
            "this run emits new pins"
        } else {
            "this build has no veriloga-model-diode-cmc card"
        };
        println!("TRIFAMILY deck_a_instant_voltages: SKIPPED the pins because {reason}");
        return;
    }
    assert_eq!(
        samples.len(),
        DECK_A_INSTANT_VOLTAGES.len(),
        "the pinned sample table must cover every instant and node"
    );
    for (index, (observed, expected)) in samples.iter().zip(DECK_A_INSTANT_VOLTAGES).enumerate() {
        let instant = DECK_A_DIGITAL_INSTANTS[index / DECK_A_INSTANT_NODES.len()];
        let node = DECK_A_INSTANT_NODES[index % DECK_A_INSTANT_NODES.len()];
        assert!(
            (observed - expected).abs() < 1e-6,
            "V({node}) {DECK_A_INSTANT_OFFSET:e} s after the digital instant {instant:e} is \
             {observed}, was {expected} before the accepted grid changed"
        );
    }
}

/// `.op` on the tri-family deck answers, and answers with the transient's own
/// t = 0 point.
///
/// The two runs do not share an entry point, so this is not a tautology: the
/// transient reaches its first accepted point through `run_tran`'s startup and
/// `.op` through `run_dc_op`. What they share is the operating-point assembly
/// underneath — `try_stamp_operating_point_devices`, which stamps the mixed
/// host through `stamp_mixed_operating_point` on both paths — and the mixed
/// startup, which `.op` now runs exactly as the transient does.
///
/// # Why the bound is relative and not bit-equality
///
/// The answer is not bit-exact, and the node it is furthest from bit-exact on
/// says why. Deck A's rails, bridge levels and linear dividers are arithmetic
/// on the same inputs either way. `A` is the deck's only node whose value is
/// the root of a nonlinear system — a native diode, a Verilog-A conductance
/// and, where the build has it, the generated `diode_cmc` card all meet there
/// — and the two paths do not terminate Newton at the same iterate on it:
/// `.op` finishes with `dc_static_probe_polished_solution` and the
/// DC-path-to-ground check behind it, while the transient's startup stops at
/// its own t = 0 convergence. The gap that leaves is 2.4e-12 V on a 0.676 V
/// node, twice `abstol` — two iterates of one root rather than two roots, and
/// the same value to fifteen significant figures. The
/// bound below is thirty times that, and the measured figure is printed
/// alongside a bit-exact count, so a change that starts to separate the two
/// paths shows up as a moving number long before it trips the assertion.
#[test]
fn deck_a_operating_point_agrees_with_its_first_transient_point() {
    let (_models, netlist) = deck_a();
    let operating_point = Engine::default()
        .run_dc_op(&netlist)
        .expect("a deck with a mixed Verilog-AMS instance must have an operating point");
    let transient = run_deck_a();
    let mut worst: Option<(String, f64, f64, f64)> = None;
    let mut exact = 0_usize;
    let mut compared = 0_usize;
    let mut digital_only = Vec::new();
    for (name, values) in transient.node_names.iter().zip(&transient.voltages) {
        let Some(index) = operating_point
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
        else {
            panic!(
                "operating point is missing node {name}: {:?}",
                operating_point.node_names
            );
        };
        // R2.15 keeps a digital-only net's NAME and empties its column, so an
        // empty column is that rule and not a missing sample. There is no
        // analog value on either side to compare, and the operating point's
        // own row for such a net is the subject of
        // `deck_a_operating_point_leaves_out_the_nets_its_transient_empties`.
        let Some(&first) = values.first() else {
            digital_only.push(name.to_ascii_uppercase());
            continue;
        };
        let op = operating_point.node_voltages[index];
        compared += 1;
        if op.to_bits() == first.to_bits() {
            exact += 1;
        }
        // A relative measure with a 1 nV floor: a node that settles at zero
        // has no scale of its own to be relative to.
        let scale = op.abs().max(first.abs()).max(1.0e-9);
        let relative = (op - first).abs() / scale;
        if worst
            .as_ref()
            .is_none_or(|(_, _, _, seen)| relative > *seen)
        {
            worst = Some((name.clone(), op, first, relative));
        }
    }
    let (node, op, first, relative) = worst.expect("deck A has an analog node");
    println!(
        "TRIFAMILY deck_a_op_vs_first_point_worst_node={node} relative={relative:e} \
         bit_exact={exact}/{compared} digital_only_skipped={}",
        digital_only.len()
    );
    digital_only.sort();
    assert_eq!(
        digital_only,
        deck_a_digital_only_nets(),
        "deck A's digital-only nets are the adc and inverter outputs and the mixed module's \
         two converter endpoints; a different set means the skip above is covering something \
         it was not written for"
    );
    assert!(
        relative < 1.0e-10,
        "node {node}: operating point {op} differs from the first transient point {first} \
         by {relative:e} relative, which is past two iterates of one root"
    );
}

/// An operating point publishes no analog value for a net the transient
/// publishes none for.
///
/// R2.15 took `d_clk` and `d_inv` out of the analog result namespace by
/// emptying their columns, and the mixed module's two converter endpoints
/// joined them ([`deck_a_digital_only_nets`]): `TransientResult::voltages` is
/// a column per node, so "no analog value" has a shape there.
/// `SimulationResult::node_voltages`
/// is a dense `Vec<Value>` indexed BY NODE ID — `populate_public_dc_solution`
/// writes `node_voltages[node]`, and `monte_carlo.rs` and the parametric
/// sweeps read it back the same way — so dropping a row would renumber every
/// row after it. The absence is therefore carried beside the values: the slot
/// keeps the placeholder row's number and the result's own mask says that
/// number is not a voltage, which is what every accessor and every export
/// surface decides through.
///
/// So this asserts the absence the way the type expresses it, not by the name
/// going missing. The name stays — the two namespaces have to agree, which is
/// what `deck_a_operating_point_names_the_nodes_its_transient_names` below
/// says — and what must not survive is the value.
#[test]
fn deck_a_operating_point_leaves_out_the_nets_its_transient_empties() {
    let (_models, netlist) = deck_a();
    let operating_point = Engine::default()
        .run_dc_op(&netlist)
        .expect("a deck with a mixed Verilog-AMS instance must have an operating point");
    let transient = run_deck_a();
    let mut absent = Vec::new();
    for (name, values) in transient.node_names.iter().zip(&transient.voltages) {
        if !values.is_empty() {
            continue;
        }
        let index = operating_point
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("the operating point keeps the name {name}"));
        assert!(
            operating_point.event_only_node_kind(index).is_some(),
            "the operating point publishes V({name}) as {} for a net the transient \
             leaves empty",
            operating_point.node_voltages[index]
        );
        assert_eq!(
            operating_point.try_voltage(index),
            None,
            "and no accessor may answer with the placeholder row for {name}"
        );
        absent.push(name.to_ascii_uppercase());
    }
    absent.sort();
    assert_eq!(
        absent,
        deck_a_digital_only_nets(),
        "deck A's event-only nets are the adc and inverter outputs and the mixed module's \
         two converter endpoints; a different set means this case is no longer looking at \
         what it was written for"
    );
}

/// The `.op` voltage table names exactly the nodes the transient's does.
///
/// R2.1 gives an event-only net no MNA row and R2.15 keeps a digital-only net
/// out of the analog result *namespace*, and both rules are decided on the
/// circuit rather than per analysis: the two runs read the same
/// `node_names_sorted`, and R2.15 keeps the name and empties the column rather
/// than deleting the entry. So the two namespaces have to agree, and a name
/// that appears in one table and not the other is the defect in whichever
/// direction it appears — a mixed deck's `.op` inventing a row, or losing one
/// the deck wrote.
///
/// What this does NOT say is that the two agree on which of those names carry
/// a value; the operating-point row for a digital-only net is
/// `deck_a_operating_point_leaves_out_the_nets_its_transient_empties`.
#[test]
fn deck_a_operating_point_names_the_nodes_its_transient_names() {
    let (_models, netlist) = deck_a();
    let operating_point = Engine::default()
        .run_dc_op(&netlist)
        .expect("a deck with a mixed Verilog-AMS instance must have an operating point");
    let transient = run_deck_a();
    assert_eq!(
        operating_point.node_names.len(),
        operating_point.node_voltages.len(),
        "every name in the operating-point table must carry a value"
    );
    let upper = |names: &[String]| -> Vec<String> {
        let mut names: Vec<String> = names.iter().map(|name| name.to_ascii_uppercase()).collect();
        names.sort();
        names
    };
    // The operating point prepends ground; the transient does not.
    let mut op_names = upper(&operating_point.node_names);
    let ground = op_names
        .iter()
        .position(|name| name == "0")
        .expect("the operating-point table starts at ground");
    op_names.remove(ground);
    assert_eq!(
        op_names,
        upper(&transient.node_names),
        "the operating point's analog namespace must be the transient's"
    );
}

//=============================================================================
// Decks C and C2: two mixed modules driving one deck node digitally
//=============================================================================

const DRIVER_MODULE: &str = r#"
`include "disciplines.vams"
module drv(p, n, q);
    inout p, n; electrical p, n;
    output q; reg q;
    initial begin q = 1'b0; end
    always #5 q = ~q;
    analog I(p,n) <+ V(p,n)/1000.0;
endmodule
"#;

const RECEIVER_MODULE: &str = r#"
`include "disciplines.vams"
module rcv(p, n, clk, c);
    inout p, n; electrical p, n;
    input clk; output c; wire clk; reg c;
    initial c = 1'b0;
    always @(posedge clk) c <= ~c;
    analog I(p,n) <+ V(p,n)/1000.0;
endmodule
"#;

/// Deck C carries a 10k load on the shared digital net `dq`; deck C2 is the
/// same deck with that load removed.
fn deck_c(load_dq: bool) -> (Vec<ModelFile>, Netlist) {
    deck_c_with_load(if load_dq { "rdq dq 0 10k\n" } else { "" })
}

/// Deck C's circuit with an arbitrary load on the shared digital net.
///
/// The load is the whole variable: it decides whether `dq` is an event net at
/// all, and — once it is analog — how far behind the driver's D/A flip the
/// receiver's A/D crossing falls.
fn deck_c_with_load(load: &str) -> (Vec<ModelFile>, Netlist) {
    let driver = ModelFile::new(DRIVER_MODULE);
    let receiver = ModelFile::new(RECEIVER_MODULE);
    let deck = format!(
        "* mixed module to mixed module over one deck node\n\
         .param vcc=3.3\n\
         x1 p 0 dq drv\n\
         .va \"{}\" drv\n\
         x2 p2 0 dq c rcv\n\
         .va \"{}\" rcv\n\
         rp p 0 1k\n\
         rp2 p2 0 1k\n\
         {load}\
         rc c 0 10k\n\
         .end\n",
        driver.path(),
        receiver.path()
    );
    let netlist = Netlist::parse(&deck).expect("deck C parses");
    (vec![driver, receiver], netlist)
}

/// Deck C, with the number of timepoints the step controller threw away.
fn run_deck_c_with_rejections(load_dq: bool) -> (TransientResult, usize) {
    let (_models, netlist) = deck_c(load_dq);
    let engine = Engine::default();
    let result = engine
        .run_tran(&netlist, 100e-9, 0.5e-9)
        .expect("deck C transient");
    let rejections = engine.convergence_quality().timestep_reductions;
    digital_trace_invariants::assert_one_digital_value_per_instant(
        &result,
        if load_dq { "deck C" } else { "deck C2" },
    );
    (result, rejections)
}

fn run_deck_c(load_dq: bool) -> TransientResult {
    run_deck_c_with_rejections(load_dq).0
}

#[test]
fn deck_c2_unloaded_digital_to_digital_net_carries_the_driver_period() {
    let result = run_deck_c(false);
    let points = trace_points(&result, "dq");
    // 0 ns through 100 ns: the toggle on the stop time is recorded, as every
    // event on the stop time is.
    assert_eq!(
        points.len(),
        21,
        "the driver toggles every 5 ns over 100 ns, got {points:?}"
    );
    for (time, _) in &points {
        let ticks = time / 5e-9;
        assert!(
            (ticks - ticks.round()).abs() < 1e-9,
            "every event on dq must land on a 5 ns multiple, got {time:e}"
        );
    }
    // The receiver halves it, so its own net toggles once per driver rise.
    let received = trace_points(&result, "c");
    assert!(
        received.len() * 2 >= points.len(),
        "the receiving module must see every rise of dq, got {received:?}"
    );
    pin_grid(
        "deck_c2",
        fingerprint(&result),
        DECK_C2_POINTS,
        DECK_C2_GRID_HASH,
    );
}

#[test]
fn deck_c_loaded_digital_to_digital_net_still_runs() {
    let result = run_deck_c(true);
    assert!(!result.time.is_empty(), "deck C produced no points");
    assert!(
        !trace_points(&result, "dq").is_empty(),
        "deck C recorded no events on dq"
    );
}

/// A load on a digital net is a load, not a hundredfold cost.
///
/// Deck C and deck C2 are one circuit with one 10k resistor between them, and
/// both run the same two modules over the same 100 ns. Before the R2.2 fix the
/// loaded deck spent 1890 accepted points and ~504 rejections against C2's 265
/// and 0, because every D/A flip on `dq` was interpolated as an interior A/D
/// root and chased to the solver's hard floor. The bound is relational rather
/// than pinned: the load legitimately adds the edges themselves, so deck C may
/// keep half as many points again as C2 and reject once per published edge.
#[test]
fn deck_c_load_does_not_multiply_the_accepted_grid() {
    let (loaded, loaded_rejections) = run_deck_c_with_rejections(true);
    let (unloaded, unloaded_rejections) = run_deck_c_with_rejections(false);
    let edges: usize = ["dq", "c"]
        .into_iter()
        .map(|node| trace_points(&loaded, node).len())
        .sum();
    println!(
        "TRIFAMILY deck_c_points={} deck_c_rejections={loaded_rejections} \
         deck_c2_points={} deck_c2_rejections={unloaded_rejections} deck_c_edges={edges}",
        loaded.time.len(),
        unloaded.time.len()
    );
    assert!(
        loaded.time.len() * 2 <= unloaded.time.len() * 3,
        "loading the shared digital net kept {} accepted points against the unloaded deck's {}",
        loaded.time.len(),
        unloaded.time.len()
    );
    assert!(
        loaded_rejections <= unloaded_rejections + edges,
        "loading the shared digital net rejected {loaded_rejections} timepoints against the \
         unloaded deck's {unloaded_rejections}, with only {edges} published edges to pay for"
    );
}

/// Deck C3: deck C with the shared digital net slowed down by a capacitor.
///
/// Deck C's own load is resistive, so the receiver's A/D crossing falls inside
/// the very trial the driver's D/A bridge flipped in and both halves of `dq`
/// move at one accepted timepoint. That agreement is a property of the deck,
/// not of the trace channel. Add 100 pF to the same net and the crossing lands
/// a nanosecond and a half later — several accepted points after the flip —
/// so through that window the driver says one thing about `dq` and the reader
/// says the other. The net still holds exactly one value at each of those
/// instants: the one its driver put there.
const DECK_C3_LOAD: &str = "rdq dq 0 10k\ncdq dq 0 100p\n";

#[test]
fn deck_c3_a_lagging_reader_does_not_glitch_the_net_its_driver_drives() {
    let (_models, netlist) = deck_c_with_load(DECK_C3_LOAD);
    let result = Engine::default()
        .run_tran(&netlist, 100e-9, 0.5e-9)
        .expect("deck C3 transient");
    digital_trace_invariants::assert_one_digital_value_per_instant(&result, "deck C3");

    let points = trace_points(&result, "dq");
    let glitches: Vec<_> = points
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1)
        .map(|pair| (pair[0].0, pair[0].1, pair[1].1))
        .collect();
    println!(
        "TRIFAMILY deck_c3_points={} deck_c3_dq_points={} deck_c3_glitches={}",
        result.time.len(),
        points.len(),
        glitches.len()
    );
    assert!(
        glitches.is_empty(),
        "a reader lagging its driver must not publish a second value for dq at one \
         instant; got {glitches:?}"
    );

    // And the value the net carries is the driver's schedule, not the sampled
    // crossing: the driver toggles on its own 5 ns timer.
    for (time, _) in &points {
        let ticks = time / 5e-9;
        assert!(
            (ticks - ticks.round()).abs() < 1e-9,
            "dq must carry the driver's 5 ns schedule, got an event at {time:e}; {points:?}"
        );
    }
}

#[test]
fn deck_c_and_c2_agree_on_the_shared_digital_net() {
    let loaded = run_deck_c(true);
    let unloaded = run_deck_c(false);

    let glitches: Vec<_> = trace_points(&loaded, "dq")
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1)
        .map(|pair| (pair[0].0, pair[0].1, pair[1].1))
        .collect();
    assert!(
        glitches.is_empty(),
        "an analog load on a digital net must not add zero-width events; got {glitches:?}"
    );

    let (loaded_traces, unloaded_traces) = (traces_by_name(&loaded), traces_by_name(&unloaded));
    assert_eq!(
        loaded_traces.get("DQ"),
        unloaded_traces.get("DQ"),
        "loading dq changed the events the digital half published"
    );
}

//=============================================================================
// Decks D and F2: a mixed discrete port on an XSPICE event net
//=============================================================================

/// The same circuit twice: deck D writes the XSPICE A cards first, deck F2
/// writes the Verilog-AMS X card first. Card order must not reach the answer.
fn deck_d(x_card_first: bool) -> (Vec<ModelFile>, Netlist) {
    let receiver = ModelFile::new(RECEIVER_MODULE);
    let xspice = "a_adc [clk] [d_clk] adc\n\
                  .model adc adc_bridge(in_low=1.6 in_high=1.7)\n\
                  a_dac [d_clk] [y] dac\n\
                  .model dac dac_bridge(out_low=0 out_high=3.3)\n\
                  ry y 0 10k\n";
    let mixed = format!(
        "x2 p2 0 d_clk c rcv\n.va \"{}\" rcv\nrp2 p2 0 1k\nrc c 0 10k\n",
        receiver.path()
    );
    let (first, second) = if x_card_first {
        (mixed.as_str(), xspice)
    } else {
        (xspice, mixed.as_str())
    };
    let deck = format!(
        "* a mixed discrete port joined to an XSPICE event net\n\
         .param vcc=3.3\n\
         vclk clk 0 pulse(0 3.3 0 0.1n 0.1n 4.9n 10n)\n\
         {first}{second}.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck D parses");
    (vec![receiver], netlist)
}

fn run_deck_d(x_card_first: bool) -> TransientResult {
    let (_models, netlist) = deck_d(x_card_first);
    let result = Engine::default()
        .run_tran(&netlist, 30e-9, 0.5e-9)
        .expect("deck D transient");
    digital_trace_invariants::assert_one_digital_value_per_instant(&result, "deck D");
    result
}

#[test]
fn decks_d_and_f2_are_independent_of_card_order() {
    let a_first = run_deck_d(false);
    let x_first = run_deck_d(true);

    assert!(
        !trace_points(&a_first, "d_clk").is_empty(),
        "the shared event net recorded nothing"
    );
    assert_eq!(
        a_first.time, x_first.time,
        "card order changed the accepted time grid"
    );
    assert_eq!(
        traces_by_name(&a_first),
        traces_by_name(&x_first),
        "card order changed the digital traces"
    );

    let (left, right) = (waveforms_by_name(&a_first), waveforms_by_name(&x_first));
    assert_eq!(
        left.keys().collect::<Vec<_>>(),
        right.keys().collect::<Vec<_>>(),
        "card order changed which analog nodes the deck has"
    );
    for (name, values) in &left {
        let other = &right[name];
        let worst = values
            .iter()
            .zip(other)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f64, f64::max);
        assert!(
            worst < 1e-12,
            "card order moved V({name}) by {worst:e} at worst"
        );
    }
}

//=============================================================================
// Cross-process determinism of the deck A golden
//=============================================================================

/// Four children, each re-running the deck A case with the emit variable set,
/// must report the hashes this process computes. A shared cache, an address,
/// or an iteration order that leaked into the answer shows up here and nowhere
/// else in the file.
#[test]
fn deck_a_hashes_are_identical_across_processes() {
    if !DIODE_CMC {
        println!(
            "TRIFAMILY determinism: SKIPPED because this build has no \
             veriloga-model-diode-cmc card, so deck A pins no sequence"
        );
        return;
    }
    let Ok(executable) = std::env::current_exe() else {
        println!("TRIFAMILY determinism: SKIPPED because the test binary has no path");
        return;
    };

    let parent = fingerprint(&run_deck_a());
    for attempt in 0..4 {
        let output = Command::new(&executable)
            .args([
                "--exact",
                "tri_family_transient::deck_a_tri_family_transient_sequence_golden",
                "--nocapture",
            ])
            .env(EMIT_ENV, "1")
            .output();
        let Ok(output) = output else {
            println!("TRIFAMILY determinism: SKIPPED because the test binary could not be spawned");
            return;
        };
        assert!(
            output.status.success(),
            "child {attempt} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("child stdout is utf-8");
        let read = |key: &str| -> String {
            let prefix = format!("TRIFAMILY {key}=");
            stdout
                .lines()
                .find_map(|line| line.trim().strip_prefix(prefix.as_str()))
                .unwrap_or_else(|| panic!("child {attempt} printed no {key}:\n{stdout}"))
                .to_string()
        };
        let child = Fingerprint {
            points: read("deck_a_points")
                .parse::<usize>()
                .expect("child point count"),
            grid_hash: u64::from_str_radix(&read("deck_a_grid_hash"), 16).expect("child grid hash"),
            volt_hash: u64::from_str_radix(&read("deck_a_volt_hash"), 16)
                .expect("child voltage hash"),
        };
        assert_eq!(
            child, parent,
            "child {attempt} produced a different deck A sequence than this process"
        );
    }
}

/// Deck C2's fingerprint, re-derived in fresh processes.
///
/// Deck A's case above compares its children against a fingerprint this
/// process computed; this one compares them against the pinned constants,
/// which is the same claim once the pin itself is asserted — and
/// `deck_c2_unloaded_digital_to_digital_net_carries_the_driver_period` asserts
/// it in this same binary run. The difference is that the comparison
/// generalizes: a fixture joins it by naming its test and its pinned
/// fingerprint, with no per-deck parsing.
///
/// Eight children rather than one, because what this is looking for — an
/// address, a hash iteration order, a cache entry that survived into the
/// answer — does not reproduce reliably on a single fresh process. Eight is
/// the count the audit's own determinism probe used; four measured 0.6 s on
/// this deck, so eight is about a second of the suite's run. Deck A's case
/// above keeps the four it was written with, and its four are a different
/// statement: child against this process, rather than child against the pin.
#[test]
fn deck_c2_hashes_are_identical_across_processes() {
    assert_fingerprints_survive_new_processes(
        "deck_c2",
        &[
            "tri_family_transient::deck_c2_unloaded_digital_to_digital_net_carries_the_driver_period",
        ],
        8,
        &deck_c2_records(),
    );
}

/// Deck A's accepted grid does not hinge on the last bits of its waveforms.
///
/// Each run moves one deck value by one ulp, which moves the waveforms it
/// reaches by about an ulp, as another platform's libm would. The diode's
/// saturation current runs through `exp`. The clock's amplitude is `a_adc`'s
/// input: its 1.6 V and 1.7 V crossings move by an ulp, and each root lands on
/// a sample that reads the threshold a rounding either side of it. Before a
/// converter's located crossing decided its landing, the clock nudged up read
/// exactly 1.6 V at the 48.48 ps landing, held `0` there as `in <= in_low`
/// does, and took a solver-floor step to chase the same crossing: 1157 points
/// where the deck has 1156.
#[test]
fn deck_a_grid_survives_a_one_ulp_nudge_of_its_waveforms() {
    let base = run_deck_a().time;
    let value = |v: f64| format!("{v:?}");
    for (what, from, to) in [
        (
            "clock amplitude up",
            "pulse(0 3.3 ",
            format!("pulse(0 {} ", value(3.3f64.next_up())),
        ),
        (
            "clock amplitude down",
            "pulse(0 3.3 ",
            format!("pulse(0 {} ", value(3.3f64.next_down())),
        ),
        (
            "diode current up",
            "is=1e-14",
            format!("is={}", value(1e-14f64.next_up())),
        ),
        (
            "diode current down",
            "is=1e-14",
            format!("is={}", value(1e-14f64.next_down())),
        ),
    ] {
        let (_models, netlist) = deck_a_nudged(&|deck| {
            assert!(deck.contains(from), "deck A carries {from:?}");
            deck.replacen(from, &to, 1)
        });
        let nudged = Engine::default()
            .run_tran(&netlist, DECK_A_TSTOP, DECK_A_STEP)
            .expect("nudged deck A transient");
        assert_grid_survives_a_nudge(&format!("deck A, {what}"), &base, &nudged.time);
    }
}
