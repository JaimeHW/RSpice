//! What the mixed Verilog-AMS interleave promises when something goes wrong.
//!
//! [`tests/veriloga/veriloga_mixed_signal_route.rs`] pins what a deck gets when a mixed
//! module works. This file pins what it gets when one does not, and what the
//! engine may not do to a working one on the way past.
//!
//! # The three properties
//!
//! ## 1. Rollback safety at the boundary, attacked
//!
//! `circuit::mixed_signal`'s documentation states that "a `CircuitData` clone —
//! an AC sweep worker, a checkpoint — never captures speculative state, and no
//! engine path can reach a half-open module". That is a claim about paths that
//! do not exist, which is the kind a test suite is worst at and most needed
//! for. Four attacks, one per engine path that could take a copy of, restart,
//! or abandon a running module:
//!
//! * **Checkpoint and resume.** Persisted mixed state continues without replaying
//!   initial blocks. Both externally clocked and self-scheduled designs must keep
//!   their digital values, pending work and accepted analog trajectory.
//! * **Circuit clones.** Every analysis that hands a worker thread its own
//!   `CircuitData` refuses a mixed module first, by name, before any clone.
//! * **Swept re-runs.** A `.STEP` expansion runs one deck many times through one
//!   engine. Each run must start the module from its `initial` blocks, so the
//!   answer at a sweep point does not depend on which points ran before it.
//! * **Newton under stress.** Iteration ceilings and impossible tolerances
//!   change how much work the solver does at every timepoint and must change
//!   nothing about the module, because every Newton evaluation is a probe trial
//!   that is rolled back before the stamp returns.
//!
//! ## 2. Cross-domain feedback is diagnosed, not simulated
//!
//! A comparator whose digital inverse drives its own reference has no
//! consistent boundary value at one timepoint. It used to run to `tstop` and
//! report a trace. It now names its participants.
//!
//! ## 3. The tick grid's timing error is bounded and does not accumulate
//!
//! The digital side counts nanosecond ticks and the analog side does not land
//! on them. Flooring is the mapping between the two, so the error it introduces
//! is bounded by one tick *per conversion* — and because each conversion reads
//! only the time it is converting, the hundredth edge of a run is no worse than
//! the first. The breakpoint direction has no error at all: an event's tick
//! seconds become an accepted analog timepoint bit-exactly.
#![cfg(feature = "veriloga")]

#[path = "common/determinism_fingerprint.rs"]
mod determinism_fingerprint;
#[path = "common/digital_trace_invariants.rs"]
mod digital_trace_invariants;
#[path = "common/model_outcome.rs"]
mod model_outcome;

use determinism_fingerprint::{
    Fingerprint, assert_fingerprints_survive_new_processes, fingerprint, pin_fingerprint, pin_grid,
};
use model_outcome::RunWithOutcome;
use rspice_core::NoAbort;
use rspice_core::analysis::pac::PacConfig;
use rspice_core::engine::{
    ScheduledTransientCheckpoint, TransientCheckpoint, TransientCheckpointEncoding,
    TransientCheckpointStart, TransientCheckpointStream, TransientResult, TransientStartupMode,
};
use rspice_core::netlist::{StepCommand, StepSweep, StepTarget};
use rspice_core::xspice::event_scheduler::{SchedulerLimits, TimeResolution};
use rspice_core::xspice::verilog::{MixedSignalError, MixedSignalHost};
use rspice_core::{Engine, Netlist, SimulationConfig, SimulationError};
use rspice_veriloga::vm::IntegrationCoefficients;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static MODEL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The digital time base every mixed module runs on.
///
/// `xspice::verilog`'s `TIME_UNIT_EXPONENT` is `-9`, and it is crate-private,
/// so this suite re-states it the way `tests/xspice/sync_contract.rs` re-states the
/// XSPICE tick encoding. `the_tick_grid_is_one_nanosecond` fails if the two
/// ever disagree about a time a mixed module actually produces.
const TICK_EXPONENT: i8 = -9;

/// Seconds per tick, from the resolution rather than written out.
fn tick_seconds() -> f64 {
    TimeResolution::new(TICK_EXPONENT)
        .expect("a nanosecond resolution is declarable")
        .seconds_per_tick()
}

/// The largest tick whose seconds image is at or before `seconds`.
///
/// `TimeResolution::seconds_to_floor_ticks` is crate-visible, so this mirrors
/// it — including the two corrections that make it exact, because a single
/// division is off by up to one ulp and this suite's whole subject is what the
/// last ulp does.
fn floor_ticks(seconds: f64) -> u64 {
    let mut ticks = (seconds / tick_seconds()).floor() as u64;
    while ticks > 0 && tick_to_seconds(ticks) > seconds {
        ticks -= 1;
    }
    while tick_to_seconds(ticks + 1) <= seconds {
        ticks += 1;
    }
    ticks
}

/// The seconds a tick names, through the public conversion.
fn tick_to_seconds(ticks: u64) -> f64 {
    TimeResolution::new(TICK_EXPONENT)
        .expect("a nanosecond resolution is declarable")
        .ticks_to_seconds(ticks)
        .expect("a tick inside the exactly-representable range")
}

/// A `.va` written to a unique path, deleted when the guard drops.
///
/// The engine's Verilog-A cache is keyed by canonical path, so a shared
/// filename would be a shared cache entry.
struct ModelFile(PathBuf);

impl ModelFile {
    fn new(name: &str, source: &str) -> Self {
        Self::with_extension(name, source, "va")
    }

    /// A Verilog-AMS source for a `.hdl` card.
    fn hdl(name: &str, source: &str) -> Self {
        Self::with_extension(name, source, "vams")
    }

    fn with_extension(name: &str, source: &str, extension: &str) -> Self {
        let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "rspice_mixed_hardening_{name}_{}_{sequence}.{extension}",
            std::process::id()
        ));
        let mut file = std::fs::File::create(&path).expect("create model file");
        file.write_all(source.as_bytes()).expect("write model");
        Self(path)
    }

    fn deck_path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }

    /// The file's name without its directory, as a diagnostic places a
    /// process in it.
    fn file_name(&self) -> String {
        self.0
            .file_name()
            .expect("a model file has a name")
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for ModelFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, max_step)
        .expect("the deck runs");
    digital_trace_invariants::assert_one_digital_value_per_instant(&result, deck);
    result
}

fn error_for(deck: &str, tstop: f64, max_step: f64) -> String {
    error_for_with(SimulationConfig::default(), deck, tstop, max_step)
}

fn error_for_with(config: SimulationConfig, deck: &str, tstop: f64, max_step: f64) -> String {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(config)
        .run_tran(&netlist, tstop, max_step)
        .err()
        .map(|error| error.to_string())
        .unwrap_or_else(|| panic!("the deck was expected to be refused, and ran"))
}

/// Every recorded change of a boundary net, as `(time, spelling)`.
fn digital_points(result: &TransientResult, net: &str) -> Vec<(f64, String)> {
    result
        .digital_trace_named(net)
        .unwrap_or_else(|| panic!("net '{net}' has no digital trace"))
        .iter()
        .map(|point| (point.time, format!("{:?}", point.value.state)))
        .collect()
}

// ---------------------------------------------------------------------------
// Determinism fingerprints
// ---------------------------------------------------------------------------

/// Every fixture in this file whose transient is fingerprinted, as
/// `(test name, key, fingerprint)`. All three hashes first measured
/// 2026-09-13; an entry re-measured since says why, and against what, beside it.
///
/// # What is in, and what is not
///
/// In: a case that runs ONE fixed mixed deck to `tstop` through [`run`] and
/// keeps the whole result. That is the only shape whose grid is a property of
/// the deck rather than of the case's own parameter loop, and therefore the
/// only shape whose hash means anything when a second process recomputes it.
///
/// Out, and why:
///
/// * every refusal case, which has no transient to hash — the sub-minimum
///   bounds, the zero-delay loops, the checkpoint entry points, the
///   analysis-clone refusals;
/// * the host-level probes, which drive `MixedSignalHost` directly and never
///   build a circuit;
/// * `a_swept_rerun_starts_the_module_from_its_initial_blocks_every_time` and
///   `newton_work_never_reaches_the_module`, which run one deck many times
///   under a changing configuration: the interesting object there is the
///   relation between the runs, which each case already asserts;
/// * `a_real_a_process_writes_is_a_step_of_the_analog_equations_like_an_integer`,
///   whose subject is likewise the relation between two runs, and which
///   asserts it bit for bit;
/// * `an_analog_only_veriloga_deck_still_resumes`, whose deck has no discrete
///   half at all;
/// * `a_feedback_carried_crossing_is_landed_on_once_rather_than_bisected_into`
///   and `a_resolved_boundary_is_not_mistaken_for_a_loop`, which re-run a deck
///   already fingerprinted by another case — one deck, one hash;
/// * the four heavy runs — the picosecond clock (ten thousand activations),
///   the femtosecond follow-up (a 400 us horizon), the interrupted
///   sub-minimum cadence (~30k counted points) and the ring bounded at the
///   16384-point refusal. Each is re-run once per child by
///   `mixed_fixture_hashes_are_identical_across_processes`, and any one of
///   them would spend the whole cross-process budget by itself.
///
/// # Two entries below share a fingerprint, and both are facts
///
/// `hardening_feedback` and `hardening_feedback_order` agree on all three
/// numbers. They are [`FEEDBACK_DECK`] and [`FEEDBACK_ORDER`] — the same
/// circuit with the order of the module's two processes swapped — so the
/// agreement says the swap reaches neither the accepted grid nor any node
/// voltage. The case that owns the swap asserts it about the reaction's
/// ordering; this says the same thing about the solution.
/// `hardening_feedback_split` is the same circuit again across two
/// instances: it lands on the same grid and a different analog solution,
/// because the split gives the deck a node the joined version does not have.
///
/// `hardening_ring_1p` and `hardening_ring_10p` agreed while each run ended
/// at 1.05 ns, because a one-picosecond and a ten-picosecond cadence are both
/// coalesced onto the same ten-picosecond floor grid. Each now runs a second
/// with its ring disarmed after that stretch, and the two grids differ by one
/// point: the ten-picosecond ring's has one at 1.07 ns, a floor after its
/// last publication, where the picosecond ring's last publications are
/// delivered at 1.06 ns.
///
/// # One fixture is pinned by its point count instead
///
/// [`TWO_CROSSINGS_PIN`]'s deck drives a node from a `sin` source, and Rust's `f64::sin`
/// is the platform's libm, which does not round every angle the same way on
/// every target: Linux and Windows traces of that deck once differed in two
/// `clk` samples by one ULP each. A hash of those bits is a pin per platform,
/// and the one no Windows run can measure was only ever reconstructed. So its
/// case pins the point count, and every node waveform against its own
/// analytic form at a tolerance; the fresh-process check still compares all
/// three of its records child against child, on whichever platform runs it.
///
/// # The transient carries no nodal floor
///
/// Seven voltage hashes moved when the transient and its operating point
/// stopped putting the 1e-15 S floor on every node, as ngspice carries none:
/// `hardening_feedback`, `_feedback_order`, `_feedback_split`,
/// `_toggling_two_minimums`, `_toggling_five_minimums`, `_external_toggle`
/// and `_merge_window`. Each grid and point count held, and with the floor
/// put back every one returned to its earlier value. The new hashes were
/// measured on one platform only, and a voltage hash is a pin per platform
/// (`determinism_fingerprint::pin_grid`), so those seven now pin their point
/// count and grid alone ([`Pinned::Grid`]); the fresh-process check still
/// compares all three records child against child.
const FINGERPRINTED_FIXTURES: &[(&str, &str, Pinned)] = &[
    (
        "a_mixed_checkpoint_restores_external_clock_state_without_initial_replay",
        "hardening_external_toggle",
        // Re-measured for the left-limit D/A drive: the same 508
        // points on the same grid, every event bit-identical, and QS against
        // its 10k-loaded drive, held from before each edge on the edge's own
        // point, worst 3.2934 V -> 6.6e-14 V (mean 6.5e-2 -> 3.2e-14 V).
        //
        // Re-measured, 508 -> 518, when zero-time D/A edges began completing
        // at a breakpoint one picosecond past their instant: each of QS's ten
        // edges adds that completion, and every event is bit-identical. QS
        // crosses half its level 0.5 ps after each edge, where it crossed
        // 2.0 ps after (half the restart step that first solved the new
        // level); a 1 ps PWL edge crosses at 0.5 ps.
        //
        // Re-measured when the default dialect began solving every
        // breakpoint landing with its sources at their left limit: the same
        // 518 points on the same grid, QS and P bit-identical, and CLK moved
        // at the 34 points that land on its PULSE corners, by at most
        // 8.7e-13 V — the corner is now evaluated on the segment that leads
        // into it, which rounds differently from the one that leaves it.
        //
        // Re-measured when a scaled number became the double nearest its
        // decimal: the PULSE edge `0.1n` is 1e-10, where it was 0.1 * 1e-9 =
        // 1.0000000000000002e-10. The same 518 points on the same grid, every
        // event, P and QS bit-identical, and CLK moved at the 89 points on
        // its edges by at most 4.4e-16 V. The deck with that old double
        // written out reproduces the previous hash.
        //
        // Re-measured when an A/D root began landing past its crossing by
        // 32 * EPSILON * t, half its root window, rather than one ulp: the
        // same 518 points. The 90
        // that moved are CLK's 20 crossing landings and the restart steps
        // after them, each 32 to 61 ulps later (at most 1.35e-21 s), and the
        // 20 CLK and 10 QS events dated on those landings moved with them, P
        // and QS by at most 4.5e-11 V.
        Pinned::Grid {
            points: 518,
            grid_hash: 0x0c47_8eb4_c677_1019,
        },
    ),
    (
        "every_activation_the_analog_side_sees_becomes_a_bit_exact_accepted_timepoint",
        "hardening_clock_divider",
        // Re-measured three times. 02921aeeb put the output behind an XSPICE
        // converter, which takes the deck off device truncation and onto the
        // voltage LTE (1607 -> 1856 points); faaf0e809's centred capacitor
        // current moved the grid by at most 4.7e-21 s and OUT by 1.2e-12 V;
        // both left OUT's error against the analytic 1020-ohm x 10 pF response
        // at 0.2566 V, the edge integrated over the step that ends on it. The
        // left-limit D/A drive solves each edge's own point with
        // the drive from before it and restarts the step leaving it: worst
        // 0.2566 -> 4.87e-3 V, mean 0.1116 -> 1.32e-3 V, the error one edge
        // adds 0.269 -> 4.1e-3 V (1856 -> 1861 points). All 101 `qdiv`
        // transitions stay bit-identical and all 200 activations are accepted
        // with their own bits.
        //
        // Re-measured, 1861 -> 1958, when zero-time D/A edges began
        // completing at a breakpoint one picosecond past their instant. Every
        // window after a QDIV edge gains that completion (+99), except the
        // first, 5 to 15 ns, which loses two: the step after the 5 ns edge's
        // completion resumes at 100 ps where the restart after the edge was
        // 13 ps, and the restart after the 10 ns activation is 36 ps rather
        // than 20 ps. Every event stays bit-identical. QDIV crosses half its
        // level 0.50 ps after each edge (mean 46.7 ps before); a 1 ps PWL
        // edge crosses at 0.5 ps. OUT's worst error against the analytic RC
        // response rose 4.87e-3 -> 5.76e-3 V and its mean 1.32e-3 ->
        // 1.39e-3 V, and neither moved at an edge. The worst is the step that
        // lands on the 15 ns activation, which is solved at order one: it grew
        // 0.870 -> 0.947 ns on the moved grid, and its error, which scales
        // with the square of the step, grew 4.27e-3 -> 5.04e-3 V.
        //
        // Re-measured, 1958 -> 1760, when the default dialect stopped solving
        // every breakpoint landing at order one: the 100 QDIV-edge landings
        // and the 100 clock-only landings are now trapezoidal, since the
        // drive holds its left limit on the landing point and nothing changes
        // inside the landing interval. Against the analytic response, the
        // local error those landings add fell 0.2198 -> 5.28e-3 V (edges)
        // and 0.1189 -> 6.60e-3 V (clock only), OUT's worst 5.76e-3 ->
        // 4.70e-4 V and its mean 1.39e-3 -> 2.13e-4 V. Every event stays
        // bit-identical.
        //
        // Re-measured when an HDL tick's seconds became the double nearest its
        // decimal (`ticks / 1e9` where it was `ticks * 1e-9`), with the run
        // stopping at the tick's own 1 us rather than at `1000 * 1e-9`: the
        // same 1760 points, all 101 QDIV transitions at the same values with
        // 42 of them one ulp earlier or later, every grid point within
        // 6.5e-21 s of where it was, and QDIV and OUT within 1.6e-14 V and
        // 8.1e-13 V point for point.
        //
        // Re-measured on Linux x64 when the transient stopped carrying a
        // nodal floor: the same 1760 points, grid 0x1b27_94c5_580c_3f52 ->
        // 0xeb89_2010_5782_1df1. It pins the point count and grid alone: the
        // voltage hash is a pin per platform.
        //
        // macOS ARM64 measured grid 0xf6b1_e4a3_34f1_efe8 until the step
        // controllers stopped taking their error ratio's root through the
        // platform's `pow`. macOS's rounded five of this run's 1355 cube
        // roots one ulp away from the correctly rounded value Linux's gave.
        // The first to reach the grid was the growth scale on the step to
        // 169.29 ns, 1.2450738825145895 for 1.2450738825145893: the restart
        // after the 170 ns activation is a tenth of that proposal, its
        // doublings carried the ulp, and the next truncation estimate turned
        // it into 1.7e-21 s at 171.21 ns, which every later point kept. The
        // root is now correctly rounded on every platform, and macOS measures
        // Linux's grid and voltage hash (0x00d9_39ce_b861_87f7).
        //
        // Re-measured on Windows x64, 1760 -> 1511, when an activation that
        // changes nothing the analog side reads stopped being a timepoint:
        // the 99 falling clock edges inside the run run inside the steps that
        // contain them, and the landing and restart each cost go with them.
        // All 100 QDIV edges stay accepted points with their own bits, and no
        // falling edge before the stop is one.
        //
        // Re-measured, 1511 -> 1512, when the default TRTOL went from 7 to 2,
        // LTspice's. All 101 QDIV transitions are bit-identical. OUT's error
        // against the exact response of 1020 ohm and 10 pF to QDIV's edges is
        // 6.62e-4 V at worst, where it was 6.21e-4 V, and 2.88e-4 V in the
        // mean, where it was 2.87e-4 V.
        Pinned::Grid {
            points: 1512,
            grid_hash: 0x4df5_f5ce_38b6_af5b,
        },
    ),
    (
        "an_activation_inside_the_breakpoint_merge_tolerance_is_delivered",
        "hardening_merge_window",
        // Re-measured, 334 -> 353, when zero-time D/A edges began completing
        // at a breakpoint one picosecond past their instant: each of QD's 19
        // edges adds that completion, and every event is bit-identical. The
        // restart after each edge here was already shorter than the
        // picosecond, so QD crosses half its level 0.01 ps after each edge
        // in both runs.
        //
        // The grid hash was re-measured when an HDL tick's seconds became the
        // double nearest its decimal: the same 353 points, QD's 20 values
        // unchanged with 10 of their instants one ulp away, 180 grid points
        // one ulp away, and the voltage hash unchanged.
        //
        // And again when an edge's completion became the tick image its
        // `edge + 1 ps` sum is within a floor of: the same 353 points and
        // voltage hash, with 10 of QD's 19 completions one ulp onto their
        // image.
        //
        // Re-measured, 353 -> 371, when a maximum step longer than the run
        // began resolving as omitted, so the solver's minimum is 1e-11 of the
        // shorter of the two. The run is now a millisecond under a
        // millisecond maximum step, which keeps the 10 fs minimum and 100 fs
        // merge tolerance the case is written for, with the module's 19
        // cycles confined to the first 20 ns: QD's 20 values at their
        // instants, 350 points up to 20 ns and 21 over the quiet rest.
        //
        // Re-measured, 371 -> 428, when acceptance stopped relabelling a
        // point with the time of a breakpoint up to ten floors ahead of it.
        // The step after each nanosecond activation restarts at the floor,
        // and that point was relabelled as the follow-up 50 fs later, after
        // 10 fs of integration. Each follow-up is now reached in steps of
        // its own. Through the last follow-up there are 390 points: the
        // origin, the 19 follow-ups, 10 points inside the first cycle, and
        // 20 inside each of the other 18. Those 20 are the restart doubling
        // to 63 floors, the D/A completion 1 ps after the edge, the resumed
        // step doubling to 65572 floors, the nanosecond activation, and the
        // points one and three floors after it. 38 quiet points follow.
        Pinned::Grid {
            points: 428,
            grid_hash: 0x99da_b953_3113_04b4,
        },
    ),
    // The three feedback decks were re-measured for the left-limit D/A drive
    // together: the same 36 points on the same grid, every event
    // bit-identical, and YA/YB against their 10k-loaded drives, held from
    // before each edge on the edge's own point, worst 3.2934 V -> 6.6e-14 V
    // (mean 9.1e-2 -> 2.0e-14 V) in all three.
    //
    // And together again, 36 -> 37, when zero-time D/A edges began
    // completing at a breakpoint one picosecond past their instant: YA and
    // YB flip at one instant, which adds that completion, every event is
    // bit-identical, and both cross half their level 0.5 ps after the edge
    // rather than 40 ps after; a 1 ps PWL edge crosses at 0.5 ps.
    //
    // And together again, 37 -> 38, when every analog read of a discrete
    // value began taking its left limit at the edge's own timepoint. `gain`
    // steps at `ca`'s 10.6 ns crossing and acts from the first instant after
    // it, so P holds gain one's 0.999 V on the crossing's own point where it
    // held gain two's 1.998 V, and `cb`, which crosses on the step `gain`
    // took, is landed one solver floor past the crossing (10.6 ns + 1e-20 s)
    // as a crossing a D/A step caused is: that landing is the added point.
    // YA and YB still rise together, once, at 12 ns.
    //
    // And together again when an HDL tick's seconds became the double nearest
    // its decimal (`ticks / 1e9` where it was `ticks * 1e-9`): the same 38
    // points, YA and YB's 12 ns rise one ulp earlier (1.2e-8 where it was
    // 1.2000000000000002e-8), and the 11 grid points after it moved with it.
    //
    // And together again when an A/D root began landing past its crossing
    // by 32 * EPSILON * t, half its root window, rather than one ulp: the
    // same 38 points, `ca`'s
    // 10.6 ns landing and the four restart points after it 45 ulps
    // (7.4e-23 s) later, `ca`'s and `q`'s events on them with them, and
    // every other point and event bit-identical.
    (
        "the_engine_asks_for_no_interior_root_on_a_feedback_carried_crossing",
        "hardening_feedback",
        Pinned::Grid {
            points: 38,
            grid_hash: 0x7cca_5291_b703_231b,
        },
    ),
    (
        "a_crossing_carried_between_two_instances_is_landed_on_once",
        "hardening_feedback_split",
        Pinned::Grid {
            points: 38,
            grid_hash: 0x7cca_5291_b703_231b,
        },
    ),
    (
        "a_carried_crossing_wakes_its_process_after_the_write_that_caused_it",
        "hardening_feedback_order",
        Pinned::Grid {
            points: 38,
            grid_hash: 0x7cca_5291_b703_231b,
        },
    ),
    (
        "an_off_grid_xspice_wake_is_dated_at_the_nearest_tick",
        "hardening_ceil_wake",
        // Re-measured for faaf0e809's centred capacitor current: the same 190
        // points, 23 of them moved by at most 3.5e-22 s, OUT by at most
        // 8.2e-14 V, every CLK/FROMX/QDIV event bit-identical, and OUT's error
        // against the analytic RC response unchanged (worst 1.949e-3 V).
        //
        // Re-measured again for the left-limit D/A drive: every
        // CLK/FROMX/QDIV event bit-identical, 190 -> 191 points. The error a
        // QDIV edge adds to OUT fell 3.20e-4 -> 2.7e-5 V (the 1 ps edge is now
        // exact, 3.2e-4 V before). OUT's run-wide worst rose 1.949e-3 ->
        // 2.465e-3 V and its mean 8.3e-4 -> 9.6e-4 V, and neither is at a D/A
        // edge: both come from the order-one steps the stepper lands on the
        // HDL clock's own activations at 5 and 10 ns with. That error scales
        // with the square of the approach step, which the moved grid happens
        // to reach 5 ns with at 0.312 ns rather than 0.222 ns (two
        // equalization steps instead of three), and the 10 ns landing adds
        // the same 1.7e-3 V in both runs.
        //
        // Re-measured, 191 -> 196, when zero-time D/A edges began completing
        // at a breakpoint one picosecond past their instant: each of QDIV's
        // five edges adds that completion, and every event is bit-identical.
        // The restart after each edge here was already shorter than the
        // picosecond, so QDIV crosses half its level 0.06 ps after each edge
        // in both runs.
        //
        // Re-measured, 196 -> 190, when the default dialect stopped solving
        // every breakpoint landing at order one. The eight landings on the
        // HDL clock's activations, which change no analog drive, are now
        // trapezoidal: their local error against the analytic RC response
        // fell 7.97e-3 -> 2.68e-4 V in sum, and OUT's run-wide worst
        // 2.463e-3 -> 5.01e-4 V, its mean 1.10e-3 -> 2.49e-4 V. Every
        // CLK/FROMX/QDIV event stays bit-identical.
        //
        // Re-measured, 190 -> 194, when an XSPICE wake moved from the tick
        // at or after it to the nearest one: each QDIV edge, a `#1` from a
        // wake 0.4 ps past its tick, now falls 1 ps earlier, 0.6 ps after the
        // FROMX edge. CLK and FROMX are bit-identical.
        //
        // Re-measured, 194 -> 196, when the default TRTOL went from 7 to 2,
        // LTspice's. Every CLK/FROMX/QDIV event is bit-identical, and OUT's
        // error against the exact response of 1020 ohm and 10 pF to QDIV's
        // edges fell 5.69e-4 -> 5.61e-4 V at worst and 2.68e-4 -> 2.65e-4 V
        // in the mean.
        Pinned::Whole(Fingerprint {
            points: 196,
            grid_hash: 0xdbd2_68e5_5182_cee4,
            volt_hash: 0x0f06_8bd0_0658_7adf,
        }),
    ),
    // Both rings were re-measured, 14 -> 25 and 14 -> 24, when a maximum
    // step longer than the run began resolving as omitted, so the solver's
    // minimum is 1e-11 of the shorter of the two. Each now runs a second
    // under a one-second maximum step, which keeps the 10 ps minimum the
    // cases are written for, with its ring disarmed after the 1.05 ns its
    // case is about. They were re-measured again, 25 -> 22 and 24 -> 23, when
    // an event that reaches nothing analog stopped restarting the step and
    // the step leaving such a landing began resuming the proposal the landing
    // cut: the floor grid through 1.06 ns (1.07 ns for the ten-picosecond
    // ring), then 14 points over the quiet rest of the second, where the
    // restart at the ring's last landing had left 17.
    (
        "a_coupled_code_model_schedule_inside_the_floor_is_delivered_at_the_landed_points",
        "hardening_ring_1p",
        Pinned::Whole(Fingerprint {
            points: 22,
            grid_hash: 0x570f_b773_50e3_579a,
            volt_hash: 0x2f25_4638_1d01_aceb,
        }),
    ),
    (
        "a_coupled_code_model_cadence_exactly_at_the_solver_floor_runs",
        "hardening_ring_10p",
        Pinned::Whole(Fingerprint {
            points: 23,
            grid_hash: 0xe359_3377_5739_b80f,
            volt_hash: 0x1e03_3c59_49d8_d351,
        }),
    ),
    (
        "a_toggling_boundary_clock_is_not_refused_as_a_zero_delay_loop",
        "hardening_toggling_two_minimums",
        // Both toggling clocks were re-measured for the left-limit D/A drive:
        // the same grids, every event bit-identical, and Q against
        // its 10k-loaded drive worst 3.2934 V -> 6.6e-14 V (means 1.77 V and
        // 8.1e-3 V -> 3.2e-14 V; the two-minimum clock moves at every point,
        // so before the change nearly every sample held the next level).
        //
        // Both re-measured again when an HDL tick's seconds became the double
        // nearest its decimal (`ticks / 1e9` where it was `ticks * 1e-9`).
        // Each clock's last toggle is on the stop time and is now recorded
        // there, where one ulp past the stop dropped it: 250 -> 251 and
        // 400 -> 401 transitions, every earlier one at the same value and at
        // most one ulp away. The grids keep their steps within 64 ulp up to
        // the last few toggles (index 245 of 252, 405 of 407), where the
        // steps around the recorded stop-time toggle rearrange: 253 -> 252
        // and 407 -> 408 points.
        //
        // Both re-measured, 252 -> 289 and 408 -> 439, when a maximum step
        // longer than the run began resolving as omitted, so the solver's
        // minimum is 1e-11 of the shorter of the two. Each run is now a
        // millisecond under a millisecond maximum step, which keeps the 10 fs
        // minimum the cases are written for, with the clock's 250 or 400
        // toggles after a nanosecond of quiet: one point per toggle, 250 and
        // 400, and 38 points over the quiet rest of each.
        //
        // Both grids re-measured when the clocks moved back to time zero,
        // once the first step stopped running over an activation inside the
        // floor of the origin (these clocks' first toggles, at 20 and 50 fs,
        // are not inside it). The counts hold: the origin, one point per
        // toggle (251 and 401 points through the last toggle), and 38 quiet
        // points after it.
        //
        // Both re-measured, 289 -> 399 and 439 -> 1237, when acceptance
        // stopped relabelling a point with the time of a breakpoint up to ten
        // floors ahead of it. The step after each toggle restarts at the
        // floor, and that point was relabelled as the next toggle, so each
        // clock advanced 20 or 50 fs over 10 fs of integration. Each toggle
        // is now reached in steps of its own. Through the last toggle:
        //
        // * The two-minimum clock takes the origin, its 250 toggles, and a
        //   point one floor after each of the 110 toggles whose interval to
        //   the next holds two whole floors: 361 points. The tick images
        //   round, so the other 139 intervals measure a hair under two
        //   floors and take one step.
        // * The five-minimum clock takes the origin, its 400 toggles, and
        //   the restart doubling inside each of its 399 later intervals, at
        //   one and three floors: 1199 points.
        //
        // Each run then takes 38 quiet points.
        Pinned::Grid {
            points: 399,
            grid_hash: 0xe957_f58b_e613_844c,
        },
    ),
    (
        "a_clock_five_minimum_steps_wide_is_refused_by_neither_guard",
        "hardening_toggling_five_minimums",
        Pinned::Grid {
            points: 1237,
            grid_hash: 0xa225_b1b1_ce38_83fd,
        },
    ),
];

/// What a fixture's case asserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pinned {
    /// Its point count, grid and voltages.
    Whole(Fingerprint),
    /// Its point count and grid alone: see "The transient carries no nodal
    /// floor" on [`FINGERPRINTED_FIXTURES`].
    Grid { points: usize, grid_hash: u64 },
}

impl Pinned {
    /// Whether `observed` is what this pins.
    fn holds(&self, observed: Fingerprint) -> bool {
        match *self {
            Pinned::Whole(expected) => observed == expected,
            Pinned::Grid { points, grid_hash } => {
                observed.points == points && observed.grid_hash == grid_hash
            }
        }
    }

    /// The records a fresh process must print for `key`.
    fn records(&self, key: &str) -> Vec<(String, String)> {
        match *self {
            Pinned::Whole(expected) => expected.records(key),
            Pinned::Grid { points, grid_hash } => vec![
                (format!("{key}_points"), points.to_string()),
                (format!("{key}_grid_hash"), format!("{grid_hash:016x}")),
            ],
        }
    }
}

/// Pin `result`'s fingerprint against [`FINGERPRINTED_FIXTURES`]'s entry.
///
/// Looked up by key rather than written out per case, so the table the
/// cross-process comparison re-runs and the pins the cases assert cannot
/// drift apart: a key with no entry fails here, and an entry whose test name
/// or key no case matches fails in
/// `mixed_fixture_hashes_are_identical_across_processes`.
fn pin_fixture(key: &str, result: &TransientResult) {
    let (_, _, expected) = FINGERPRINTED_FIXTURES
        .iter()
        .find(|(_, entry, _)| *entry == key)
        .unwrap_or_else(|| panic!("no fingerprint table entry for {key}"));
    let observed = fingerprint(result);
    if !expected.holds(observed) || determinism_fingerprint::emitting() {
        print_trace(key, result);
    }
    match *expected {
        Pinned::Whole(expected) => pin_fingerprint(key, observed, expected),
        Pinned::Grid { points, grid_hash } => pin_grid(key, observed, points, grid_hash),
    }
}

/// Print `result` word for word under `key`.
///
/// A hash cannot locate a changed sample. Preserve binary64 words and event
/// histories so failures on another target can be compared with a local
/// emission before deciding whether a baseline may move.
fn print_trace(key: &str, result: &TransientResult) {
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| format!("{:016x}", value.to_bits()))
            .collect::<Vec<_>>()
    };
    let events = result
        .digital_traces
        .iter()
        .map(|trace| {
            serde_json::json!({
                "node": trace.node_name,
                "points": trace.points.iter().map(|point| {
                    (format!("{:016x}", point.time.to_bits()), format!("{:?}", point.value))
                }).collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    let trace = serde_json::json!({
        "node_names": result.node_names,
        "time_bits": bits(&result.time),
        "step_bits": bits(&result.step_sizes),
        "voltage_bits": result.voltages.iter().map(|values| bits(values)).collect::<Vec<_>>(),
        "digital_events": events,
    });
    println!("TRIFAMILY_TRACE {key}={trace}");
}

/// Every hashed fixture, re-run in fresh processes.
///
/// Eight children, each running every fixture in the table serially with the
/// emit variable set. The count is eight rather than one because what this
/// looks for — an address, a hash iteration order, a cached module that
/// reached the answer — does not reproduce reliably on a single fresh
/// process, and eight is the count the audit's own determinism probe used.
/// It fits: four children over these twelve decks measured 2.9 s, so eight is
/// six seconds against the suite's own half-minute.
#[test]
fn mixed_fixture_hashes_are_identical_across_processes() {
    let (name, key, points) = TWO_CROSSINGS_PIN;
    let fixtures: Vec<&str> = FINGERPRINTED_FIXTURES
        .iter()
        .map(|(name, _, _)| *name)
        .chain([name])
        .collect();
    let pinned: Vec<(String, String)> = FINGERPRINTED_FIXTURES
        .iter()
        .flat_map(|(_, key, expected)| expected.records(key))
        .chain([(format!("{key}_points"), points.to_string())])
        .collect();
    assert_fingerprints_survive_new_processes("hardening", &fixtures, 8, &pinned);
}

/// The fixture pinned by point count alone, as `(test name, key, points)`:
/// see "One fixture is pinned by its point count instead" on
/// [`FINGERPRINTED_FIXTURES`].
///
/// Re-measured (88 -> 65): the restart after a landing no longer
/// doubles out of the solver floor (D10). Of the 22 accepted steps below
/// 1e-14 s around `clk`'s 2/3 ns fall, the 3 landings of the root chase
/// itself remain and the 19 doubling rungs after them are gone.
///
/// Re-measured again when zero-time D/A edges began completing at a
/// breakpoint one picosecond past their instant (65 -> 58).
/// `qa` and `qb` flip one picosecond apart, so `qa`'s completion is `qb`'s
/// edge. The restarts after the two edges used to be a tenth of the steps
/// between them, 0.1 and 0.07 ps, and the grid doubled back from them over
/// fourteen points to 431 ps. The stepper now crosses each edge's picosecond
/// in one step and resumes, at `qb`'s completion, the restart the edges
/// earned: seven points to 412 ps. Every event but `clk`'s 2/3 ns fall is
/// bit-identical, and that fall moved by 7.9e-23 s, the A/D root dated on the
/// moved grid.
///
/// Re-measured when a pending Verilog-A event short of the next breakpoint
/// began landing once the controller's proposal reaches it (58 -> 56). `clk`'s
/// 2/3 ns fall lies 1.3 ps before `ca`'s 0.668 ns PWL corner, and the
/// equalization ahead of that corner halved every step bounded to the fall:
/// from 604.4 ps the grid crept 636.2, 652.1, 660.1, 664.0, 666.0 ps before
/// landing. It now steps to 666.46 ps and lands. Every rise, and every `ca`,
/// `qa` and `qb` event, is bit-identical; the fall, which this test does not
/// pin, moved 1.3e-21 s toward 2/3 ns (8.6e-21 s late, was 9.9e-21 s).
///
/// `clk` moved from `sin(0 1 1g 0 0 -90)` to a behavioral `-cos` when the
/// native stepper began resolving sine sources whatever TSTEP says (56 -> 74
/// on the SIN deck, every step held to 24.7 ps). The behavioral clock steps as
/// the SIN one did before: the same 56 points, the approach step
/// `[0.3274, 0.4024]` ns the test describes.
///
/// Re-measured when a connect converter began dating its event at the
/// crossing its root located (56 -> 55). `clk`'s 2/3 ns fall read a rounding
/// short of the threshold on the point past the root, so the converter held,
/// the root chased the same crossing one solver floor later, and the fall
/// came on a point of its own 8.6e-21 s past 2/3 ns. It is now dated at the
/// located crossing, 1.4e-21 s before 2/3 ns, that point is gone, and every
/// later point moved by at most 1.0e-18 s. Every rise, and every `ca`, `qa`
/// and `qb` event, is bit-identical.
///
/// Re-measured when an A/D crossing began deciding only at a landing strictly
/// past its threshold (55 -> 56). The located crossing above is the chord's,
/// 1.4e-21 s before `-cos`'s exact root at 2/3 ns. The root's landing,
/// 32 * EPSILON * t (4.7e-24 s) past it, is still that far short of the root
/// and reads 7.7e-12 V short of the threshold, so it has not crossed and
/// holds. The fall is decided one solver floor (1e-20 s) later, on a point
/// of its own 8.6e-21 s past 2/3 ns, strictly past the root as a `cross()`
/// event is. This is a chord's error on a curved signal, 300 times the
/// landing's margin, not a rounding, so the point stays.
const TWO_CROSSINGS_PIN: (&str, &str, usize) = (
    "two_unfed_crossings_keep_their_own_instants_when_a_trial_lands_on_the_later_one",
    "hardening_two_crossings",
    56,
);

/// Print `result`'s fingerprint under `key`, and assert its point count
/// unless this run is emitting.
fn pin_points(key: &str, result: &TransientResult, expected: usize) {
    let observed = fingerprint(result);
    if observed.points != expected || determinism_fingerprint::emitting() {
        print_trace(key, result);
    }
    for (record, value) in observed.records(key) {
        println!("TRIFAMILY {record}={value}");
    }
    if !determinism_fingerprint::emitting() {
        assert_eq!(
            observed.points,
            expected,
            "{key}_points moved off its pinned value; re-measure with {}=1",
            determinism_fingerprint::EMIT_ENV
        );
    }
}

// ---------------------------------------------------------------------------
// Shared modules
// ---------------------------------------------------------------------------

/// A module that schedules its own activations, so its next event time is a
/// runtime breakpoint on every step.
const CLOCK_DIVIDER: &str = r#"
`include "disciplines.vams"
module clock_divider(p, n, qdiv);
    inout p, n;
    electrical p, n;
    output qdiv;
    reg clk, qdiv;
    initial clk = 1'b0;
    initial qdiv = 1'b0;
    always #5 clk = ~clk;
    always @(posedge clk) qdiv <= ~qdiv;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// A module with no self-scheduled activation at all: it moves only when the
/// analog side crosses its A/D threshold.
///
/// That is the shape the checkpoint hole hid behind. A module with a pending
/// `#delay` trips the missed-breakpoint guard on resume for reasons that have
/// nothing to do with the checkpoint's contents; this one has nothing pending,
/// so a resume used to succeed and answer.
const EXTERNAL_TOGGLE: &str = r#"
`include "disciplines.vams"
module external_toggle(p, n, clk, q);
    inout p, n;
    electrical p, n;
    input clk;
    output q;
    wire clk;
    reg q;
    initial q = 1'b0;
    always @(posedge clk) q <= ~q;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

fn divider_deck(model: &ModelFile, tstop_ns: u32) -> String {
    format!(
        "* a digital clock divider driving an analog RC across a d2a boundary\n\
         x1 p 0 qdiv clock_divider\n\
         rp p 0 1meg\n\
         r1 qdiv out 1k\n\
         c1 out 0 10p\n\
         .va \"{}\" clock_divider\n\
         .tran 1n {tstop_ns}n\n\
         .end\n",
        model.deck_path()
    )
}

fn external_toggle_deck(model: &ModelFile) -> String {
    format!(
        "* a module that only moves when the analog side crosses its threshold\n\
         vclk clk 0 pulse(0 3.3 5n 0.1n 0.1n 10n 20n)\n\
         x1 p 0 clk qs external_toggle\n\
         rp p 0 1meg\n\
         rq qs 0 10k\n\
         .va \"{}\" external_toggle\n\
         .tran 1n 200n\n\
         .end\n",
        model.deck_path()
    )
}

//=============================================================================
// Attack 1 — checkpoint and resume
//=============================================================================

/// Exercise public persisted restart, including its accepted seam and the
/// exact future analog trajectory and digital transitions.
fn assert_mixed_persisted_restart(deck: &str, signal: &str) {
    assert_mixed_persisted_restart_at(deck, signal, 100e-9);
}

/// [`assert_mixed_persisted_restart`] with the checkpoint at `at`.
fn assert_mixed_persisted_restart_at(deck: &str, signal: &str, at: f64) {
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    assert!(
        engine
            .preflight_transient_checkpoint_with_abort(&netlist, &rspice_core::NoAbort)
            .unwrap()
            .is_resumable()
    );
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[at],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let saved = &scheduled[0].checkpoint;
    let seam = baseline
        .time
        .iter()
        .position(|t| t.to_bits() == saved.time.to_bits())
        .unwrap();
    let text = saved
        .to_bytes(TransientCheckpointEncoding::Unpacked)
        .unwrap();
    let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "rspice_mixed_restart_{}_{sequence}.chk",
        std::process::id()
    ));
    saved
        .save_with_encoding(&path, TransientCheckpointEncoding::Packed)
        .unwrap();
    let loaded = TransientCheckpoint::load(&path);
    std::fs::remove_file(&path).unwrap();
    let restored = loaded.unwrap();
    assert_eq!(restored, TransientCheckpoint::from_bytes(&text).unwrap());
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &restored, 200e-9, 1e-9, &rspice_core::NoAbort)
        .unwrap();
    assert_eq!(resumed.node_names, baseline.node_names);
    for (actual, expected) in std::iter::once((&resumed.time, &baseline.time))
        .chain(resumed.voltages.iter().zip(&baseline.voltages))
        .chain(
            resumed
                .branch_currents
                .iter()
                .zip(&baseline.branch_currents),
        )
    {
        if expected.is_empty() {
            assert!(actual.is_empty());
            continue;
        }
        assert_eq!(actual.len(), expected.len() - seam);
        for (index, (actual, expected)) in actual.iter().zip(&expected[seam..]).enumerate() {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "restart differs at sample {index}: {actual} vs {expected}"
            );
        }
    }
    let expected = digital_points(&baseline, signal);
    let actual = digital_points(&resumed, signal);
    let held = expected
        .iter()
        .rev()
        .find(|(at, _)| *at <= saved.time)
        .unwrap();
    assert_eq!(actual[0], (saved.time, held.1.clone()));
    assert_eq!(
        actual
            .iter()
            .filter(|(at, _)| *at > saved.time)
            .collect::<Vec<_>>(),
        expected
            .iter()
            .filter(|(at, _)| *at > saved.time)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_mixed_checkpoint_restores_external_clock_state_without_initial_replay() {
    let model = ModelFile::new("checkpoint_external", EXTERNAL_TOGGLE);
    let deck = external_toggle_deck(&model);
    let baseline = run(&deck, 200e-9, 1e-9);
    pin_fixture("hardening_external_toggle", &baseline);
    assert!(
        digital_points(&baseline, "qs")
            .iter()
            .filter(|(t, _)| *t < 100e-9)
            .count()
            >= 4
    );
    assert_mixed_persisted_restart(&deck, "qs");
}

#[test]
fn a_mixed_checkpoint_restores_self_scheduled_events_without_initial_replay() {
    let model = ModelFile::new("checkpoint_divider", CLOCK_DIVIDER);
    assert_mixed_persisted_restart(&divider_deck(&model, 200), "qdiv");
}

/// A checkpoint on a D/A edge resumes onto the edge's completion.
///
/// `qdiv` flips at 105 ns, so the checkpoint is the edge's own accepted point,
/// where the converter asked for the breakpoint that completes the edge a
/// picosecond later. The resumed run evaluates no model at its first point,
/// so only the checkpoint can hand it that completion; without it the resumed
/// run steps over the completion the uninterrupted run lands on, and the two
/// part at the edge.
#[test]
fn a_mixed_checkpoint_on_a_d_a_edge_resumes_onto_the_edge_completion() {
    let model = ModelFile::new("checkpoint_edge", CLOCK_DIVIDER);
    let deck = divider_deck(&model, 200);
    let baseline = run(&deck, 200e-9, 1e-9);
    let edge = digital_points(&baseline, "qdiv")
        .iter()
        .map(|(at, _)| *at)
        .find(|at| (at - 105e-9).abs() < 1e-18)
        .expect("qdiv flips at 105 ns");
    assert!(
        baseline
            .time
            .iter()
            .any(|t| (t - (edge + 1e-12)).abs() < 1e-21),
        "the uninterrupted run lands on the edge's completion"
    );
    assert_mixed_persisted_restart_at(&deck, "qdiv", edge);
}

#[test]
fn a_mixed_checkpoint_restores_pending_xspice_events_through_disk() {
    let clock = ModelFile::new("restart_clock", CEIL_CLOCK);
    let divider = ModelFile::new("restart_divider", CEIL_DIVIDER);
    // The 100ns clock edge has committed at capture, while its off-grid
    // inverter response and the consequent HDL activation are still pending.
    let deck = format!(
        "HDL and XSPICE disk continuation\n\
         Xclock clk ceil_clock\n\
         Ainv clk fromx inverter\n\
         .model inverter d_inverter (rise_delay=100.4p fall_delay=100.4p)\n\
         Xdivider fromx qdiv ceil_divider\n\
         R1 qdiv out 1k\nC1 out 0 10p\n\
         .va \"{}\" ceil_clock\n.va \"{}\" ceil_divider\n.end\n",
        clock.deck_path(),
        divider.deck_path()
    );
    assert_mixed_persisted_restart(&deck, "qdiv");
}

#[test]
fn a_mixed_checkpoint_stream_survives_cancellation_and_resumes_pending_work() {
    let model = ModelFile::new("stream_divider", CLOCK_DIVIDER);
    let netlist = Netlist::parse(&divider_deck(&model, 200)).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let times = [50e-9, 100e-9, 150e-9];
    let (baseline, retained) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &times,
            &rspice_core::NoAbort,
        )
        .unwrap();
    let abort = rspice_core::abort_signal::AtomicAbort::new();
    let saved = std::sync::Mutex::new(Vec::new());
    let count = std::sync::Mutex::new(0usize);
    let publish = |point: &ScheduledTransientCheckpoint| {
        let mut count = count.lock().unwrap();
        assert_eq!(point, &retained[*count]);
        *saved.lock().unwrap() = point
            .checkpoint
            .to_bytes(TransientCheckpointEncoding::Packed)
            .unwrap();
        *count += 1;
        if *count == 2 {
            abort.set();
        }
        Ok(())
    };
    let error = engine
        .run_tran_checkpoint_stream_with_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientCheckpointStream {
                start: TransientCheckpointStart::Fresh(TransientStartupMode::OperatingPoint),
                times: &times,
                observer: &publish,
            },
            &abort,
        )
        .unwrap_err();
    assert!(matches!(error, SimulationError::Aborted));
    assert_eq!(*count.lock().unwrap(), 2);
    let checkpoint = TransientCheckpoint::from_bytes(&saved.into_inner().unwrap()).unwrap();
    let continued = std::sync::Mutex::new(0);
    let observe = |point: &ScheduledTransientCheckpoint| {
        assert_eq!(point, &retained[2]);
        *continued.lock().unwrap() += 1;
        Ok(())
    };
    let result = engine
        .run_tran_checkpoint_stream_with_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientCheckpointStream {
                start: TransientCheckpointStart::Resume(&checkpoint),
                times: &times[2..],
                observer: &observe,
            },
            &rspice_core::NoAbort,
        )
        .unwrap();
    assert_eq!(*continued.lock().unwrap(), 1);
    let seam = baseline
        .time
        .iter()
        .position(|t| t.to_bits() == checkpoint.time.to_bits())
        .unwrap();
    assert_eq!(result.time, baseline.time[seam..]);
    for (actual, expected) in result.voltages.iter().zip(&baseline.voltages) {
        assert_eq!(
            actual,
            if expected.is_empty() {
                &expected[..]
            } else {
                &expected[seam..]
            }
        );
    }
    let future = |result: &TransientResult| {
        digital_points(result, "qdiv")
            .into_iter()
            .filter(|(t, _)| *t > checkpoint.time)
            .collect::<Vec<_>>()
    };
    assert_eq!(future(&result), future(&baseline));
}

/// `checkpoint` saved packed and loaded back, which must be the same image.
fn through_disk(checkpoint: &TransientCheckpoint) -> TransientCheckpoint {
    let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "rspice_mixed_resume_{}_{sequence}.chk",
        std::process::id()
    ));
    checkpoint
        .save_with_encoding(&path, TransientCheckpointEncoding::Packed)
        .unwrap();
    let loaded = TransientCheckpoint::load(&path);
    std::fs::remove_file(&path).unwrap();
    let loaded = loaded.unwrap();
    assert_eq!(&loaded, checkpoint);
    loaded
}

/// Whether the canonical text of `checkpoint` names `text`.
fn image_names(checkpoint: &TransientCheckpoint, text: &str) -> bool {
    String::from_utf8(
        checkpoint
            .to_bytes(TransientCheckpointEncoding::Unpacked)
            .unwrap(),
    )
    .unwrap()
    .contains(text)
}

/// Every event trace of `result`, digital and real, as its name and its
/// points; a time and a real value as their bits.
fn event_traces(result: &TransientResult) -> Vec<(String, Vec<(u64, String)>)> {
    let digital = result.digital_traces.iter().map(|trace| {
        let points = trace.points.iter();
        let points = points.map(|point| (point.time.to_bits(), format!("{:?}", point.value)));
        (format!("digital {}", trace.node_name), points.collect())
    });
    let real = result.real_traces.iter().map(|trace| {
        let points = trace.points.iter();
        let points =
            points.map(|point| (point.time.to_bits(), format!("{:x}", point.value.to_bits())));
        (format!("real {}", trace.node_name), points.collect())
    });
    digital.chain(real).collect()
}

/// The run resumed from the checkpoint at `at` against the uninterrupted run,
/// bit for bit: the accepted times from the seam on, every node voltage and
/// branch current at them, and every digital and real event trace, which
/// holds its seam value at `at` and changes at the same instants to the same
/// values after it. Returns how many events the traces record after `at`.
fn assert_resumes_bit_for_bit(
    baseline: &TransientResult,
    resumed: &TransientResult,
    at: f64,
) -> usize {
    let seam = baseline
        .time
        .iter()
        .position(|t| t.to_bits() == at.to_bits())
        .unwrap_or_else(|| panic!("{at:e} is an accepted point of the uninterrupted run"));
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    assert!(
        bits(&resumed.time) == bits(&baseline.time[seam..]),
        "the accepted times from {at:e}"
    );
    assert_eq!(resumed.node_names, baseline.node_names);
    assert_eq!(resumed.branch_names, baseline.branch_names);
    let channels = |result: &TransientResult| {
        let names = result.node_names.iter().map(|name| format!("v({name})"));
        let names = names.chain(result.branch_names.iter().map(|name| format!("i({name})")));
        names
            .zip(result.voltages.iter().chain(&result.branch_currents))
            .map(|(name, values)| (name, values.clone()))
            .collect::<Vec<_>>()
    };
    let (actual, expected) = (channels(resumed), channels(baseline));
    assert_eq!(actual.len(), expected.len());
    let analog = expected
        .iter()
        .filter(|(_, values)| !values.is_empty())
        .count();
    for ((name, actual), (_, expected)) in actual.iter().zip(&expected) {
        let expected = if expected.is_empty() {
            &expected[..]
        } else {
            &expected[seam..]
        };
        assert!(bits(actual) == bits(expected), "{name} differs from {at:e}");
    }
    let split = |result: &TransientResult| {
        let traces = event_traces(result).into_iter();
        traces
            .map(|(name, points)| {
                let held = points
                    .iter()
                    .rev()
                    .find(|(t, _)| f64::from_bits(*t) <= at)
                    .map(|(_, value)| value.clone());
                let after = points.into_iter().filter(|(t, _)| f64::from_bits(*t) > at);
                (name, held, after.collect::<Vec<_>>())
            })
            .collect::<Vec<_>>()
    };
    let (actual, expected) = (split(resumed), split(baseline));
    assert_eq!(
        actual.iter().map(|(name, ..)| name).collect::<Vec<_>>(),
        expected.iter().map(|(name, ..)| name).collect::<Vec<_>>()
    );
    for (actual, expected) in actual.iter().zip(&expected) {
        assert!(actual == expected, "{} differs from {at:e}", expected.0);
    }
    let events: usize = expected.iter().map(|(_, _, after)| after.len()).sum();
    println!(
        "resumed from {at:e}: {} accepted points, {analog} analog channels, {events} events \
         on {} traces, bit for bit",
        resumed.time.len(),
        expected.len()
    );
    assert!(resumed.time.len() > 1, "the resumed run moves");
    events
}

/// A real that steps by 0.5 every 20 ns from 0.25.
const STEPPING_REAL: &str = r#"
module stepping_real(s);
 output s; wreal s;
 real v;
 initial v = 0.25;
 always #20 v = v + 0.5;
 assign s = v;
endmodule
"#;

/// The automatic real-to-voltage converter a wreal port takes onto an
/// electrical net is checkpointed with its ramp: a run resumed from between
/// two steps, or from a step's own instant (where the converter has started
/// its ramp and asked for the breakpoint that completes it), continues the
/// uninterrupted run bit for bit.
#[test]
fn an_automatic_real_to_voltage_converter_resumes_bit_for_bit() {
    let model = ModelFile::new("stepping_real", STEPPING_REAL);
    let deck = format!(
        "* one automatic real-to-voltage converter\nX1 s stepping_real\nR1 s 0 1k\n\
         .va \"{}\" stepping_real\n.end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let capability = engine
        .preflight_transient_checkpoint_with_abort(&netlist, &rspice_core::NoAbort)
        .unwrap();
    assert!(capability.is_resumable(), "{:?}", capability.blockers());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[90e-9, 100e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let s = baseline.node_index_named("s").unwrap();
    let held = baseline.time.iter().rposition(|t| *t <= 150e-9).unwrap();
    assert_eq!(
        baseline
            .try_voltage_waveform(s)
            .expect("node index in range")[held],
        3.75,
        "seven steps by 150 ns"
    );
    assert_eq!(scheduled.len(), 2);
    for point in &scheduled {
        assert!(image_names(&point.checkpoint, "__rspice_auto_real_to_v_"));
        let saved = through_disk(&point.checkpoint);
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &saved, 200e-9, 1e-9, &rspice_core::NoAbort)
            .unwrap();
        let events = assert_resumes_bit_for_bit(&baseline, &resumed, saved.time);
        assert!(events >= 4, "the real steps on after the seam");
    }
}

/// A real stepping 1 -> 3 at 50 ns and, halfway up that ramp, to 2 at 80 ns,
/// behind the connect rule's `r2e` with equal 100 ns edges, which the build
/// converts with its own linear real-to-voltage converter at a 100 ns
/// transition.
const RAMPED_REAL: &str = r#"
module ramped_real(r);
 output r; wreal r;
 real v;
 initial begin v = 1.0; #50 v = 3.0; #30 v = 2.0; end
 assign r = v;
endmodule
"#;

/// A checkpoint taken inside the converter's second ramp resumes from the
/// ramp it saved: from 1.6 V at 80 ns, the level the first ramp had reached,
/// to 2 V at 180 ns. A converter resumed with fresh state would know no
/// earlier target and start that ramp from 0 V, 0.48 V or more lower at every
/// point to 150 ns.
#[test]
fn a_resumed_real_to_voltage_converter_continues_its_saved_ramp() {
    let mut source = format!("`include \"disciplines.vams\"\n`timescale 1ns/1ps\n{RAMPED_REAL}");
    for (_, module) in rspice_veriloga::connect::library::BUILTIN_REAL_CONNECT_MODULES {
        source.push_str(module);
    }
    source.push_str(
        "connectrules deck;\n    connect r2e #(.trise(100n), .tfall(100n));\nendconnectrules\n",
    );
    let model = ModelFile::hdl("ramped_real", &source);
    let deck = format!(
        "* a ramp interrupted by the next step\n.hdl \"{}\" module=ramped_real\n\
         .options connectrules=deck\nx1 out ramped_real\nrl out 0 1k\n.end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[100e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let checkpoint = &scheduled[0].checkpoint;
    assert!(image_names(checkpoint, "__rspice_real_to_v"));
    let saved = through_disk(checkpoint);
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &saved, 200e-9, 1e-9, &rspice_core::NoAbort)
        .unwrap();
    assert_resumes_bit_for_bit(&baseline, &resumed, saved.time);
    let out = resumed.node_index_named("out").unwrap();
    let mut checked = 0;
    for (t, v) in resumed.time.iter().zip(
        resumed
            .try_voltage_waveform(out)
            .expect("node index in range"),
    ) {
        if *t <= 100e-9 || *t > 150e-9 {
            continue;
        }
        let fraction = (t - 80e-9) / 100e-9;
        let (saved, fresh) = (1.6 + 0.4 * fraction, 2.0 * fraction);
        assert!(
            (v - saved).abs() < 1e-9,
            "v(out) at {t:e}: {v}, saved ramp {saved}"
        );
        assert!(saved - fresh >= 0.48 - 1e-9, "{saved} against {fresh}");
        checked += 1;
    }
    assert!(checked >= 40, "{checked} accepted points inside the ramp");
}

/// A clock and a stepping real from one module.
const CLOCKED_REAL: &str = r#"
module clocked_real(clk, r);
 output clk; reg clk;
 output r; wreal r;
 real v;
 initial begin clk = 1'b0; v = 0.5; end
 always #10 clk = ~clk;
 always #15 v = v + 0.25;
 assign r = v;
endmodule
"#;

/// Each real-valued event model a deck can name keeps its state in its
/// context, so each resumes bit for bit under a mixed host: `d_to_real` on the
/// clock, `real_gain` and the clocked `real_delay` on the stepping real,
/// `real_to_v` and `r_to_v` onto nodes, and `v_to_real` sampling one of them
/// back into a real that a third converter drives.
#[test]
fn every_real_valued_event_model_resumes_bit_for_bit() {
    let model = ModelFile::new("clocked_real", CLOCKED_REAL);
    let deck = format!(
        "* the real-valued event models\nX1 clk r clocked_real\n\
         Ad2r clk dr d2r\n.model d2r d_to_real (zero=-1 one=2 delay=1n)\n\
         Again r rg gainm\n.model gainm real_gain (gain=2 out_offset=0.1 delay=2n)\n\
         Adly rg clk rd dly\n.model dly real_delay (delay=3n)\n\
         Aout rd out drv\n.model drv real_to_v (transition_time=4n)\n\
         Aout2 dr out2 drv2\n.model drv2 r_to_v (transition_time=2n)\n\
         Aobs out obs obsm\n.model obsm v_to_real (gain=0.5)\n\
         Aout3 obs out3 drv\n\
         Rout out 0 1k\nRout2 out2 0 1k\nRout3 out3 0 1k\n\
         .va \"{}\" clocked_real\n.end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let capability = engine
        .preflight_transient_checkpoint_with_abort(&netlist, &rspice_core::NoAbort)
        .unwrap();
    assert!(capability.is_resumable(), "{:?}", capability.blockers());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            200e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[47e-9, 100e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    for net in ["dr", "rg", "rd", "obs"] {
        let points = baseline.real_trace_named(net).unwrap_or_default();
        assert!(points.len() >= 4, "{net} moves: {points:?}");
    }
    for point in &scheduled {
        let saved = through_disk(&point.checkpoint);
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &saved, 200e-9, 1e-9, &rspice_core::NoAbort)
            .unwrap();
        let events = assert_resumes_bit_for_bit(&baseline, &resumed, saved.time);
        assert!(events >= 40, "every model publishes after the seam");
    }
}

/// A clock and four data streams from one module, each at its own period.
const STORAGE_STIMULUS: &str = r#"
module storage_stimulus(clk, a, b, c, d);
 output clk, a, b, c, d;
 reg clk, a, b, c, d;
 initial begin clk = 1'b0; a = 1'b0; b = 1'b0; c = 1'b1; d = 1'b0; end
 always #10 clk = ~clk;
 always #17 a = ~a;
 always #23 b = ~b;
 always #29 c = ~c;
 always #37 d = ~d;
endmodule
"#;

/// Each XSPICE flip-flop and latch, and the frequency divider, keeps its
/// stored bit and the levels it last saw in its context, so each resumes bit
/// for bit under a mixed host from between two clock edges and from an edge.
#[test]
fn every_xspice_flip_flop_latch_and_divider_resumes_bit_for_bit() {
    let model = ModelFile::new("storage_stimulus", STORAGE_STIMULUS);
    let deck = format!(
        "* the storage models\nX1 clk a b c d storage_stimulus\n\
         Adff a clk NULL NULL q1 nq1 dffm\n.model dffm d_dff (clk_delay=1n)\n\
         Ajk a b clk NULL NULL q2 nq2 jkm\n.model jkm d_jkff (clk_delay=2n)\n\
         At c clk NULL NULL q3 nq3 tm\n.model tm d_tff (clk_delay=1n)\n\
         Asr b c clk NULL NULL q4 nq4 srm\n.model srm d_srff (clk_delay=1n)\n\
         Adl a d NULL NULL q5 nq5 dlm\n.model dlm d_dlatch (data_delay=1n enable_delay=1n)\n\
         Asl a c d NULL NULL q6 nq6 slm\n.model slm d_srlatch (sr_delay=1n enable_delay=1n)\n\
         Adiv clk q7 divm\n.model divm d_fdiv (div_factor=3 high_cycles=1)\n\
         Adac [q1 q2 q3 q4 q5 q6 q7] [o1 o2 o3 o4 o5 o6 o7] dac\n\
         .model dac dac_bridge (out_low=0 out_high=1)\n\
         R1 o1 0 1k\nR2 o2 0 1k\nR3 o3 0 1k\nR4 o4 0 1k\nR5 o5 0 1k\nR6 o6 0 1k\nR7 o7 0 1k\n\
         .va \"{}\" storage_stimulus\n.end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let capability = engine
        .preflight_transient_checkpoint_with_abort(&netlist, &rspice_core::NoAbort)
        .unwrap();
    assert!(capability.is_resumable(), "{:?}", capability.blockers());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            300e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[115e-9, 150e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    for net in ["q1", "q2", "q3", "q4", "q5", "q6", "q7"] {
        let changes = digital_points(&baseline, net).len();
        assert!(changes >= 3, "{net} moves: {changes} points");
    }
    for point in &scheduled {
        let saved = through_disk(&point.checkpoint);
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &saved, 300e-9, 1e-9, &rspice_core::NoAbort)
            .unwrap();
        let events = assert_resumes_bit_for_bit(&baseline, &resumed, saved.time);
        assert!(events >= 40, "every model publishes after the seam");
    }
}

/// What a run's HDL printed, with the run's outcome: an engine of its own
/// collects the output, and the run gets its own model control.
fn recorded<T>(
    run: impl FnOnce(&Engine, &dyn rspice_core::AbortSignal) -> Result<T, SimulationError>,
) -> (
    Result<rspice_core::SimulationOutcome<T>, SimulationError>,
    Vec<rspice_core::config::HdlOutputRecord>,
) {
    let collector = std::sync::Arc::new(rspice_core::config::HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let outcome = Engine::new(config).run_with_outcome(&rspice_core::NoAbort, run);
    (outcome, collector.take())
}

/// The result of a run the design finished, and its finish record.
fn finished<T>(
    outcome: Result<rspice_core::SimulationOutcome<T>, SimulationError>,
) -> (T, rspice_core::ModelFinish) {
    match outcome {
        Ok(rspice_core::SimulationOutcome::Finished {
            result: Some(result),
            finish,
        }) => (result, finish),
        Ok(rspice_core::SimulationOutcome::Finished { result: None, .. }) => {
            panic!("the run finished before its first time step")
        }
        Ok(rspice_core::SimulationOutcome::Completed(_)) => panic!("the run was not finished"),
        Err(error) => panic!("the run failed: {error}"),
    }
}

/// The finish a checkpointed or resumed run ended with, which the run's own
/// finish record must be: no checkpoint is taken after a finish.
fn ended_by_finish(end: rspice_core::engine::TransientEnd) -> rspice_core::ModelFinish {
    match end {
        rspice_core::engine::TransientEnd::Finished(finish) => finish,
        rspice_core::engine::TransientEnd::Checkpoint(checkpoint) => panic!(
            "a checkpoint at {:e} after the design finished the run",
            checkpoint.time
        ),
    }
}

/// Two whole runs, bit for bit: accepted times, every channel and every
/// event trace.
fn assert_runs_bit_for_bit(expected: &TransientResult, actual: &TransientResult) {
    assert_resumes_bit_for_bit(expected, actual, expected.time[0]);
    assert!(
        event_traces(actual) == event_traces(expected),
        "event traces"
    );
}

/// The output records a run resumed at `seam` prints: the uninterrupted
/// run's, from the first point it accepts after the seam.
fn printed_after(
    records: &[rspice_core::config::HdlOutputRecord],
    seam: f64,
) -> Vec<rspice_core::config::HdlOutputRecord> {
    records
        .iter()
        .filter(|record| {
            !matches!(record.point, rspice_core::config::HdlPoint::Transient { time } if time <= seam)
        })
        .cloned()
        .collect()
}

/// The mixed corpus's C12 testbench (`full`), its stop time, maximum step
/// and startup mode.
fn ldo_testbench() -> (Netlist, f64, f64, TransientStartupMode) {
    corpus_transient("c12-ldo-tb/deck/full.tran.cir")
}

/// The mixed corpus's transient deck at `deck`, its stop time, maximum step
/// and startup mode.
fn corpus_transient(deck: &str) -> (Netlist, f64, f64, TransientStartupMode) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/mixed-corpus")
        .join(deck);
    let netlist = Netlist::parse_file(&path)
        .unwrap_or_else(|error| panic!("{} parses: {error}", path.display()));
    let (step, stop, start, max_step, uic) = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            rspice_core::netlist::AnalysisCommand::Tran {
                step,
                stop,
                start,
                max_step,
                uic,
            } => Some((*step, *stop, *start, *max_step, *uic)),
            _ => None,
        })
        .expect("the deck has a .tran card");
    let max_step =
        rspice_core::execution::resolve_transient_maximum_step(step, stop, start, max_step)
            .unwrap();
    (netlist, stop, max_step, TransientStartupMode::from_uic(uic))
}

/// The mixed corpus's C12 testbench, checkpointed inside its trim sequence,
/// resumes bit for bit on either route, to the testbench's own `$finish`.
/// Its readings reach the LDO's analog side on `meas` through the automatic
/// real-to-voltage converter, which once refused every checkpoint of the
/// deck.
#[test]
fn the_ldo_testbench_resumes_bit_for_bit_from_inside_its_trim_sequence() {
    let (netlist, stop, max_step, startup) = ldo_testbench();
    let capability = Engine::default()
        .preflight_transient_checkpoint_with_abort(&netlist, &rspice_core::NoAbort)
        .unwrap();
    assert!(capability.is_resumable(), "{:?}", capability.blockers());
    // Code 8 latches at 800 us and is read 92.5 us later.
    let (outcome, printed) = recorded(|engine, abort| {
        engine.run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            max_step,
            startup,
            &[850e-6],
            abort,
        )
    });
    let ((baseline, scheduled), finish) = finished(outcome);
    let checkpoint = &scheduled[0].checkpoint;
    assert!(image_names(checkpoint, "__rspice_auto_real_to_v_"));
    let saved = through_disk(checkpoint);
    let (outcome, resumed_printed) = recorded(|engine, abort| {
        engine.run_tran_resume_with_abort(&netlist, &saved, stop, max_step, abort)
    });
    let ((resumed, end), resumed_finish) = finished(outcome);
    assert_eq!(ended_by_finish(end), finish);
    assert_eq!(resumed_finish, finish);
    let events = assert_resumes_bit_for_bit(&baseline, &resumed, saved.time);
    assert_eq!(events, 1, "the verdict rises once, after the seam");
    assert_eq!(resumed_printed, printed_after(&printed, saved.time));
    assert!(
        matches!(
            resumed_printed.last().map(|record| &record.stream),
            Some(rspice_core::config::HdlStream::Finish { stop: false, .. })
        ),
        "the resumed run prints the testbench's `$finish`: {resumed_printed:?}"
    );
    let meas = baseline.node_index_named("meas").unwrap();
    let moved = baseline
        .try_voltage_waveform(meas)
        .expect("node index in range")[baseline.time.len() - 1];
    assert!(moved > 1.0, "the last reading reaches meas: {moved}");
}

/// A checkpointed run of the C12 testbench completes at its `$finish`, with
/// the plain run's result bit for bit and the same finish record, and ends
/// finished: no checkpoint follows a finish.
#[test]
fn a_checkpointed_ldo_testbench_completes_at_its_finish() {
    let (netlist, stop, max_step, startup) = ldo_testbench();
    let (outcome, printed) = recorded(|engine, abort| {
        engine.run_tran_with_startup_mode_and_abort(&netlist, stop, max_step, startup, abort)
    });
    let (plain, finish) = finished(outcome);
    let rspice_core::ModelFinishPoint::Transient { time } = finish.point else {
        panic!("a transient finish, got {finish:?}");
    };
    assert!(
        time < stop,
        "the testbench finishes at {time:e}, before {stop:e}"
    );
    assert_eq!(plain.time.last(), Some(&time));
    let (outcome, checkpointed_printed) = recorded(|engine, abort| {
        engine.run_tran_checkpointed_with_startup_mode_and_abort(
            &netlist, stop, max_step, startup, abort,
        )
    });
    let ((checkpointed, end), checkpointed_finish) = finished(outcome);
    assert_eq!(ended_by_finish(end), finish);
    assert_eq!(checkpointed_finish, finish);
    assert_runs_bit_for_bit(&plain, &checkpointed);
    assert_eq!(checkpointed_printed, printed);
}

/// The mixed corpus's C8 rung (d), the biquad on SystemVerilog real nettype
/// nets (IEEE 1800-2017 section 6.6.7), runs bit for bit as rung (c), the
/// same biquad on Verilog-AMS `wreal` nets: a real net with one driver
/// carries the same values whichever way it is declared. Same accepted
/// times, every node and branch, every event trace and every printed line.
#[test]
fn the_ladders_nettype_biquad_runs_bit_for_bit_as_its_wreal_twin() {
    let run = |variant: &str| {
        let (netlist, stop, max_step, startup) =
            corpus_transient(&format!("c08-ladder/deck/{variant}.tran.cir"));
        let (outcome, printed) = recorded(|engine, abort| {
            engine.run_tran_with_startup_mode_and_abort(&netlist, stop, max_step, startup, abort)
        });
        match outcome {
            Ok(rspice_core::SimulationOutcome::Completed(result)) => (result, printed),
            Ok(rspice_core::SimulationOutcome::Finished { finish, .. }) => {
                panic!("{variant} finished early: {finish:?}")
            }
            Err(error) => panic!("{variant} failed: {error}"),
        }
    };
    let (wreal, wreal_printed) = run("wr");
    let (nettype, nettype_printed) = run("sv");
    assert_runs_bit_for_bit(&wreal, &nettype);
    assert_eq!(nettype_printed, wreal_printed);
    // The biquad's output reaches the quantizer: the step overshoots 0.6 V.
    let out = wreal.node_index_named("out").unwrap();
    let peak = wreal
        .try_voltage_waveform(out)
        .expect("node index in range")
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(peak > 0.6, "out peaks at {peak}");
}

/// A clock divider that ends its run with `task` at 137 ns, between two
/// clock edges, behind the analog side its divided output drives.
fn ending_divider(task: &str) -> (ModelFile, Netlist) {
    let model = ModelFile::new(
        "ending_divider",
        &CLOCK_DIVIDER
            .replace("module clock_divider", "module ending_divider")
            .replace("endmodule", &format!("    initial #137 {task};\nendmodule")),
    );
    let deck = divider_deck(&model, 200).replace("clock_divider", "ending_divider");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    (model, netlist)
}

/// A design's `$finish`, `$stop` or `$fatal` ends a checkpointed run as it
/// ends a plain one: there, complete, with the same result, finish record and
/// HDL records bit for bit, and no checkpoint after it. A checkpoint taken
/// before the end resumes to it, bit for bit, and a checkpoint scheduled at
/// the end is not taken. A `$fatal` fails a run through its own fatal record,
/// which a frontend counts, never through a checkpoint error.
#[test]
fn a_design_that_ends_its_run_completes_checkpointed_and_resumed_runs() {
    use rspice_core::config::{HdlSeverity, HdlStream};
    for (task, last) in [
        (
            "$finish",
            HdlStream::Finish {
                stop: false,
                level: 1,
            },
        ),
        (
            "$stop",
            HdlStream::Finish {
                stop: true,
                level: 1,
            },
        ),
        (
            "$fatal(1, \"the divider gave up\")",
            HdlStream::Diagnostic {
                severity: HdlSeverity::Fatal,
            },
        ),
    ] {
        a_design_end_completes_checkpointed_and_resumed_runs(task, &last);
    }
}

/// The finish names the task that ended the run, the line it was written
/// on, and a `$fatal`'s message, never `$finish` for all three.
#[test]
fn a_design_finish_names_its_task_line_and_message() {
    use rspice_core::ModelFinishTask;
    for (task, expected, message) in [
        ("$finish", ModelFinishTask::Finish, None),
        ("$stop(2)", ModelFinishTask::Stop, None),
        (
            "$fatal(1, \"gave up after %0d edges\", 13)",
            ModelFinishTask::Fatal,
            Some("gave up after 13 edges"),
        ),
    ] {
        let (model, netlist) = ending_divider(task);
        let (outcome, _) =
            recorded(|engine, abort| engine.run_tran_with_abort(&netlist, 200e-9, 1e-9, abort));
        let (_, finish) = finished(outcome);
        assert_eq!(finish.task, expected, "{task}");
        assert_eq!(finish.message.as_deref(), message, "{task}");
        let source = finish.source.clone().expect("the call's line");
        let written = std::fs::read_to_string(&source.file)
            .unwrap_or_else(|error| panic!("{task}: {source:?}: {error}"));
        let line = written.lines().nth(source.line as usize - 1).unwrap_or("");
        assert!(
            line.contains(task.split('(').next().unwrap()),
            "{task}: {line:?}"
        );
        let _ = model;
        let shown = finish.to_string();
        assert!(shown.contains(expected.name()), "{shown}");
        assert!(
            shown.contains(&format!("{}:{}", source.file, source.line)),
            "{shown}"
        );
    }
}

fn a_design_end_completes_checkpointed_and_resumed_runs(
    task: &str,
    last: &rspice_core::config::HdlStream,
) {
    let (_model, netlist) = ending_divider(task);
    let (stop, step) = (200e-9, 1e-9);
    let (outcome, printed) =
        recorded(|engine, abort| engine.run_tran_with_abort(&netlist, stop, step, abort));
    let (plain, finish) = finished(outcome);
    assert_eq!(
        finish.point,
        rspice_core::ModelFinishPoint::Transient { time: 137e-9 },
        "{task}"
    );
    assert_eq!(
        printed.last().map(|record| &record.stream),
        Some(last),
        "{task}: {printed:?}"
    );

    let (outcome, checkpointed_printed) = recorded(|engine, abort| {
        engine.run_tran_checkpointed_with_abort(&netlist, stop, step, abort)
    });
    let ((checkpointed, end), checkpointed_finish) = finished(outcome);
    assert_eq!(ended_by_finish(end), finish);
    assert_eq!(checkpointed_finish, finish);
    assert_runs_bit_for_bit(&plain, &checkpointed);
    assert_eq!(checkpointed_printed, printed);

    // The second scheduled time falls due at the stop's own accepted point,
    // after the stop: that one is not taken.
    let (outcome, _) = recorded(|engine, abort| {
        engine.run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &[100e-9, 137e-9],
            abort,
        )
    });
    let ((baseline, scheduled), _) = finished(outcome);
    assert_runs_bit_for_bit(&plain, &baseline);
    assert_eq!(scheduled.len(), 1, "only the checkpoint before the stop");
    let saved = through_disk(&scheduled[0].checkpoint);
    let (outcome, resumed_printed) = recorded(|engine, abort| {
        engine.run_tran_resume_with_abort(&netlist, &saved, stop, step, abort)
    });
    let ((resumed, end), resumed_finish) = finished(outcome);
    assert_eq!(ended_by_finish(end), finish);
    assert_eq!(resumed_finish, finish);
    let events = assert_resumes_bit_for_bit(&plain, &resumed, saved.time);
    assert!(events > 0, "the divider keeps toggling after the seam");
    assert_eq!(resumed_printed, printed_after(&printed, saved.time));
    println!(
        "{task}: finished at {:e}; resumed from {:e} with {} records after the seam",
        plain.time[plain.time.len() - 1],
        saved.time,
        resumed_printed.len()
    );
}

/// Analog-only Verilog-A checkpoint compatibility remains intact alongside the
/// mixed runtime extension.
#[test]
fn an_analog_only_veriloga_deck_still_resumes() {
    const ANALOG_ONLY: &str = r#"
`include "disciplines.vams"
module analog_only_route(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;
    let model = ModelFile::new("checkpoint_analog", ANALOG_ONLY);
    let deck = format!(
        "* an analog-only module across a checkpoint\n\
         v1 in 0 sin(0 1 20meg)\n\
         x1 in mid analog_only_route\n\
         c1 mid 0 1n\n\
         rmid mid 0 10k\n\
         .va \"{}\" analog_only_route\n\
         .tran 1n 200n\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    assert!(
        engine
            .preflight_transient_checkpoint_with_abort(&netlist, &rspice_core::NoAbort)
            .expect("the capability preflight elaborates this deck")
            .is_resumable(),
        "an analog-only Verilog-A deck must have a resumable checkpoint"
    );
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            200.0e-9,
            1.0e-9,
            TransientStartupMode::OperatingPoint,
            &[100.0e-9],
            &rspice_core::NoAbort,
        )
        .expect("the scheduled baseline run completes");
    let checkpoint = &scheduled[0].checkpoint;
    assert!(
        baseline
            .time
            .iter()
            .any(|time| time.to_bits() == checkpoint.time.to_bits()),
        "the checkpoint must be an accepted baseline point"
    );
    let (resumed, _) = engine
        .run_tran_resume_with_abort(
            &netlist,
            checkpoint,
            200.0e-9,
            1.0e-9,
            &rspice_core::NoAbort,
        )
        .expect(
            "an analog-only Verilog-A deck must still resume; the mixed refusal is about a \
             module's digital half, not about the `.VERILOGA` route",
        );
    assert!(
        resumed
            .time
            .first()
            .is_some_and(|time| *time >= checkpoint.time),
        "the resumed run must start at the checkpoint, not at zero"
    );
    assert!(
        resumed
            .time
            .last()
            .is_some_and(|time| (*time - 200.0e-9).abs() < 1.0e-15),
        "and must run to tstop, saw {:?}",
        resumed.time.last()
    );
    assert!(
        resumed.digital_traces.is_empty(),
        "an analog-only module opens no digital trace channel, resumed or not"
    );
}

//=============================================================================
// Attack 2 — circuit clones
//=============================================================================

/// **Attack 2.** Every analysis that hands a worker its own `CircuitData`
/// copies a mixed module only after its held equilibrium is committed.
///
/// This is the structural claim in `circuit::mixed_signal`'s documentation —
/// "a `CircuitData` clone … never captures speculative state". AC's and
/// noise's frequency chunks clone the circuit to feed worker threads, and
/// distortion rebuilds its operator at offset biases; all three now run on a
/// mixed module, so the claim is held by the bias preparation instead of by a
/// refusal: the time-zero settle is committed before any copy is taken, so
/// every copy holds the same settled state, and no copy can run the discrete
/// half. Two identical runs therefore answer bit-for-bit alike, and a serial
/// and a chunked AC sweep agree exactly.
///
/// Named individually rather than looped over a list, so a regression on one
/// analysis fails on that analysis's name.
#[test]
fn every_analysis_that_copies_the_circuit_copies_the_held_equilibrium() {
    let model = ModelFile::new("clone_held", CLOCK_DIVIDER);
    let deck = format!(
        "* a mixed module linearized around its held equilibrium\n\
         x1 p 0 qdiv clock_divider\n\
         rp p 0 1meg\n\
         vac p 0 dc 0.1 ac 1 distof1 0.01\n\
         rload qdiv 0 1k\n\
         .va \"{}\" clock_divider\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    // Enough points that the AC and noise sweeps take their chunked path.
    let frequencies = (0..64)
        .map(|index| 1.0e3 * 1.2f64.powi(index))
        .collect::<Vec<_>>();

    let ac = engine
        .run_ac(&netlist, &frequencies)
        .expect("AC analysis runs on the held equilibrium");
    let again = engine
        .run_ac(&netlist, &frequencies)
        .expect("AC analysis runs twice");
    for (first, second) in ac.iter().zip(&again) {
        assert_eq!(
            first
                .voltages
                .iter()
                .map(|value| (value.re.to_bits(), value.im.to_bits()))
                .collect::<Vec<_>>(),
            second
                .voltages
                .iter()
                .map(|value| (value.re.to_bits(), value.im.to_bits()))
                .collect::<Vec<_>>(),
            "two AC runs differ at {} Hz",
            first.frequency
        );
    }
    let noise = engine
        .run_noise(&netlist, 1, &frequencies, 300.15)
        .expect("noise analysis runs on the held equilibrium");
    assert!(
        noise
            .iter()
            .all(|point| point.output_noise_density.is_finite()),
        "every noise point is finite"
    );
    engine
        .run_distortion_with_abort(&netlist, &frequencies[..2], None, &NoAbort)
        .expect("distortion analysis runs on the held equilibrium");
}

/// **Attack 2, periodic half.** A driven divider closes its 20 ns orbit
/// under shooting. Linearizing the scheduler for PAC and driven pnoise
/// remains unsupported. Both routes must identify the authored module
/// before a harmonic solve can omit its equations and return a spectrum.
#[test]
fn every_periodic_small_signal_analysis_refuses_a_mixed_module_first() {
    use rspice_core::identity::AnalysisKind;

    let model = ModelFile::new("periodic_refusals", CLOCK_DIVIDER);
    let deck = format!(
        "* a mixed module asked for a periodic small-signal answer\n\
         x1 p 0 qdiv clock_divider\n\
         rp p 0 1meg\n\
         vdrive p 0 SIN(0 0.1 50meg) AC 1\n\
         rload qdiv 0 1k\n\
         cload qdiv 0 1p\n\
         .va \"{}\" clock_divider\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());

    let fundamental = 50.0e6;
    let orbit = engine
        .run_pss(
            &netlist,
            rspice_core::analysis::PssConfig::new(fundamental)
                .with_harmonics(5)
                .with_tstab(80e-9),
        )
        .expect("shooting replays the clock and the divider")
        .result;
    assert!((orbit.period - 20e-9).abs() < 1e-20);
    let node = orbit
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("qdiv"))
        .expect("the divider drives its analog load");
    let output = &orbit.waveforms[node].values;
    // The divider switches high at 5 ns, low at 15 ns. A frozen or omitted
    // host cannot reproduce both levels or close the low boundary.
    let middle = orbit.time.partition_point(|&time| time < 10e-9);
    assert!(output[0].abs() < 1e-3 && output[middle] > 0.5);
    assert!((output.last().unwrap() - output[0]).abs() < 1e-3);

    let refusal = |route: &str,
                   kind: AnalysisKind,
                   analysis: &str,
                   outcome: Result<String, SimulationError>| {
        let error = match outcome {
            Ok(answer) => panic!(
                "{route} must refuse a mixed module rather than assemble the periodic \
                 system without it; it answered with {answer}"
            ),
            Err(error) => error,
        };
        let SimulationError::UnsupportedCapability(refusal) = &error else {
            panic!("the {route} refusal is a typed capability refusal: {error}");
        };
        assert_eq!(
            refusal.capability, "analysis.mixed_signal.discrete_state",
            "{error}"
        );
        assert_eq!(refusal.instance.as_deref(), Some("x1"), "{error}");
        assert_eq!(refusal.module.as_deref(), Some("clock_divider"), "{error}");
        assert_eq!(refusal.analysis_kind, Some(kind), "{error}");
        assert_eq!(error.descriptor().analysis_kind, Some(kind), "{error}");
        let lowered = error.to_string().to_lowercase();
        assert!(
            lowered.contains(&analysis.to_lowercase()),
            "the {route} refusal must name the analysis: {error}"
        );
        assert!(
            lowered.contains("linearize the running digital scheduler"),
            "the {route} refusal must name the capability it is missing: {error}"
        );
        assert!(
            lowered.contains("run a transient analysis for the coupled waveform"),
            "the {route} refusal must offer a recovery: {error}"
        );
    };

    refusal(
        "PAC",
        AnalysisKind::Pac,
        "PAC analysis",
        engine
            .run_pac(
                &netlist,
                PacConfig::new()
                    .with_sweep(1.0e3, 1.0e4, 2)
                    .with_sidebands(-1, 1)
                    .with_input_source("vdrive")
                    .with_output_node("qdiv")
                    .with_fundamental(fundamental),
            )
            .map(|result| {
                format!(
                    "a PAC result at {} Hz (converged={})",
                    result.fundamental_freq, result.converged
                )
            }),
    );
    refusal(
        "driven pnoise",
        AnalysisKind::PNoise,
        "pnoise analysis",
        engine
            .run_pnoise(&netlist, fundamental, &[1.0e3], "p", None, None, 1)
            .map(|_| "a driven pnoise spectrum".to_string()),
    );
}

/// **Attack 2, host half.** A clone of a running host shares no state it can
/// write through, and neither copy can commit the other's trial.
///
/// The engine takes no clone mid-trial — the trial is opened and closed inside
/// one call — but `MixedSignalHost` derives `Clone` because `CircuitData` does,
/// and every payload sits behind a copy-on-write cell. So the property that
/// makes the derive safe is worth pinning directly: a clone taken while a trial
/// is open is a complete, independent image of that trial, and committing on
/// one moves nothing in the other.
#[test]
fn a_clone_of_a_running_host_is_an_independent_image_of_it() {
    let mut driver = ProbeDriver::new();
    driver.land_on_activations_before(10.0e-9, &probe_voltages(false));
    assert_eq!(
        driver.host.read_digital("c").expect("c is readable"),
        "0",
        "the boundary must be settled low before the trial that moves it"
    );

    // Open a trial and move the boundary inside it, so the clone is taken over
    // state that is speculative rather than settled.
    driver.begin_and_settle(10.0e-9, &probe_voltages(true));

    let mut clone = driver.host.clone();
    assert!(
        clone.checkpoint().is_err(),
        "a clone taken mid-trial must carry the open trial, so it is not checkpointable"
    );

    // Commit on the clone. The original still holds the same open trial.
    clone
        .accept_trial()
        .expect("the clone commits its own trial");
    assert_eq!(
        clone.read_digital("c").expect("c is readable"),
        "1",
        "the clone's commit must have landed"
    );
    driver
        .host
        .reject_trial()
        .expect("the original's trial is still open and still rejectable");
    assert_eq!(
        driver.host.read_digital("c").expect("c is readable"),
        "0",
        "the clone's commit must not have reached the original"
    );
    assert_eq!(
        driver
            .host
            .next_event_time()
            .expect("the schedule is readable"),
        None,
        "and neither must the reaction the clone's commit scheduled"
    );
    driver
        .host
        .checkpoint()
        .expect("the original is idle again, and checkpointable");
}

//=============================================================================
// Attack 3 — swept re-runs
//=============================================================================

/// **Attack 3.** A `.STEP` expansion's answer at one sweep point does not
/// depend on which points ran before it.
///
/// One engine runs one deck many times over a sweep, and a mixed module is
/// built fresh on each `build_circuit` — but the compiled `.va` behind it is a
/// process-wide cache entry keyed by path, shared across every run. If any
/// running state travelled with that entry rather than with the host, a sweep's
/// third point would answer differently depending on whether the first or the
/// second preceded it.
///
/// The attack is order, not repetition: three sweep points are run forwards and
/// then backwards through the same engine, and each point's digital trace has
/// to be identical between the two orders. A cache that carried state would
/// have to carry it symmetrically to survive that, which nothing does by
/// accident.
#[test]
fn a_swept_rerun_starts_the_module_from_its_initial_blocks_every_time() {
    let model = ModelFile::new("swept_toggle", EXTERNAL_TOGGLE);
    let deck = format!(
        "* a clock period swept across three values\n\
         .param tper=20n\n\
         vclk clk 0 pulse(0 3.3 5n 0.1n 0.1n 'tper/2' 'tper')\n\
         x1 p 0 clk qs external_toggle\n\
         rp p 0 1meg\n\
         rq qs 0 10k\n\
         .va \"{}\" external_toggle\n\
         .tran 1n 400n\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let command = StepCommand {
        target: StepTarget::Param,
        name: "tper".to_string(),
        param_name: None,
        sweep: StepSweep::List(vec![20.0e-9, 40.0e-9, 80.0e-9]),
    };
    let values = command.sweep.values();
    let swept = engine
        .step_netlists_for_command(&netlist, &command, &values)
        .expect("the sweep expands");
    assert_eq!(swept.len(), 3, "the sweep must produce three netlists");

    let mut forward = Vec::new();
    for (value, stepped) in &swept {
        let result = engine
            .run_tran(stepped, 400.0e-9, 1.0e-9)
            .unwrap_or_else(|error| panic!("sweep point {value:e} runs: {error}"));
        forward.push(digital_points(&result, "qs"));
    }
    let mut backward = vec![Vec::new(); swept.len()];
    for (index, (value, stepped)) in swept.iter().enumerate().rev() {
        let result = engine
            .run_tran(stepped, 400.0e-9, 1.0e-9)
            .unwrap_or_else(|error| panic!("sweep point {value:e} re-runs: {error}"));
        backward[index] = digital_points(&result, "qs");
    }

    // Vacuity first: the three points must actually be three different
    // circuits, or an order-independence claim is about nothing.
    assert!(
        forward[0].len() > forward[1].len() && forward[1].len() > forward[2].len(),
        "a slower clock must give fewer toggles, saw {} / {} / {}",
        forward[0].len(),
        forward[1].len(),
        forward[2].len()
    );

    for (index, (first, second)) in forward.iter().zip(&backward).enumerate() {
        assert_eq!(
            first, second,
            "sweep point {index} ({:e}) answered differently depending on what ran before it",
            values[index]
        );
    }
}

//=============================================================================
// Attack 4 — Newton under stress
//=============================================================================

/// **Attack 4.** Starving Newton changes how much work the solver does at every
/// timepoint and changes nothing about the module.
///
/// `stamp_mixed_transient_trial` opens a *probe* trial for every Newton
/// evaluation and rolls it back before the stamp returns, whether or not the
/// stamp succeeded. So the number of evaluations a timepoint takes, the
/// tolerances they are judged against, and whether any of them was abandoned
/// are all invisible to the digital half.
///
/// Three configurations are run against the reference: a one-iteration
/// transient ceiling, tolerances no solve can meet, and both together. Each is
/// a different amount of Newton work — and each has to produce the same digital
/// trace, transition for transition and bit for bit, because a rejected trial
/// commits nothing.
///
/// `tests/veriloga/veriloga_mixed_signal_route.rs` pins the neighbouring case, where the
/// *step controller* rejects timepoints on truncation error. The two are
/// separate paths: that one rejects an accepted-candidate trial, this one
/// abandons a Newton evaluation inside one.
#[test]
fn newton_work_never_reaches_the_module() {
    let model = ModelFile::new("newton_stress", CLOCK_DIVIDER);
    let deck = format!(
        "* the divider driving a diode-loaded rc, so Newton has real work\n\
         x1 p 0 qdiv clock_divider\n\
         rp p 0 1meg\n\
         r1 qdiv out 1k\n\
         c1 out 0 10p\n\
         d1 out 0 dmod\n\
         .model dmod d (is=1e-16 n=1 rs=0.1 cjo=2p)\n\
         .va \"{}\" clock_divider\n\
         .tran 1n 200n\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let reference = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 200.0e-9, 1.0e-9)
        .expect("the reference run completes");
    let expected = digital_points(&reference, "qdiv");
    assert!(
        expected.len() >= 10,
        "the reference must exercise the boundary, saw {expected:?}"
    );

    let starved = || SimulationConfig {
        transient_nonlinear_max_iterations: Some(1),
        transient_max_iterations: 1,
        ..SimulationConfig::default()
    };
    let impossible = || {
        // Positive, so the configuration validates, and far below any residual
        // a floating-point solve can produce.
        let convergence_config = rspice_core::engine::ConvergenceConfig {
            voltage_reltol: 1.0e-300,
            voltage_abstol: 1.0e-300,
            residual_reltol: 1.0e-300,
            current_abstol: 1.0e-300,
            ..rspice_core::engine::ConvergenceConfig::default()
        };
        SimulationConfig {
            convergence_config,
            ..SimulationConfig::default()
        }
    };
    let both = || SimulationConfig {
        transient_nonlinear_max_iterations: Some(1),
        transient_max_iterations: 1,
        ..impossible()
    };

    let mut completed_constrained_runs = 0;
    for (label, config) in [
        ("a one-iteration transient ceiling", starved()),
        ("tolerances no solve can meet", impossible()),
        ("both at once", both()),
    ] {
        let result = match Engine::new(config).run_tran(&netlist, 200.0e-9, 1.0e-9) {
            Ok(result) => {
                completed_constrained_runs += 1;
                result
            }
            // A failure the boundary explains names what it shows there, and
            // is still a convergence failure.
            Err(
                SimulationError::ConvergenceFailed(_)
                | SimulationError::MixedConvergenceFailed { .. },
            ) => continue,
            Err(error) => {
                panic!(
                    "with {label} the run must still complete or refuse with a convergence \
                     diagnostic; got: {error}"
                )
            }
        };
        let observed = digital_points(&result, "qdiv");
        assert_eq!(
            observed.len(),
            expected.len(),
            "with {label} the module took a different number of transitions"
        );
        for (index, (actual, wanted)) in observed.iter().zip(&expected).enumerate() {
            assert_eq!(
                actual.1, wanted.1,
                "with {label}, transition {index} settled to a different value"
            );
            assert_eq!(
                actual.0.to_bits(),
                wanted.0.to_bits(),
                "with {label}, transition {index} moved from {:e} to {:e}",
                wanted.0,
                actual.0
            );
        }
    }
    assert!(
        completed_constrained_runs > 0,
        "at least one constrained run must complete and verify the accepted boundary trace"
    );
}

/// **Attack 4, host half.** A stamp that fails leaves a trial that rolls back
/// to exactly what it found.
///
/// The engine's rollback is unconditional — `stamp_mixed_transient_trial`
/// rejects the trial and only then propagates the stamp's error — and this is
/// the property that makes that correct. A stamp handed a non-finite solution
/// refuses; the trial is still open, and rejecting it restores the digital
/// half, the event schedule and the boundary values to their pre-trial state.
#[test]
fn a_failed_stamp_leaves_a_trial_that_rolls_back_exactly() {
    let mut driver = ProbeDriver::new();
    driver.land_on_activations_before(10.0e-9, &probe_voltages(false));
    let settled = driver.host.read_digital("c").expect("c is readable");
    let settled_event = driver
        .host
        .next_event_time()
        .expect("the schedule is readable");

    driver.begin_and_settle(10.0e-9, &probe_voltages(true));
    assert_ne!(
        driver
            .host
            .next_event_time()
            .expect("the schedule is readable"),
        settled_event,
        "the trial must have moved the module, or the rollback proves nothing"
    );

    let mut nonfinite = probe_voltages(true);
    nonfinite[1] = f64::NAN;
    let error = driver
        .host
        .stamp(&nonfinite, |_, _, _| {}, |_, _| {})
        .expect_err("a non-finite candidate must be refused rather than stamped");
    assert!(
        matches!(error, MixedSignalError::Analog { .. }),
        "the refusal must be the analog one: {error}"
    );

    driver
        .host
        .reject_trial()
        .expect("a trial whose stamp failed is still open, and still rejectable");
    assert_eq!(
        driver.host.read_digital("c").expect("c is readable"),
        settled,
        "the rollback must restore the boundary value"
    );
    assert_eq!(
        driver
            .host
            .next_event_time()
            .expect("the schedule is readable"),
        settled_event,
        "the rollback must restore the event schedule"
    );
    driver
        .host
        .checkpoint()
        .expect("no trial is open, so the module is checkpointable again");
}

//=============================================================================
// Oscillation and zero-delay loops
//=============================================================================

/// A comparator whose digital inverse drives its own reference. No delay
/// anywhere in the loop.
const INVERTING_LOOP: &str = r#"
`include "disciplines.vams"
module inverting_loop(p, n, c, y);
    inout p, n;
    electrical p, n;
    input c;
    output y;
    wire c;
    reg y;
    initial y = 1'b0;
    always @(c) y = ~c;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// A zero-delay A/D-to-D/A loop has no consistent startup solution. The
/// transient's start is refused as an astable, naming the boundary
/// transitions the startup's solves went round; no accepted timepoint exists
/// from which an accepted-history diagnostic could be built.
#[test]
fn a_cross_domain_zero_delay_loop_is_refused_by_naming_its_participants() {
    let model = ModelFile::new("inverting_loop", INVERTING_LOOP);
    let deck = format!(
        "* a comparator whose digital inverse drives its own reference\n\
         x1 p 0 cin yout inverting_loop\n\
         rp p 0 1meg\n\
         rfb yout cin 1\n\
         rin cin 0 1meg\n\
         vkick kick 0 pulse(0 3.3 1n 0.1n 0.1n 5n 10n)\n\
         rkick kick cin 100k\n\
         .va \"{}\" inverting_loop\n\
         .tran 0.1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let error = Engine::new(SimulationConfig::default())
        .run_tran(
            &Netlist::parse(&deck).expect("the deck parses"),
            20.0e-9,
            0.1e-9,
        )
        .map(drop)
        .expect_err("a loop with no startup solution is refused");
    let error = astable_refusal(&error, rspice_core::identity::AnalysisKind::Tran);
    let lowered = error.to_lowercase();
    assert!(
        lowered.contains("mixed verilog-ams instance 'x1'"),
        "the diagnostic must name the X-card the loop is inside: {error}"
    );
    assert!(
        lowered.contains("net `c` on circuit node") && lowered.contains("read by the module"),
        "the diagnostic must name the net the module reads: {error}"
    );
    assert!(
        lowered.contains("net `y` on circuit node") && lowered.contains("driven by the module"),
        "the diagnostic must name the net the module drives: {error}"
    );
    assert!(
        error.contains("1 0 1 0"),
        "the diagnostic must show the alternation, which is the evidence that the count \
         is measuring feedback rather than a fast signal: {error}"
    );
    assert!(
        lowered.contains("the operating point's solves went round a cycle of discrete states")
            && lowered
                .contains("start this transient with uic instead, or give its start with .ic"),
        "the diagnostic must identify the startup's solves and say how to start: {error}"
    );
}

/// The same loop, enabled after a valid operating point.
///
/// Every move of it is now an accepted timepoint of its own. `y` acts on the
/// analog solution from the first instant after the point that moved it — the
/// left limit of a D/A edge — so the crossing it carries on `c` is landed one
/// minimum step later, and that landing moves `y` again. The stepper is pinned
/// at its floor one landing per point, and the refusal names the loop from its
/// accepted history rather than naming the floor.
#[test]
fn a_cross_domain_loop_enabled_after_startup_is_refused_by_naming_its_participants() {
    let model = ModelFile::new(
        "enabled_loop",
        r#"
module enabled_loop(p, n, c, en, y);
    inout p, n; electrical p, n;
    input c, en; output y;
    wire c, en; reg y;
    initial y = 1'b0;
    always @(c or en) y = en ? ~c : 1'b0;
    analog I(p,n) <+ V(p,n)/1000000.0;
endmodule
"#,
    );
    let deck = format!(
        "* enable feedback after a valid operating point\n\
         x1 p 0 cin en yout enabled_loop\n\
         rp p 0 1meg\nrfb yout cin 1\nrin cin 0 1meg\n\
         ven en 0 pulse(0 3.3 1n 0 0 10n 20n)\n\
         .va \"{}\" enabled_loop\n.tran 0.1n 3n\n.end\n",
        model.deck_path()
    );
    let error = error_for(&deck, 3e-9, 0.1e-9);
    let lowered = error.to_ascii_lowercase();
    assert!(
        lowered.contains("mixed verilog-ams instance 'x1'"),
        "{error}"
    );
    assert!(
        lowered.contains("net `c` on circuit node") && lowered.contains("read by the module"),
        "the diagnostic must name the net the module reads: {error}"
    );
    assert!(
        lowered.contains("net `y` on circuit node") && lowered.contains("driven by the module"),
        "the diagnostic must name the net the module drives: {error}"
    );
    assert!(
        lowered.contains("consecutive accepted timepoints"),
        "startup must have succeeded, and the loop must be refused from the timepoints it \
         was accepted at: {error}"
    );
    assert!(error.contains("1 0 1 0"), "{error}");
    // Each net names the converter it crosses, as the build's insertion
    // record does, and the process a net the module reads wakes.
    for expected in [
        "(deck net `cin`; read by the module through converter __rspice_auto_adc_",
        " (a2d), waking x1.always#",
        "(deck net `yout`; driven by the module through converter __rspice_auto_dac_",
        " (d2a))",
    ] {
        assert!(lowered.contains(expected), "missing `{expected}`: {error}");
    }
    // The inserted A/D converter's own input root watches the same net as
    // `c`; it was listed again as `__rspice_auto_adc_5.in[0]` "on circuit
    // node 0".
    assert!(
        !lowered.contains("input `__rspice_auto") && !lowered.contains("circuit node 0 "),
        "the diagnostic names the author's nets, not a converter's own input: {error}"
    );
}

/// An inverter whose input and output share one deck net: the A/D reads `n`
/// and the D/A drives it with the inverse, so no value of `n` is consistent.
const SHORTED_INVERTER: &str = "`include \"disciplines.vams\"
`timescale 1ns/1ps
module inv(a, y);
  input a;
  output y;
  assign y = ~a;
endmodule
";

fn shorted_deck(model: &ModelFile, module: &str, analysis: &str) -> String {
    format!(
        "* a module whose output drives its own input\n\
         .hdl \"{}\" module={module}\n\
         .param vcc=3.3\n\
         xi n n {module}\n\
         c1 n 0 1p\n\
         {analysis}\n\
         .end\n",
        model.deck_path()
    )
}

/// **No operating point exists for an inverting loop through converters.**
/// The operating point is refused as an astable loop rather than reported as
/// a GMIN failure, naming both converters, the deck net and the process
/// between them; a DC sweep's point is refused the same way.
#[test]
fn an_inverting_loop_through_converters_is_refused_at_the_operating_point() {
    let model = ModelFile::hdl("shorted_inverter", SHORTED_INVERTER);
    for (analysis, kind) in [
        (".op", rspice_core::identity::AnalysisKind::Op),
        (
            "v1 s 0 0\nr1 s 0 1k\n.dc v1 0 1 0.5",
            rspice_core::identity::AnalysisKind::Dc,
        ),
    ] {
        let netlist = Netlist::parse(&shorted_deck(&model, "inv", analysis)).expect("parses");
        let engine = Engine::new(SimulationConfig::default());
        let error = if analysis == ".op" {
            engine.run_dc_op(&netlist).map(drop)
        } else {
            engine.run_dc_sweep(&netlist, "v1", 0.0, 1.0, 0.5).map(drop)
        }
        .expect_err("no operating point exists");
        let error = astable_refusal(&error, kind);
        let lowered = error.to_lowercase();
        let file = model.file_name().to_lowercase();
        for expected in [
            "mixed verilog-ams instance 'xi': the operating point's solves went round a cycle"
                .to_owned(),
            "net `a` on circuit node".to_owned(),
            "(deck net `n`; read by the module through converter __rspice_auto_adc_".to_owned(),
            format!(" (a2d), waking xi.assign#0 (continuous assign, {file}:6))"),
            "net `y` on circuit node".to_owned(),
            "(deck net `n`; driven by the module through converter __rspice_auto_dac_".to_owned(),
            format!(" (d2a), written by xi.assign#0 (continuous assign, {file}:6))"),
            "1 0 1 0".to_owned(),
            "the circuit is astable".to_owned(),
        ] {
            assert!(
                lowered.contains(&expected),
                "{analysis}: missing `{expected}`: {error}"
            );
        }
    }
}

/// The control: a buffer whose output drives its own input has a fixed
/// point at either level, and the operating point solves.
#[test]
fn a_buffer_loop_through_converters_solves_at_the_operating_point() {
    let model = ModelFile::hdl(
        "shorted_buffer",
        "`include \"disciplines.vams\"\nmodule buf1(a, y);\n  input a;\n  output y;\n  assign y = a;\nendmodule\n",
    );
    let netlist = Netlist::parse(&shorted_deck(&model, "buf1", ".op")).expect("parses");
    Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("a buffer loop has an operating point");
}

/// C3's 555 timer as the corpus runs it: the comparators are XSPICE
/// `adc_bridge` code models on event nets the Verilog flip-flop reads, and the
/// flip-flop's outputs drive the discharge transistor through built-in D/A
/// converters. `card` replaces the corpus deck's analysis card and `reset`,
/// where given, the source that pulses the reset input.
fn timer_555(card: &str, reset: Option<&str>) -> Netlist {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/mixed-corpus/c03-dcosim/net");
    let mut shared =
        std::fs::read_to_string(dir.join("555.shared")).expect("the corpus 555 netlist");
    if let Some(reset) = reset {
        let pulsed = "Vpulse reset 0 PULSE {vcc} 0.2 0 1u 1u 2u 51m";
        assert!(shared.contains(pulsed), "the corpus 555 pulses its reset");
        shared = shared.replace(pulsed, reset);
    }
    let verilog = dir.join("555.v").display().to_string().replace('\\', "/");
    Netlist::parse(&format!(
        "* C3 555 timer\n.verilog \"{verilog}\" vl555\n{shared}\n{card}\n.end\n"
    ))
    .expect("the 555 deck parses")
}

/// The refusal an astable mixed loop gets, checked for its typed identity;
/// returns the message a person reads.
fn astable_refusal(error: &SimulationError, kind: rspice_core::identity::AnalysisKind) -> String {
    let SimulationError::UnsupportedCapability(refusal) = error else {
        panic!(
            "a loop with no fixed point is a typed refusal, not a convergence failure: {error:?}"
        );
    };
    assert_eq!(
        refusal.capability, "analysis.mixed_signal.astable",
        "{error}"
    );
    assert_eq!(refusal.analysis_kind, Some(kind), "{error}");
    error.to_string()
}

/// **An astable mixed loop has no operating point, and says so.** The 555
/// timer's comparators, flip-flop and discharge switch form a loop with no
/// consistent discrete state at t = 0: discharge off charges the timing node
/// past the upper threshold, which resets the flip-flop and turns discharge
/// on, which pulls the node below the lower threshold, which sets it again.
///
/// The operating point's solves show exactly that: 29,419 rejected solves
/// changed the joint boundary state 27,523 times among eight states and ended
/// alternating between (Trigger 0, Threshold 1, Q 0) and (Trigger 1,
/// Threshold 0, Q 1). It used to report the solver's last aid failing
/// ("Newton-Raphson iteration limit exceeded" on the corpus route); it is now
/// refused by name, with the nets that toggle, who drives each, and the
/// analysis that works.
#[test]
fn the_555_timer_operating_point_is_refused_as_an_astable_loop() {
    let error = Engine::new(SimulationConfig::default())
        .run_dc_op(&timer_555(".op", None))
        .map(drop)
        .expect_err("an astable has no operating point");
    let message = astable_refusal(&error, rspice_core::identity::AnalysisKind::Op);
    let SimulationError::UnsupportedCapability(refusal) = &error else {
        unreachable!()
    };
    assert!(
        refusal
            .instance
            .as_deref()
            .is_some_and(|instance| instance.eq_ignore_ascii_case("x555.xverilog")),
        "the refusal is placed on the flip-flop's instance: {error:?}"
    );
    let lowered = message.to_lowercase();
    for expected in [
        "unsupported capability [analysis.mixed_signal.astable] in op for 'x555.xverilog': \
         mixed verilog-ams instance 'x555.xverilog': the operating point's solves went round a \
         cycle of discrete states and never settled",
        // The comparators' event nets, read directly, with the code models
        // that drive them and the assigns they wake.
        "net `trigger` on circuit node",
        "(deck net `x555.under_trigger`; read by the module, driven by \
         x555.atrigger_comparator (adc_bridge), waking x555.xverilog.assign#3 (continuous \
         assign, 555.v:16), x555.xverilog.assign#4 (continuous assign, 555.v:17))",
        "net `threshold` on circuit node",
        "(deck net `x555.over_threshold`; read by the module, driven by \
         x555.athresh_comparator (adc_bridge), waking x555.xverilog.assign#4 (continuous \
         assign, 555.v:17))",
        // The flip-flop's outputs, through their D/A converters, with the
        // processes on the loop that write them.
        "net `q` on circuit node",
        "(deck net `output`; driven by the module through converter __rspice_auto_dac_",
        " (d2a), written by x555.xverilog.always#1 (always, 555.v:23))",
        "net `qbar` on circuit node",
        "(deck net `x555.qbar`; driven by the module through converter __rspice_auto_dac_",
        " (d2a), written by x555.xverilog.assign#2 (continuous assign, 555.v:12))",
        "0 1 0 1 0 1 0",
        "the discrete state has no consistent value at the operating point; the circuit is \
         astable. a transient needs no operating point: run one with uic, or give its start \
         with .ic",
    ] {
        assert!(
            lowered.contains(expected),
            "missing `{expected}`: {message}"
        );
    }
    assert!(
        !lowered.contains("net `reset`"),
        "the reset input holds still and is not part of the loop: {message}"
    );
    assert!(
        !lowered.contains("initial#"),
        "the initial block sets Q once and is not on the loop: {message}"
    );
}

/// **A settling mixed operating point converges as it did.** The same 555
/// with its reset held asserted has an operating point: Q is held low, so
/// discharge is on and the timing node sits below the lower threshold. Its
/// solves toggle the comparators once (Trigger 0 to 1, Threshold 1 to 0) on
/// the way there, and nothing about the refusal touches a solve that ends.
#[test]
fn a_mixed_operating_point_that_settles_after_toggling_still_converges() {
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&timer_555(".op", Some("Vpulse reset 0 0.2")))
        .expect("a 555 held in reset has an operating point");
    let voltage = |name: &str| {
        let index = result
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("node {name} in {:?}", result.node_names));
        result.node_voltages[index]
    };
    assert!(
        voltage("output").abs() < 1e-3,
        "Q held low drives the output to ground, saw {}",
        voltage("output")
    );
    assert!(
        voltage("trigger_threshold") < 4.0,
        "discharge on holds the timing node below the trigger reference, saw {}",
        voltage("trigger_threshold")
    );
}

/// **An analog failure beside a mixed module keeps its own error.** The node
/// a buffer reads has no real operating point, so every aid fails, and as the
/// iterate wanders across the converter's threshold the buffer's input and
/// output toggle together, 62 times each in a strict alternation over the
/// last solves. That is a cycle of discrete states, but not a loop: what the
/// buffer drives never reaches what it reads, except through ground. The
/// failure stays the convergence failure it was rather than being called an
/// astable.
#[test]
fn an_analog_convergence_failure_beside_a_mixed_module_is_not_called_a_loop() {
    let model = ModelFile::hdl(
        "settled_buffer",
        "`include \"disciplines.vams\"\nmodule buf1(a, y);\n  input a;\n  output y;\n  assign y = a;\nendmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* no real operating point, v^2 - 3v + 5 = 0, read by a buffer\n\
         .hdl \"{}\" module=buf1\n\
         .param vcc=3.3\n\
         b1 a 0 i={{(v(a)-2)*(v(a)-2)+1}}\nr1 a 0 1\n\
         xb a y buf1\nrload y 0 1k\n\
         .op\n.end\n",
        model.deck_path()
    ))
    .expect("parses");
    let error = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .map(drop)
        .expect_err("v^2 - 3v + 5 = 0 has no real root");
    assert!(
        matches!(
            error,
            SimulationError::ConvergenceFailed(_)
                | SimulationError::ContinuationFailed(_)
                | SimulationError::MixedConvergenceFailed { .. }
        ),
        "an analog failure keeps its convergence error: {error:?}"
    );
}

/// **A transient that starts from its operating point is refused the same
/// way**, and told to start from a state instead.
#[test]
fn the_555_timer_transient_without_uic_is_refused_at_its_start() {
    let error = Engine::new(SimulationConfig::default())
        .run_tran(&timer_555(".tran 10u 1m", None), 1e-3, 10e-6)
        .map(drop)
        .expect_err("an astable has no operating point to start from");
    let message = astable_refusal(&error, rspice_core::identity::AnalysisKind::Tran);
    assert!(
        message
            .to_lowercase()
            .contains("start this transient with uic instead, or give its start with .ic"),
        "{message}"
    );
}

/// **Cross-domain feedback, vacuity guard.** A boundary a resolved waveform
/// drives is not mistaken for a loop, however many timepoints the run accepts.
///
/// The detector counts *consecutive* accepted timepoints that moved one net, so
/// what would break it is a legitimate deck whose boundary moves at every
/// accepted timepoint for long enough. The divider run at a twenty-picosecond
/// ceiling is the opposite extreme — ten thousand accepted timepoints and
/// twenty boundary transitions — and it is here to keep a future tightening of
/// the ceiling honest about what it would cost.
#[test]
fn a_resolved_boundary_is_not_mistaken_for_a_loop() {
    let model = ModelFile::new("resolved_boundary", CLOCK_DIVIDER);
    let result = run(&divider_deck(&model, 200), 200.0e-9, 2.0e-11);
    let transitions = digital_points(&result, "qdiv");
    assert!(
        result.time.len() > 1000,
        "the run must accept far more timepoints than the flip ceiling, saw {}",
        result.time.len()
    );
    assert_eq!(
        transitions.len(),
        21,
        "and move the boundary a bounded number of times: twenty toggles and the opening value"
    );
}

/// A module with a zero-delay loop between two of its own registers.
const SAME_TICK_LOOP: &str = r#"
`include "disciplines.vams"
module same_tick_loop(p, n, clk, y);
    inout p, n;
    electrical p, n;
    input clk;
    output y;
    wire clk;
    reg y, z;
    initial y = 1'b0;
    initial z = 1'b0;
    always @(posedge clk) z = ~z;
    always @(z) y = ~y;
    always @(y) z = ~z;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// **Same-tick loops.** The kernel's own oscillation diagnostic reaches the
/// deck with the X-card that owns it.
///
/// A loop entirely inside the discrete half is the event kernel's problem and
/// the kernel already diagnoses it: `SchedulerError::Oscillation` names the
/// tick, the ceiling and the busiest driver. What the mixed route adds is the
/// only context the kernel cannot have — which instance of which model this
/// design was inside — and this pins that the two arrive together rather than
/// the kernel's message reaching the user with no deck in it.
#[test]
fn a_same_tick_zero_delay_loop_surfaces_with_the_instance_that_owns_it() {
    let model = ModelFile::new("same_tick_loop", SAME_TICK_LOOP);
    let deck = format!(
        "* a zero-delay loop between two registers of one module\n\
         vclk clk 0 pulse(0 3.3 2n 0.1n 0.1n 5n 10n)\n\
         x1 p 0 clk yout same_tick_loop\n\
         vquiet clkquiet 0 0\n\
         x0 pquiet 0 clkquiet yquiet same_tick_loop\n\
         rp p 0 1meg\n\
         ry yout 0 10k\n\
         rpquiet pquiet 0 1meg\n\
         ryquiet yquiet 0 10k\n\
         .va \"{}\" same_tick_loop\n\
         .tran 0.2n 20n\n\
         .end\n",
        model.deck_path()
    );
    let error = error_for(&deck, 20.0e-9, 0.2e-9);
    let lowered = error.to_lowercase();
    // Each process is named under the X-card that holds it, by kind and the
    // line it is written on, with the net it drives.
    let file = model.file_name().to_lowercase();
    assert!(
        lowered.contains(&format!("x1.always#3 (always, {file}:13) driving x1.y"))
            && lowered.contains(&format!("x1.always#4 (always, {file}:14) driving x1.z")),
        "the deck-level context must be the instance: {error}"
    );
    assert!(
        !lowered.contains("x0."),
        "the quiet instance sorts first but does not own the looping processes: {error}"
    );
    assert!(
        lowered.contains("event network did not settle at tick"),
        "the kernel's own diagnostic must survive the trip: {error}"
    );
    assert!(
        lowered.contains("delta cycles") && lowered.contains("busiest drivers"),
        "including the evidence it carries: {error}"
    );
    // `always @(z) y = ~y` and `always @(y) z = ~z` wake each other.
    assert!(
        lowered.contains("zero-delay loop: x1.y -> x1.z -> x1.y")
            || lowered.contains("zero-delay loop: x1.z -> x1.y -> x1.z"),
        "the loop closes through the two registers: {error}"
    );
}

/// Verilog for the zero-delay loop probe: `a` and `b` drive each other once
/// `go` rises at 10 ns, through two continuous assignments.
const ZERO_DELAY_RING: &str = "`include \"disciplines.vams\"
`timescale 1ns/1ps
module inv(a, y);
  input a;
  output y;
  assign y = ~a;
endmodule
module ring(o);
  output o;
  wire a, b;
  reg go;
  initial begin go = 1'b0; #10 go = 1'b1; end
  assign a = go ? ~b : 1'b0;
  assign b = a;
  assign o = a;
endmodule
";

/// The same ring with one tick of delay in the inverting stage. A delay on a
/// continuous assignment has no lowered form yet, so the stage is the
/// procedural equivalent with an intra-assignment delay.
const DELAYED_RING: &str = "`include \"disciplines.vams\"
`timescale 1ns/1ps
module ring(o);
  output o;
  reg a;
  wire b;
  reg go;
  initial begin go = 1'b0; #10 go = 1'b1; end
  always @(b or go) a = #1 (go ? ~b : 1'b0);
  assign b = a;
  assign o = a;
endmodule
";

fn ring_deck(model: &ModelFile) -> String {
    format!(
        "* zero-delay loop between two continuous assignments\n\
         .hdl \"{}\" module=ring\n\
         .param vcc=3.3\n\
         xr o ring\n\
         r1 o 0 1k\n\
         .tran 1n 100n\n\
         .end\n",
        model.deck_path()
    )
}

/// **The loop is named, not only its busiest member.** Every process that kept
/// firing at the tick is listed by kind with the net it drives, the loop is
/// closed through what each one waits on, and the tick is given on the
/// design's 1 ps grid and in seconds. `assign o = a` fires as often as the
/// loop's members but is downstream of it, so it is listed and is not in the
/// loop.
#[test]
fn a_zero_delay_loop_names_every_member_and_the_loop_they_close() {
    let model = ModelFile::hdl("zero_delay_ring", ZERO_DELAY_RING);
    let error = error_for(&ring_deck(&model), 100.0e-9, 1.0e-9);
    let file = model.file_name();
    for expected in [
        "event network did not settle at tick 10000 (1e-8 s): after".to_owned(),
        format!("xr.assign#1 (continuous assign, {file}:13) driving xr.a fired"),
        format!("xr.assign#2 (continuous assign, {file}:14) driving xr.b fired"),
        format!("xr.assign#3 (continuous assign, {file}:15) driving port xr.o fired"),
        format!("xr.initial#0 (initial, {file}:12) driving xr.go fired 1 time"),
        "zero-delay loop: xr.a -> xr.b -> xr.a".to_owned(),
    ] {
        assert!(error.contains(&expected), "missing `{expected}`: {error}");
    }
}

/// A design whose one output reaches the analog side through a D/A, which
/// has no event output.
const LONE_DRIVER: &str = "`timescale 1ns/1ps
module drv(p);
  output p;
  wire p;
  reg d;
  assign p = d;
  initial begin d = 1'bz; #10 d = 1'b1; end
endmodule
";

/// [`LONE_DRIVER`] on `n`, beside an XSPICE chain of its own: an A/D reading
/// a 1.8 V node into `md`, and `chain` reading `md`.
fn beside_a_design(model: &ModelFile, chain: &str) -> String {
    format!(
        "* an XSPICE chain beside a design\n\
         .hdl \"{}\" module=drv\n\
         .param vcc=1.8\n\
         xa n drv\n\
         rp n 0 2.2k\n\
         vin m 0 1.8\n\
         rl m 0 1k\n\
         aadc [m] [md] adcm\n\
         .model adcm adc_bridge(in_low=0.9 in_high=0.9)\n\
         {chain}\
         .tran 0.1n 20n\n\
         .end\n",
        model.deck_path()
    )
}

/// **An A/D held for the analog boundaries opens the settle with its first
/// output.** The coupled wave holds a design's input converters until the
/// trial records its physical roots, and the passes spent there are not the
/// code models' to bound: the chain's passes count from the A/D's first
/// output, as ngspice counts them, and the chain settles within its event
/// outputs and one more. ngspice-46, with the design through d_cosim and
/// Icarus, settles the same chain at the operating point, `md` and `q` 1 from
/// t = 0, in 2 analog/event alternations and 4 event passes.
#[test]
fn an_ad_chain_beside_a_design_settles_from_the_ads_first_output() {
    let model = ModelFile::hdl("lone_driver", LONE_DRIVER);
    let result = run(
        &beside_a_design(
            &model,
            "abuf md q buf\n.model buf d_buffer(rise_delay=1p fall_delay=1p)\n",
        ),
        20.0e-9,
        0.1e-9,
    );
    for net in ["md", "q"] {
        let points = digital_points(&result, net);
        assert_eq!(
            points.first(),
            Some(&(0.0, "One".to_owned())),
            "{net}: {points:?}"
        );
    }
}

/// The bound still refuses a loop the A/D opens: `d1 = md xor d3` through two
/// inverters has no settled state once the A/D reads 1, and the refusal
/// comes at the same bound as without the design, the four event outputs
/// and one more. ngspice-46 refuses the same loop at the operating point
/// ("Too many iteration passes in event-driven circuits").
#[test]
fn a_loop_an_ad_opens_beside_a_design_is_refused_at_its_bound() {
    let model = ModelFile::hdl("lone_driver", LONE_DRIVER);
    let error = error_for(
        &beside_a_design(
            &model,
            "ax [md d3] d1 xor\n\
             .model xor d_xor(rise_delay=1n fall_delay=1n)\n\
             a1 d1 d2 inv\n\
             a2 d2 d3 inv\n\
             .model inv d_inverter(rise_delay=1n fall_delay=1n)\n",
        ),
        20.0e-9,
        0.1e-9,
    );
    for expected in [
        "XSPICE event network did not settle at time 0e0 within 5 passes",
        "AX.out fired",
        "A1.out fired",
        "A2.out fired",
    ] {
        assert!(error.contains(expected), "missing `{expected}`: {error}");
    }
}

/// A zero-delay loop that an analog event enables: the ramp crosses 0.5 V at
/// exactly 50 ns, the `@(cross)` block sets `en`, and `y = en & ~y` can then
/// never settle.
const ANALOG_ENABLED_LOOP: &str = "`include \"disciplines.vams\"
`timescale 1ns/1ps
module zl(in, out);
  input in; electrical in; output out; electrical out;
  reg en; wire y;
  initial en = 0;
  always @(cross(V(in) - 0.5, +1)) en = 1;
  assign y = en & ~y;
  analog V(out) <+ transition(y ? 1.0 : 0.0, 0, 1n);
endmodule
";

/// **A loop an analog event enables is refused at the event's tick, whatever
/// the step.** The crossing is at 50 ns, which Verilog-AMS LRM 2.4 section
/// 7.3.6.1 puts on tick 50000 of the 1 ps grid; the step that overshoots it
/// ends somewhere else for each `.tran` step, and naming that endpoint's tick
/// sent the reader to 50.061 ns or 50.125 ns depending on the step.
#[test]
fn a_zero_delay_loop_an_analog_event_enables_is_refused_at_the_event_tick() {
    let model = ModelFile::hdl("analog_enabled_loop", ANALOG_ENABLED_LOOP);
    for (step, max_step) in [("0.1n", 0.1e-9), ("1n", 1.0e-9), ("5n", 5.0e-9)] {
        let deck = format!(
            "* zero-delay loop enabled by an analog event\n\
             .hdl \"{}\"\n\
             vin in 0 pwl(0 0 100n 1)\n\
             xz in out zl\n\
             r1 out 0 1k\n\
             .tran {step} 200n\n\
             .end\n",
            model.deck_path()
        );
        let error = error_for(&deck, 200.0e-9, max_step);
        assert!(
            error.contains("event network did not settle at tick 50000 (5e-8 s)")
                && error.contains("zero-delay loop: xz.y -> xz.y"),
            "step {step}: {error}"
        );
    }
}

/// A 1 fs design that waits 8.1 s: from 8 s on a double of seconds is wider
/// than a femtosecond, and tick 8.1e15 + 6 shares its double with + 7.
const SHARED_SECONDS: &str = "`timescale 1fs/1fs
module late(q);
  output q; reg q;
  initial begin q = 0; #(64'd8100000000000006) q = 1; end
  always @(q) $display(\"q=%b at %0t\", q, $time);
endmodule
";

/// Verilog time is a 64-bit count of the precision (IEEE 1364-2005 section
/// 17.7.1), so a 1 fs design runs past 2^53 fs, 9.007 s, on exact ticks, as
/// Icarus Verilog 13 runs it. The trial at the seconds of its one activation
/// lands on it, though those seconds floor to the later tick sharing them.
#[test]
fn a_femtosecond_design_runs_past_two_to_the_fifty_three_femtoseconds() {
    let model = ModelFile::hdl("shared_seconds", SHARED_SECONDS);
    let deck = format!(
        "* a 1 fs design past 2^53 fs\n\
         .hdl \"{}\"\n\
         .param vcc=1.0\n\
         xl q late\n\
         rq q 0 1k\n\
         .tran 10m 9.2\n\
         .end\n",
        model.deck_path()
    );
    let collector = std::sync::Arc::new(rspice_core::config::HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let result = Engine::new(config)
        .run_tran(&netlist, 9.2, 10.0e-3)
        .expect("the deck runs");
    let lines: Vec<_> = collector
        .take()
        .into_iter()
        .map(|record| record.text.trim_end().to_owned())
        .collect();
    assert_eq!(
        lines.last().map(String::as_str),
        Some("q=1 at 8100000000000006"),
        "{lines:?}"
    );
    let edge = digital_points(&result, "q")
        .into_iter()
        .find(|(_, state)| state == "One")
        .map(|(time, _)| time);
    assert_eq!(
        edge,
        Some(8.100000000000007),
        "the D/A edge lands on the tick's seconds"
    );
}

/// Femtosecond steps 8 s into a 1 fs design, where ticks 10 and 11 share one
/// double of seconds.
const FEMTOSECOND_BURST: &str = "`timescale 1fs/1fs
module burst(q);
  output q; reg q;
  initial begin
    q = 0;
    #(64'd8000000000000000) q = 1;
    #1 q = 0;
    #1 q = 1;
    #9 q = 0;
    #(64'd100000000000000) q = 1;
  end
  always @(q) $display(\"q=%b at %0t\", q, $time);
endmodule
";

/// Activations less than the solver's floor apart coalesce onto one analog
/// point, and that point stays where the step was cut for them: from 8 s on
/// the breakpoint merge tolerance spans several femtoseconds, and a landing
/// moved onto the D/A edge's completion inside it reported an interval that
/// started after the edges it had run. Icarus Verilog 13 prints the same five
/// changes at the same ticks. Its sixth line, `q=0` at time 0, is the
/// initial block racing the `always` it wakes, an order IEEE 1364-2005
/// section 11.4.2 leaves open, so it is not compared.
#[test]
fn femtosecond_steps_past_eight_seconds_keep_their_ticks() {
    let model = ModelFile::hdl("femtosecond_burst", FEMTOSECOND_BURST);
    let deck = format!(
        "* femtosecond steps 8 s in\n\
         .hdl \"{}\"\n\
         .param vcc=1.0\n\
         xb q burst\n\
         rq q 0 1k\n\
         .tran 10m 9.2\n\
         .end\n",
        model.deck_path()
    );
    let collector = std::sync::Arc::new(rspice_core::config::HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    Engine::new(config)
        .run_tran(&netlist, 9.2, 10.0e-3)
        .expect("the deck runs");
    let lines: Vec<_> = collector
        .take()
        .into_iter()
        .map(|record| record.text.trim_end().to_owned())
        .collect();
    assert_eq!(
        lines,
        [
            "q=1 at 8000000000000000",
            "q=0 at 8000000000000001",
            "q=1 at 8000000000000002",
            "q=0 at 8000000000000011",
            "q=1 at 8100000000000011",
        ]
    );
}

/// A `1ns/1ns` inverter on the event net a `d_source` changes at 10.4 ns and
/// 20.6 ns, printing each change it reads.
const FOREIGN_WAKE: &str = "`timescale 1ns/1ns
module wake(n, y);
  input n; output y;
  assign y = ~n;
  always @(n) $display(\"n=%b at %0t\", n, $time);
endmodule
";

/// The HDL lines a run printed after time zero, taken from `collector`.
fn lines_after_zero(collector: &rspice_core::config::HdlOutputCollector) -> Vec<String> {
    collector
        .take()
        .into_iter()
        .map(|record| record.text.trim_end().to_owned())
        .filter(|line| !line.ends_with(" at 0"))
        .collect()
}

/// The deck of [`FOREIGN_WAKE`], its event net driven by `driver`.
fn foreign_wake_deck(model: &ModelFile, driver: &str) -> String {
    format!(
        "* XSPICE events into a 1 ns module\n\
         .hdl \"{}\"\n\
         {driver}\n\
         xw n y wake\n\
         ada [n y] [an ay] dac1\n\
         .model dac1 dac_bridge(out_low=0 out_high=1 t_rise=1p t_fall=1p)\n\
         r1 an 0 1k\n\
         r2 ay 0 1k\n\
         .end\n",
        model.deck_path()
    )
}

/// An XSPICE event wakes the HDL where each dialect's own tool wakes it.
/// ngspice-46's `d_cosim` with Icarus Verilog 13, measured on this deck,
/// delivers the `d_source` events at 10.4 ns and 20.6 ns to the `1ns`
/// module at 10 and 20, the tick at or before each. The default dialect
/// dates them at the nearest tick, 10 and 21, the rule Verilog-AMS LRM 2.4
/// section 7.3.6.1 gives an analog event.
#[test]
fn an_xspice_event_wakes_the_hdl_at_its_dialects_tick() {
    use rspice_core::engine::SpiceDialect;
    let model = ModelFile::hdl("foreign_wake", FOREIGN_WAKE);
    let source = ModelFile::with_extension(
        "foreign_wake_source",
        "0.0 0s\n10.4e-9 1s\n20.6e-9 0s\n",
        "txt",
    );
    let deck = foreign_wake_deck(
        &model,
        &format!(
            "asrc [n] src1\n.model src1 d_source(input_file=\"{}\")",
            source.deck_path()
        ),
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    for (dialect, second) in [
        (SpiceDialect::BestAvailable, "n=0 at 21"),
        (SpiceDialect::Ngspice, "n=0 at 20"),
    ] {
        let collector = std::sync::Arc::new(rspice_core::config::HdlOutputCollector::new());
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.hdl.output = Some(collector.clone());
        Engine::new(config)
            .run_tran(&netlist, 30e-9, 0.1e-9)
            .expect("the deck runs");
        assert_eq!(
            lines_after_zero(&collector),
            ["n=1 at 10", second],
            "{dialect:?}"
        );
    }
}

/// A run resumed from a checkpoint taken between two XSPICE events dates the
/// second by its dialect's rule, as the run it was taken from does. An
/// `adc_bridge` 0.4 ns behind a step at 10 ns and another at 20.2 ns puts its
/// events near 10.4 ns and 20.6 ns.
#[test]
fn a_resumed_run_dates_an_xspice_event_by_its_dialect() {
    use rspice_core::engine::SpiceDialect;
    let model = ModelFile::hdl("foreign_wake_resume", FOREIGN_WAKE);
    let deck = foreign_wake_deck(
        &model,
        "vs s 0 pwl(0 0 10n 0 10.001n 1 20.2n 1 20.201n 0)\n\
         aad [s] [n] adc1\n\
         .model adc1 adc_bridge(in_low=0.5 in_high=0.5 rise_delay=0.4n fall_delay=0.4n)",
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    for (dialect, second) in [
        (SpiceDialect::BestAvailable, "n=0 at 21"),
        (SpiceDialect::Ngspice, "n=0 at 20"),
    ] {
        let collector = std::sync::Arc::new(rspice_core::config::HdlOutputCollector::new());
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.hdl.output = Some(collector.clone());
        let engine = Engine::new(config);
        let (_, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                30e-9,
                0.1e-9,
                TransientStartupMode::OperatingPoint,
                &[15e-9],
                &NoAbort,
            )
            .expect("the deck runs");
        assert_eq!(
            lines_after_zero(&collector),
            ["n=1 at 10", second],
            "{dialect:?}"
        );
        let saved = &scheduled[0].checkpoint;
        let restored = TransientCheckpoint::from_bytes(
            &saved
                .to_bytes(TransientCheckpointEncoding::Unpacked)
                .expect("the checkpoint encodes"),
        )
        .expect("the checkpoint decodes");
        engine
            .run_tran_resume_with_abort(&netlist, &restored, 30e-9, 0.1e-9, &NoAbort)
            .expect("the run resumes");
        assert_eq!(
            lines_after_zero(&collector),
            [second],
            "{dialect:?} resumed"
        );
    }
}

/// A `$monitor` on a module input the analog side converts.
const MONITORED_INPUT: &str = "`timescale 1ns/1ps
module mon(x);
  input x; wire x;
  initial $monitor(\"M %0.3f x=%b\", $realtime, x);
endmodule
";

/// `$monitor` prints once at the end of a time step (IEEE 1364-2005 section
/// 17.1.3), however often a mixed run settles it. Time zero is settled by the
/// `initial` blocks, while `x` is still `z`, and again by the operating
/// point, which converts it to 0: the step prints `x=0` once. Icarus Verilog
/// 13, its `x` a register stepped where this pulse crosses 0.9 V, prints:
///
/// ```text
/// M 0.000 x=0
/// M 5.500 x=1
/// M 11.500 x=0
/// M 25.500 x=1
/// M 31.500 x=0
/// M 45.500 x=1
/// ```
#[test]
fn a_monitor_prints_time_zero_once_as_icarus_prints_it() {
    let model = ModelFile::hdl("monitored_input", MONITORED_INPUT);
    let deck = format!(
        "* a monitor on a converted input\n\
         .hdl \"{}\"\n\
         .param vcc=1.8\n\
         vx x 0 pulse(0 1.8 5n 1n 1n 5n 20n)\n\
         xm x mon\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let (outcome, printed) =
        recorded(|engine, abort| engine.run_tran_with_abort(&netlist, 50e-9, 0.1e-9, abort));
    completed(outcome);
    assert_eq!(
        printed_lines(&printed),
        [
            "M 0.000 x=0",
            "M 5.500 x=1",
            "M 11.500 x=0",
            "M 25.500 x=1",
            "M 31.500 x=0",
            "M 45.500 x=1",
        ]
    );
}

/// A register stepped at 5 ns and back at 10 ns, monitored.
const MONITORED_STEP: &str = "`timescale 1ns/1ns
module step(q);
  output q; reg q;
  initial begin q = 0; #5 q = 1; #5 q = 0; end
  initial $monitor(\"q=%b at %0t\", q, $time);
endmodule
";

/// The result of a run that reached its stop time.
fn completed<T>(outcome: Result<rspice_core::SimulationOutcome<T>, SimulationError>) -> T {
    match outcome {
        Ok(rspice_core::SimulationOutcome::Completed(result)) => result,
        Ok(rspice_core::SimulationOutcome::Finished { finish, .. }) => {
            panic!("the design finished the run: {finish:?}")
        }
        Err(error) => panic!("the run failed: {error}"),
    }
}

/// The text of each record, its line end trimmed.
fn printed_lines(records: &[rspice_core::config::HdlOutputRecord]) -> Vec<String> {
    records
        .iter()
        .map(|record| record.text.trim_end().to_owned())
        .collect()
}

/// A monitor waiting at an accepted point for time to leave its tick prints
/// once across a checkpoint there: the step at 5 ns is settled at the point
/// the checkpoint is taken at, and prints when the run moves past it, so the
/// resumed run prints it. A checkpoint at the run's end is taken after that
/// end has printed it, so a run resumed from there does not print it again.
#[test]
fn a_held_monitor_prints_once_across_a_checkpoint() {
    let model = ModelFile::hdl("monitored_step", MONITORED_STEP);
    let deck = format!(
        "* a monitored step\n\
         .hdl \"{}\"\n\
         .param vcc=1.0\n\
         xs q step\n\
         rq q 0 1k\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let (stop, step) = (20e-9, 0.5e-9);
    let (outcome, printed) = recorded(|engine, abort| {
        engine.run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &[5e-9],
            abort,
        )
    });
    let (_, scheduled) = completed(outcome);
    assert_eq!(
        printed_lines(&printed),
        ["q=0 at 0", "q=1 at 5", "q=0 at 10"]
    );
    let saved = through_disk(&scheduled[0].checkpoint);
    assert_eq!(saved.time, 5e-9);
    let (outcome, resumed) = recorded(|engine, abort| {
        engine.run_tran_resume_with_abort(&netlist, &saved, stop, step, abort)
    });
    completed(outcome);
    assert_eq!(resumed, printed_after(&printed, saved.time));
    assert_eq!(printed_lines(&resumed), ["q=1 at 5", "q=0 at 10"]);

    let (outcome, ended) = recorded(|engine, abort| {
        engine.run_tran_checkpointed_with_abort(&netlist, 5e-9, step, abort)
    });
    let (_, end) = completed(outcome);
    let rspice_core::engine::TransientEnd::Checkpoint(checkpoint) = end else {
        panic!("the run ended without a checkpoint");
    };
    assert_eq!(printed_lines(&ended), ["q=0 at 0", "q=1 at 5"]);
    let saved = through_disk(&checkpoint);
    let (outcome, continued) = recorded(|engine, abort| {
        engine.run_tran_resume_with_abort(&netlist, &saved, stop, step, abort)
    });
    completed(outcome);
    assert_eq!(printed_lines(&continued), ["q=0 at 10"]);
}

/// A register that steps from 0 to 1 at 10 ns, converted by the inserted
/// D/A, whose default `trise`/`tfall` are zero: an ideal step.
const IDEAL_STEP: &str = "`timescale 1ns/1ps
module step(q);
  output q;
  reg q;
  initial begin q = 1'b0; #10 q = 1'b1; end
endmodule
";

fn step_deck(model: &ModelFile, load: &str) -> String {
    format!(
        "* an ideal D/A step\n\
         .hdl \"{}\"\n\
         xs q step\n\
         {load}\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    )
}

/// The seconds a diagnostic prints after `label`, as in `t=1e-8s`.
fn seconds_after(text: &str, label: &str) -> f64 {
    let start = text
        .find(label)
        .unwrap_or_else(|| panic!("`{label}` is missing: {text}"))
        + label.len();
    let rest = &text[start..];
    let end = rest.find('s').expect("a time ends in its unit");
    rest[..end]
        .parse()
        .unwrap_or_else(|error| panic!("`{}`: {error}: {text}", &rest[..end]))
}

/// **A Newton failure at an edge names the edge and the converter.** `bq`
/// has no solution once `q` is driven above 1 V (no current below it, 1 A
/// above it), so the first step after the ideal edge fails however small it
/// is. The failure names the edge with its values and time, the instance
/// driving it, and the converter with the parameters that made the step
/// ideal, and says what to change. The converter is the default the build
/// inserted, which the deck never wrote, so it is named as that and the
/// change is said where a deck makes it: a connect rule. The failed step
/// lies within a minimum step of the edge.
#[test]
fn a_newton_failure_at_an_ideal_dac_edge_names_the_edge_and_the_converter() {
    let model = ModelFile::hdl("ideal_step", IDEAL_STEP);
    let error = error_for(
        &step_deck(&model, "bq q 0 i = v(q) > 1 ? 1 : 0"),
        20.0e-9,
        1.0e-9,
    );
    // Node and instance names print canonically, in upper case.
    let lowered = error.to_lowercase();
    let file = model.file_name().to_lowercase();
    for expected in [
        format!("on net `q` 0s -> 1s at t=1e-8s driven by xs.initial#0 (initial, {file}:5)"),
        "into the default d2a converter inserted for xs.q, __rspice_auto_dac_".to_owned(),
        "(d2a: trise=0, tfall=0, tdelay=0, rlo=20, rhi=20)".to_owned(),
        "the converter's step is ideal, which no solver timestep can resolve: give it a nonzero \
         trise and tfall with a connect rule, `connect d2a #(.trise(...), .tfall(...));`"
            .to_owned(),
    ] {
        assert!(lowered.contains(&expected), "missing `{expected}`: {error}");
    }
    let edge = seconds_after(&error, "1s at t=");
    let failed = seconds_after(&error, "the failed step to t=");
    assert!(
        failed > edge && failed - edge < 1.0e-18,
        "failed at {failed:e}, edge at {edge:e}: {error}"
    );
}

/// A `.va` module whose analog block reads its own `reg`: a D/A inside the
/// module, with no converter, stepping 0 V to 3.3 V behind 20 ohm at 10 ns.
const INTERNAL_STEP: &str = "`include \"disciplines.vams\"
`timescale 1ns/1ps
module dstep(out);
  inout out;
  electrical out;
  reg q;
  initial begin q = 1'b0; #10 q = 1'b1; end
  analog I(out) <+ (V(out) - (q ? 3.3 : 0.0)) / 20.0;
endmodule
";

fn internal_step_deck(model: &ModelFile, load: &str) -> String {
    format!(
        "* an ideal step through a module's own D/A\n\
         x1 out dstep\n\
         {load}\n\
         .va \"{}\" dstep\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    )
}

/// **A Newton failure at a module's own D/A edge names the edge.** The analog
/// block reads `q` at its left limit, so the solution leaving 10 ns is the
/// first to see 3.3 V behind 20 ohm. Into `bq` (no current below 1 V, 1 A
/// above it) that has no solution, so the first step after the edge fails
/// however small it is. A diode would not do: `.options itl4=2` is raised to
/// the 100 iterations ngspice's Newton never goes below (`niiter.c`), and a
/// diode reaches its operating point well inside them. The failure names `q`
/// with its values on either side of the edge, the edge time, the process
/// writing it and the analog block reading it, as a failure after an inserted
/// converter's edge does. The minimum step is the 1e-20 s floor a Verilog-A
/// model sets, and the retry ladder cuts the step leaving the edge by eight
/// until the next cut would pass it, so the failed step, 1 ps / 8^8, lies
/// after the edge by more than one minimum step and no more than eight.
#[test]
fn a_newton_failure_at_a_modules_own_dac_edge_names_the_edge() {
    let model = ModelFile::new("internal_step", INTERNAL_STEP);
    let error = error_for(
        &internal_step_deck(&model, "bq out 0 i = v(out) > 1 ? 1 : 0"),
        20.0e-9,
        1.0e-9,
    );
    let lowered = error.to_lowercase();
    let file = model.file_name().to_lowercase();
    for expected in [
        format!("on net `x1.q` 0 -> 1 at t=1e-8s driven by x1.initial#0 (initial, {file}:7)"),
        "into the analog block of x1, which reads it".to_owned(),
    ] {
        assert!(lowered.contains(&expected), "missing `{expected}`: {error}");
    }
    let edge = seconds_after(&error, "1 at t=");
    let failed = seconds_after(&error, "the failed step to t=");
    let minimum = 1.0e-20;
    assert_eq!(edge, 10.0e-9, "{error}");
    assert!(
        failed - edge > minimum && failed - edge <= 8.0 * minimum,
        "failed at {failed:e}, edge at {edge:e}: {error}"
    );
}

/// The control: the same internal step into a resistor runs, to the
/// Thevenin level, 3.3 V behind 20 ohm into 1 kohm.
#[test]
fn the_same_internal_step_into_a_solvable_load_runs() {
    let model = ModelFile::new("internal_step_control", INTERNAL_STEP);
    let result = run(&internal_step_deck(&model, "rl out 0 1k"), 20.0e-9, 1.0e-9);
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out is published");
    let last = *result.voltages[out].last().expect("the run has points");
    assert!(
        (last - 3.3 * 1000.0 / 1020.0).abs() < 1.0e-9,
        "out ends at {last}"
    );
}

/// The control: the same ideal edge into a load that has a solution runs, to
/// the Thevenin level the converter sets, 3.3 V behind 20 ohm into 1 kohm.
#[test]
fn the_same_ideal_edge_into_a_solvable_load_runs() {
    let model = ModelFile::hdl("ideal_step_control", IDEAL_STEP);
    let result = run(&step_deck(&model, "rl q 0 1k"), 20.0e-9, 1.0e-9);
    let q = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("q"))
        .expect("q is published");
    let last = *result.voltages[q].last().expect("the run has points");
    assert!(
        (last - 3.3 * 1000.0 / 1020.0).abs() < 1.0e-9,
        "q ends at {last}"
    );
}

/// The control: one tick of delay in the loop makes it a ring oscillator,
/// which runs, toggling `o` every nanosecond once `go` rises.
#[test]
fn the_same_loop_with_a_delay_runs() {
    let model = ModelFile::hdl("delayed_ring", DELAYED_RING);
    let result = run(&ring_deck(&model), 100.0e-9, 1.0e-9);
    let o = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("o"))
        .expect("o is published");
    let high = result.voltages[o].iter().filter(|v| **v > 1.65).count();
    let low = result.voltages[o].iter().filter(|v| **v < 1.65).count();
    assert!(
        high > 0 && low > 0,
        "o must toggle: {:?}",
        result.voltages[o]
    );
}

/// A counter of a sine clock's rising edges, read through the default A/D,
/// that toggles `lsb` onto the default D/A at each, and an analog `cross()`
/// on the clock's own node and the A/D's threshold.
const COUNTER_BESIDE_A_CROSS: &str = "`include \"disciplines.vams\"
`timescale 1ns/1ps
module counter(clk, lsb, nd);
  input clk; wire clk;
  output lsb; reg lsb;
  output nd; electrical nd;
  integer cnt;
  initial begin cnt = 0; lsb = 0; end
  always @(posedge clk) begin cnt = cnt + 1; lsb = ~lsb; end
  analog V(nd) <+ cnt;
endmodule
module clock_cross(x, na);
  input x; electrical x; output na; electrical na; integer ca;
  analog begin
    @(initial_step) ca = 0;
    @(cross(V(x) - 0.9, +1)) ca = ca + 1;
    V(na) <+ ca;
  end
endmodule
";

/// **A converter the deck never placed decides only past its threshold.**
/// `x` rises through the default A/D's 0.9 V every 100 ns from time zero, so
/// the counter sees 101 rising edges by 10.02 us and `lsb`'s ideal default
/// D/A drives a resistor, a diode and a capacitor. The analog `cross()` on
/// `x` refines its root down to the point where `V(x)` reads 0.9 V exactly,
/// 5.7999999999999995 us, and the cross has not fired there. The A/D used to
/// decide the rise on that point, so `lsb`'s ideal edge drove the diode from
/// there, the cross's own landing 1e-19 s later failed Newton, and the run
/// was refused, asking for "a nonzero trise and tfall" on a converter the
/// deck never wrote. On its threshold the input has not crossed it, so the
/// A/D now decides where the cross does, and the run counts every edge once.
#[test]
fn a_counter_beside_an_analog_cross_on_its_clock_counts_every_edge_once() {
    let model = ModelFile::hdl("counter_beside_a_cross", COUNTER_BESIDE_A_CROSS);
    let deck = format!(
        "* default converters only, an analog cross on the clock's node\n\
         .hdl \"{}\"\n\
         .param vcc=1.8\n\
         vs s 0 sin(0.9 1.2 10meg)\n\
         rs s x 10\n\
         xr x lsb nd counter\n\
         xa x na clock_cross\n\
         r9 lsb m 1k\n\
         d1 m 0 dmod\n\
         c1 m 0 10p\n\
         r1 m 0 50\n\
         .model dmod d(is=1e-15 n=1 rs=0.1 cjo=5p tt=2n)\n\
         .tran 1n 10.02u\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 10.02e-6, 1.0e-9);
    let last = |node: &str| {
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("{node} is published"));
        *result.voltages[index].last().expect("the run has points")
    };
    assert_eq!(
        last("nd"),
        101.0,
        "the counter counts each rising edge once"
    );
    assert_eq!(
        last("na"),
        100.0,
        "the cross counts each rise after time zero"
    );
    let rises: Vec<f64> = digital_points(&result, "x")
        .into_iter()
        .filter(|(_, state)| state == "One")
        .map(|(time, _)| time)
        .collect();
    assert_eq!(rises.len(), 101, "one rise per 100 ns: {rises:?}");
    for (index, rise) in rises.iter().enumerate() {
        let root = index as f64 * 100.0e-9;
        assert!((rise - root).abs() < 1.0e-18, "rise {index} at {rise:e}");
    }
    let toggles: Vec<f64> = digital_points(&result, "lsb")
        .into_iter()
        .map(|(time, _)| time)
        .collect();
    assert_eq!(toggles, rises, "lsb toggles once at each rise");
}

//=============================================================================
// Tick quantization
//=============================================================================

/// A module that reacts to a boundary change after a declared delay, so the
/// tick the change was published into is readable through `next_event_time`.
const DELAYED_REACTION: &str = r#"
`include "disciplines.vams"
module delayed_reaction(p, n, c, y);
    inout p, n;
    electrical p, n;
    input c;
    output y;
    wire c;
    reg y;
    initial y = 1'b0;
    always @(c) #3 y = ~y;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// The delay the module's process waits, in ticks.
const REACTION_DELAY_TICKS: u64 = 3;

/// The A/D threshold the probe host bridges at. Half of a 3.3 V supply, which
/// is what `add_planned_xspice_auto_bridge` gives a boundary net.
const PROBE_THRESHOLD: f64 = 1.65;

/// Circuit nodes for the probe host: `1` is the module's `p` terminal, `2` the
/// A/D sense node, `3` the D/A output node.
fn probe_host() -> MixedSignalHost {
    let mut host = MixedSignalHost::compile(
        DELAYED_REACTION,
        None,
        "xprobe",
        &[1, 0],
        SchedulerLimits::default(),
    )
    .expect("the probe module compiles and starts");
    host.add_adc_bridge("c", 0, (2, 0), PROBE_THRESHOLD, PROBE_THRESHOLD)
        .expect("the A/D bridge is declarable");
    host.add_dac_bridge("y", 0, (3, 0), 0.0, 3.3, 20.0)
        .expect("the D/A bridge is declarable");
    host
}

/// A solution vector putting the A/D sense node either side of the threshold.
fn probe_voltages(high: bool) -> Vec<f64> {
    vec![0.0, if high { 3.3 } else { 0.0 }, 0.0]
}

/// Drive one host the way the transient stepper drives it.
///
/// Two things the stepper does that a naive loop does not, and both are
/// required rather than tidy:
///
/// * it lands on every scheduled activation. `begin_trial` refuses a timepoint
///   past a pending event — that is `MixedSignalError::MissedDigitalBreakpoint`,
///   D5 clause 2 enforced from the module's side — so a driver that jumps over
///   one is refused, exactly as the engine would be if its breakpoint list ever
///   lost an entry.
/// * it hands each trial the interval it actually advanced. The interpolated
///   crossing is computed inside `[time - dt, time]`, so a `dt` larger than the
///   time is an interval starting before the run did.
struct ProbeDriver {
    host: MixedSignalHost,
    /// Last accepted analog time, or negative infinity before the first.
    accepted: f64,
    /// Time the open trial was begun at. The host publishes no reader for it.
    open: f64,
}

impl ProbeDriver {
    /// A started host with its boundary settled at time zero.
    fn new() -> Self {
        let mut driver = Self {
            host: probe_host(),
            accepted: f64::NEG_INFINITY,
            open: 0.0,
        };
        driver.begin_and_settle(0.0, &probe_voltages(false));
        driver.accept();
        driver
    }

    /// Open a trial at `time` and settle its boundary, leaving it open.
    fn begin_and_settle(&mut self, time: f64, voltages: &[f64]) {
        let first = !self.accepted.is_finite();
        let dt = if first { 0.0 } else { time - self.accepted };
        self.open = time;
        self.host
            .begin_trial(time, dt, IntegrationCoefficients::inactive(), first, false)
            .unwrap_or_else(|error| panic!("a trial at {time:e} s begins: {error}"));
        while self
            .host
            .settle_analog_bridges(voltages)
            .unwrap_or_else(|error| panic!("the bridges settle at {time:e} s: {error}"))
        {}
    }

    fn accept(&mut self) {
        let time = self.open;
        self.host
            .accept_trial()
            .unwrap_or_else(|error| panic!("a quiet trial at {time:e} s commits: {error}"));
        self.accepted = time;
    }

    fn step_to(&mut self, time: f64, voltages: &[f64]) {
        self.begin_and_settle(time, voltages);
        self.accept();
    }

    /// Land on every scheduled activation strictly before `time`.
    fn land_on_activations_before(&mut self, time: f64, voltages: &[f64]) {
        while let Some(next) = self
            .host
            .next_event_time()
            .expect("the schedule is readable")
        {
            if next >= time || next <= self.accepted {
                break;
            }
            self.step_to(next, voltages);
        }
    }

    /// The next scheduled activation, which must exist.
    fn next_event(&self) -> f64 {
        self.host
            .next_event_time()
            .expect("the schedule is readable")
            .expect("a change on the boundary schedules the module's reaction")
    }

    /// The tick the change the last trial made was published into, recovered
    /// from the schedule: the module's process waits [`REACTION_DELAY_TICKS`]
    /// after the change, so its next activation is that many ticks later.
    ///
    /// Recovered in ticks and subtracted there rather than in seconds, because
    /// `10 ns - 3 ns` is not `7 ns` in binary floating point and the whole
    /// subject here is what the last ulp does. The seconds-to-tick direction is
    /// exactly invertible over an activation's own time, which is what makes
    /// this recovery exact rather than approximate.
    fn published_ticks(&self) -> u64 {
        floor_ticks(self.next_event())
            .checked_sub(REACTION_DELAY_TICKS)
            .expect("an activation is at least the reaction delay past its cause")
    }

    /// The same instant in seconds.
    fn published_instant(&self) -> f64 {
        tick_to_seconds(self.published_ticks())
    }
}

/// The tick grid the mixed route runs on is one nanosecond.
///
/// Every bound below is stated against this number, so it is checked rather
/// than assumed — and checked through a module actually running, not only
/// through the resolution type.
#[test]
fn the_tick_grid_is_one_nanosecond() {
    assert_eq!(
        tick_seconds().to_bits(),
        1.0e-9f64.to_bits(),
        "the mixed route's declared precision is one nanosecond"
    );

    let mut driver = ProbeDriver::new();
    driver.land_on_activations_before(7.5e-9, &probe_voltages(false));
    // A crossing published inside tick 7 wakes the process 3 ticks later, at
    // 10 ns exactly. If the grid were anything but a nanosecond this is the
    // assertion that would say so.
    driver.step_to(7.5e-9, &probe_voltages(true));
    let woken = driver.next_event();
    assert_eq!(
        woken.to_bits(),
        tick_to_seconds(7 + REACTION_DELAY_TICKS).to_bits(),
        "a crossing at 7.5 ns must wake a 3-tick delay at 10 ns, got {woken:e}"
    );
}

/// **Bound 1.** A digital edge caused at accepted analog time `t` is published
/// into `[t - 1 tick, t]`, never after `t`.
///
/// The mapping is `seconds_to_floor_ticks`, whose answer is defined as the
/// largest tick `k` with `k * Δ <= t`. Two facts follow directly from that
/// definition and are what this asserts:
///
/// * `k * Δ <= t` — the digital world is never run past an instant the
///   integrator has accepted, which is the property flooring was chosen for;
/// * `(k + 1) * Δ > t`, so `t - k * Δ < Δ` — the error is under one tick.
///
/// The publication instant is read back through the schedule: the module waits
/// `REACTION_DELAY_TICKS` after the change, so its next event time is
/// `(k + 3) * Δ` and `k * Δ` is that minus three ticks. Nothing in the test
/// computes `k` from the implementation — it is derived from `t` here, and the
/// two have to agree.
///
/// The times are deliberately off-grid, spaced by an increment whose fractional
/// nanosecond part does not repeat, so the bound is exercised at many different
/// distances into a tick rather than at one.
#[test]
fn a_published_edge_lands_within_one_tick_at_or_before_the_time_that_caused_it() {
    const MEASUREMENTS: usize = 200;
    /// Off-grid, and irrational enough in nanoseconds that the fractional part
    /// walks the whole tick rather than cycling through a few values.
    const SPACING: f64 = 7.271_828_182_845_9e-9;
    const START: f64 = 0.318_309_886e-9;

    let delta = tick_seconds();
    let mut driver = ProbeDriver::new();

    let mut worst = 0.0f64;
    let mut total = 0.0f64;
    let mut deep = 0usize;
    for index in 0..MEASUREMENTS {
        let time = START + SPACING * index as f64;
        // Alternate the sense node, so every trial publishes a change, and land
        // on the reaction the previous one scheduled before stepping past it.
        let level = probe_voltages(index % 2 == 0);
        driver.land_on_activations_before(time, &probe_voltages(index % 2 == 1));
        driver.step_to(time, &level);
        let published = driver.published_instant();

        assert_eq!(
            published.to_bits(),
            tick_to_seconds(floor_ticks(time)).to_bits(),
            "edge {index}: the publication tick must be the floor of {time:e} s"
        );
        let error = time - published;
        assert!(
            error >= 0.0,
            "edge {index}: a publication at {published:e} s is after the accepted time \
             {time:e} s, which runs the digital world past the integrator"
        );
        assert!(
            error < delta,
            "edge {index}: the quantization error {error:e} s is a whole tick or more, so \
             the mapping is not a floor onto a {delta:e} s grid"
        );
        worst = worst.max(error);
        total += error;
        if error > 0.5 * delta {
            deep += 1;
        }
    }

    // Vacuity: the grid has to be doing something, or a bound on its error is
    // a bound on nothing.
    assert!(
        deep >= MEASUREMENTS / 4,
        "at least a quarter of the edges must land more than half a tick into one, or the \
         times chosen are not exercising the grid: {deep} of {MEASUREMENTS}"
    );
    assert!(
        worst > 0.9 * delta,
        "the worst error must approach a full tick, saw {worst:e} s against {delta:e} s"
    );
    // And the sum is what an accumulating mapping would have produced by the
    // end. Stating it here is what makes the per-edge bound above a
    // no-drift claim rather than a per-edge one.
    assert!(
        total > 50.0 * delta,
        "the errors must sum to many ticks, or 'they do not accumulate' says nothing: \
         {total:e} s"
    );
}

/// **Bound 2.** The error does not accumulate: the last edge of a long run is
/// bounded by one tick, not by the number of edges before it.
///
/// This is a property of the mapping's *form*. `seconds_to_floor_ticks` reads
/// only the seconds it is converting; it holds no residue, no previous tick and
/// no phase. So each conversion's error is independent, and the bound on the
/// `N`th is the bound on the first.
///
/// Asserted as a comparison rather than as a repeat of bound 1: the errors of
/// the first ten edges and of the last ten are drawn from the same interval,
/// and the run between them is long enough that a mapping carrying even a
/// single ulp of residue per edge would separate them.
#[test]
fn a_long_chain_of_crossings_accumulates_no_quantization_drift() {
    const MEASUREMENTS: usize = 400;
    const SPACING: f64 = 5.772_156_649e-9;

    let delta = tick_seconds();
    let mut driver = ProbeDriver::new();

    let mut errors = Vec::with_capacity(MEASUREMENTS);
    for index in 0..MEASUREMENTS {
        let time = 0.577e-9 + SPACING * index as f64;
        let level = probe_voltages(index % 2 == 0);
        driver.land_on_activations_before(time, &probe_voltages(index % 2 == 1));
        driver.step_to(time, &level);
        errors.push(time - driver.published_instant());
    }

    let last = errors.last().copied().expect("the run produced edges");
    assert!(
        (0.0..delta).contains(&last),
        "the {MEASUREMENTS}th edge's error {last:e} s must still be under one tick \
         ({delta:e} s), not {MEASUREMENTS} of them"
    );
    let worst_early = errors[..10].iter().copied().fold(0.0, f64::max);
    let worst_late = errors[MEASUREMENTS - 10..]
        .iter()
        .copied()
        .fold(0.0, f64::max);
    assert!(
        worst_late < delta && worst_early < delta,
        "both ends of the run must be inside one tick: {worst_early:e} then {worst_late:e}"
    );
    // The simulated span is what makes the claim worth making: an accumulating
    // mapping would be out by two microseconds here, which is a third of the
    // run.
    let span = 0.577e-9 + SPACING * (MEASUREMENTS - 1) as f64;
    assert!(
        span > 2.0e-6,
        "the run must span microseconds for a per-edge residue to have shown, saw {span:e} s"
    );
}

/// **Bound 3.** The other direction has no error: an event's tick seconds
/// become an accepted analog timepoint bit-exactly, at every event of a long
/// run that the analog side can see.
///
/// This is D5 clause 2 — `tests/xspice/sync_contract.rs` pins it on one awkward event
/// time, through the XSPICE path — exercised here over a hundred consecutive
/// events of a mixed module instead. The chain is `next_hdl_activation` →
/// `collect_transient_runtime_breakpoints` → `BreakpointManager::limit_step` →
/// `snap_to_breakpoint`, and the last of those is what makes `t + dt` land on
/// the stored breakpoint's own `f64` rather than a neighbour of it.
///
/// The module toggles an internal clock every five ticks and its output on
/// each rising edge, so the output's events are `5 ns, 15 ns, 25 ns …` — and
/// every one of those has to appear in the accepted grid with the bits
/// `ticks_to_seconds` produced, not merely within tolerance of them. The
/// falling clock edges between them change nothing the converter reads, so
/// they run inside the steps that contain them and none is a timepoint.
#[test]
fn every_activation_the_analog_side_sees_becomes_a_bit_exact_accepted_timepoint() {
    const TSTOP_NS: u32 = 1000;
    const ACTIVATION_TICKS: u64 = 5;

    let model = ModelFile::new("breakpoint_chain", CLOCK_DIVIDER);
    let result = run(
        &divider_deck(&model, TSTOP_NS),
        tick_to_seconds(u64::from(TSTOP_NS)),
        1.0e-9,
    );
    pin_fixture("hardening_clock_divider", &result);

    let events = u64::from(TSTOP_NS) / ACTIVATION_TICKS;
    assert!(
        events >= 200,
        "the run must cover many events for this to be a chain, saw {events}"
    );
    let accepted = |seconds: f64| {
        result
            .time
            .iter()
            .any(|time| time.to_bits() == seconds.to_bits())
    };
    // Odd multiples of five ticks are rising clock edges, where QDIV moves.
    // The last falling edge is the stop, which is a point of its own.
    let (rising, falling): (Vec<u64>, Vec<u64>) = (1..events).partition(|index| index % 2 == 1);
    let missing: Vec<f64> = rising
        .iter()
        .map(|index| tick_to_seconds(index * ACTIVATION_TICKS))
        .filter(|seconds| !accepted(*seconds))
        .collect();
    assert!(
        missing.is_empty(),
        "{} of {} QDIV edges were not accepted timepoints with their own bits; first few: {:?}",
        missing.len(),
        rising.len(),
        &missing[..missing.len().min(5)]
    );
    let landed: Vec<f64> = falling
        .iter()
        .map(|index| tick_to_seconds(index * ACTIVATION_TICKS))
        .filter(|seconds| accepted(*seconds))
        .collect();
    assert!(
        landed.is_empty(),
        "{} of {} falling clock edges, which change nothing the analog side reads, were \
         landed on; first few: {:?}",
        landed.len(),
        falling.len(),
        &landed[..landed.len().min(5)]
    );
}

//=============================================================================
// 4 — a digital schedule finer than the analog resolution lands, never refuses
//=============================================================================

/// A free-running clock declared in picoseconds on a femtosecond precision.
///
/// `always #1` is one *module* time unit, so this toggles every picosecond —
/// three orders of magnitude below the nanosecond cadence the rest of this
/// suite runs at, and far below any step the analog controller would pick on
/// its own. The analog half is a resistor written as a contribution so the
/// module is a mixed one; the interesting half is entirely discrete.
const PICOSECOND_CLOCK: &str = r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module picosecond_clock(p, n, clk);
    inout p, n;
    electrical p, n;
    output clk;
    reg clk;
    initial clk = 1'b0;
    always #1 clk = ~clk;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// A module whose digital half chains a one-femtosecond delay onto an
/// activation the *analog* side produced.
///
/// The `posedge` comes from an A/D conversion of a deck node, so the first
/// activation lands wherever the analog crossing lands; the `#0.001` — one
/// thousandth of the declared picosecond unit, one tick of the declared
/// femtosecond precision — then asks for a second activation an interval later
/// that no analog step is allowed to resolve.
///
/// `tick_kept` is what separates the two halves of the claim. The analog point
/// the follow-up is *recorded* at moves — it has to, there is no analog time a
/// femtosecond after the crossing — but the time the module *sees* must not:
/// `$abstime` inside the resumed branch has to still be the activation's own
/// tick, a femtosecond after the one that woke it, not the ten-femtosecond
/// landing the stepper reached. Two ticks is the window, because an A/D
/// crossing's seconds are the interpolated crossing rather than its floored
/// tick; the landing is ten ticks away and cannot pass it.
const FEMTOSECOND_FOLLOW: &str = r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module femtosecond_follow(p, n, sense, q, qd, tick_kept);
    inout p, n;
    electrical p, n;
    input sense;
    output q, qd, tick_kept;
    wire sense;
    reg q, qd, tick_kept;
    real woke, held;
    initial begin q = 1'b0; qd = 1'b0; tick_kept = 1'b0; woke = 0.0; held = 0.0; end
    always @(posedge sense) begin
        woke = $abstime;
        q = ~q;
        #0.001 held = $abstime;
        qd = ~qd;
        tick_kept = ((held - woke) > 0.0) && ((held - woke) < 2.0e-15);
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

fn picosecond_clock_deck(model: &ModelFile, tstop_ns: u32) -> String {
    format!(
        "* a picosecond digital clock driving an analog RC across a d2a boundary\n\
         x1 p 0 clk picosecond_clock\n\
         rp p 0 1meg\n\
         r1 clk out 1k\n\
         c1 out 0 10p\n\
         .va \"{}\" picosecond_clock\n\
         .tran 1n {tstop_ns}n\n\
         .end\n",
        model.deck_path()
    )
}

fn femtosecond_follow_deck(model: &ModelFile) -> String {
    format!(
        "* a femtosecond follow-up chained onto an A/D crossing\n\
         vsense sense 0 pulse(0 3.3 100u 1u 1u 100u 200u)\n\
         x1 p 0 sense q qd kept femtosecond_follow\n\
         rp p 0 1meg\n\
         rq q 0 10k\n\
         rqd qd 0 10k\n\
         rkept kept 0 10k\n\
         .va \"{}\" femtosecond_follow\n\
         .tran 10u 400u\n\
         .end\n",
        model.deck_path()
    )
}

/// **Property 4, case a.** A picosecond clock is simulated, not refused, and
/// every edge of it is delivered.
///
/// Every one of these activations is a mandatory analog time: the breakpoint
/// manager holds it and the stepper must advance to it. What it must *not* do
/// is decide that a schedule finer than its own preferred cadence is an error.
/// The analog controller would happily take nanosecond steps here — the
/// requested maximum is a nanosecond — and the whole run is spent landing on
/// picosecond activations instead, which is the correct answer and the
/// expensive one.
///
/// This one does not reach the landing contract: a nanosecond maximum step
/// puts the solver hard minimum at `1e-11 * 1e-9 = 1e-20`, eight decades below
/// a picosecond, so nothing here is unresolvable. It is the other half of the
/// property — that a schedule this fine is *carried*, at full count — which is
/// why the assertion is the edge count rather than the absence of an error.
/// Ten nanoseconds is the horizon because each edge is an accepted analog
/// point: the count is exact, and the run is ten thousand of them.
#[test]
fn a_picosecond_clock_runs_to_tstop_instead_of_ending_the_run() {
    const TSTOP_NS: u32 = 10;
    const HALF_PERIOD: f64 = 1.0e-12;

    let tstop = f64::from(TSTOP_NS) * 1.0e-9;
    let model = ModelFile::new("picosecond_clock", PICOSECOND_CLOCK);
    let result = run(&picosecond_clock_deck(&model, TSTOP_NS), tstop, 1.0e-9);

    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= tstop - HALF_PERIOD,
        "the run must reach tstop {tstop:e}s, it stopped at {last:e}s"
    );
    let points = digital_points(&result, "clk");
    // One edge per half period, plus or minus whether the edge exactly at
    // tstop is inside the run and whether the initial level is recorded.
    let edges = (tstop / HALF_PERIOD).round() as usize;
    assert!(
        points.len().abs_diff(edges) <= 1,
        "a {HALF_PERIOD:e}s half period over {TSTOP_NS} ns is {edges} edges, saw {}",
        points.len()
    );
    for pair in points.windows(2).take(64) {
        let gap = pair[1].0 - pair[0].0;
        assert!(
            (gap - HALF_PERIOD).abs() <= 1.0e-15,
            "consecutive activations must be one picosecond apart, saw {gap:e}s between \
             {:e}s and {:e}s",
            pair[0].0,
            pair[1].0
        );
    }
}

/// **Property 4, case b.** A follow-up activation closer than the solver's
/// hard minimum lands on the nearest analog instant it can, and the run
/// continues.
///
/// The run is 400 µs under a maximum step as long, which puts ngspice's
/// `delmin` — and with it the solver hard minimum — at four femtoseconds, and
/// the breakpoint tolerance at forty. The module's `#0.001` is *one* femtosecond after an
/// activation the analog side just landed on, so it is below both. The digital
/// scheduler keeps that exact tick; the analog side owes it only a timepoint at
/// or after it, so the two activations coalesce onto neighbouring analog points
/// rather than ending the run.
///
/// Both halves are asserted, because the analog half alone is not the claim.
/// The recorded times come from the accepted analog point, so a follow-up
/// landed four femtoseconds late looks the same there as one landed on time;
/// `tick_kept` is the module's own reading of `$abstime` inside the resumed
/// branch, and it is what says the digital tick survived the landing.
#[test]
fn a_femtosecond_follow_up_activation_lands_instead_of_ending_the_run() {
    const TSTOP: f64 = 400.0e-6;
    const MAX_STEP: f64 = TSTOP;

    let model = ModelFile::new("femtosecond_follow", FEMTOSECOND_FOLLOW);
    let result = run(&femtosecond_follow_deck(&model), TSTOP, MAX_STEP);

    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= TSTOP - 1.0e-12,
        "the run must reach tstop {TSTOP:e}s, it stopped at {last:e}s"
    );
    let q = digital_points(&result, "q");
    let qd = digital_points(&result, "qd");
    assert!(
        q.len() >= 2,
        "the two rising edges of the stimulus must each activate the module, saw {q:?}"
    );
    assert_eq!(
        qd.len(),
        q.len(),
        "every activation owes exactly one follow-up: {q:?} against {qd:?}"
    );
    for (index, (&(q_time, _), &(qd_time, _))) in q.iter().zip(&qd).enumerate() {
        assert!(
            qd_time >= q_time,
            "follow-up {index} must not precede the activation it is chained to: \
             {qd_time:e}s before {q_time:e}s"
        );
        assert!(
            qd_time - q_time <= 1.0e-12,
            "follow-up {index} is one femtosecond of digital time after its activation and \
             must coalesce onto a neighbouring analog point, saw {:e}s later",
            qd_time - q_time
        );
    }

    // The module's own clock reading. Two points and no more: low from the
    // `initial` block, high at the first follow-up, and never falling back —
    // a third point would mean the second activation read a different time
    // from the first.
    let kept = digital_points(&result, "kept");
    assert_eq!(
        kept.len(),
        2,
        "every resumed branch must read its own tick, not the analog landing: {kept:?}"
    );
    assert_ne!(
        kept[1].1, kept[0].1,
        "the tick check must go high, and it stayed at {:?}",
        kept[0].1
    );
    let first_follow_up = qd.get(1).expect("a follow-up was recorded").0;
    assert_eq!(
        kept[1].0, first_follow_up,
        "the tick check is assigned in the branch it measures, so it lands on that \
         branch's analog point"
    );
}

/// A module whose digital half chains a fifty-femtosecond delay onto an
/// activation of its own, rather than onto an analog crossing, for `cycles`
/// nanosecond cycles and then falls quiet.
///
/// `timescale 1ps/1fs` makes `#1000` a nanosecond and `#0.05` fifty
/// femtoseconds. The nanosecond activation is one the stepper lands on
/// exactly; the follow-up is scheduled *by that landing*, and it is the one
/// the breakpoint manager's merge tolerance used to swallow.
///
/// `spin` is internal on purpose. A D/A bridge that changes level at an
/// accepted point makes that point a `$discontinuity`, and a discontinuity
/// restarts through `mark_external_breakpoint_solved`, which leaves the
/// runtime schedule alone. The window this case is about belongs to the
/// ordinary restart — so the nanosecond activation here moves no boundary, and
/// only the follow-up does. It reads `V(p, n)` instead, which is what makes it
/// a point the stepper lands on: an activation that neither reads the analog
/// solution nor moves a boundary runs inside the step that contains it.
fn merge_window_follow(cycles: usize) -> String {
    format!(
        r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module merge_window_follow(p, n, qd);
    inout p, n;
    electrical p, n;
    output qd;
    reg spin, qd;
    initial begin spin = 1'b0; qd = 1'b0; end
    initial repeat ({cycles}) begin
        #1000 spin = (V(p, n) > 1.0) ? spin : ~spin;
        #0.05 qd = ~qd;
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#
    )
}

fn merge_window_deck(model: &ModelFile, tstop: f64) -> String {
    format!(
        "* a fifty-femtosecond follow-up chained onto a nanosecond activation\n\
         x1 p 0 qd merge_window_follow\n\
         rp p 0 1meg\n\
         rqd qd 0 10k\n\
         .va \"{}\" merge_window_follow\n\
         .tran 1n {tstop:e}\n\
         .end\n",
        model.deck_path()
    )
}

/// **Property 4, case c.** An activation inside the breakpoint manager's merge
/// tolerance — but above the solver's hard minimum — is delivered.
///
/// This is the window between the two contracts either side of it, and it used
/// to be the one place a *correct* deck was refused. ngspice's `delmin` is
/// `1e-11 * tmax` and its breakpoint tolerance ten times that, `tmax` no
/// longer than `tstop`, so a millisecond run under a millisecond maximum step
/// puts the floor at ten femtoseconds and the tolerance at a hundred. Fifty
/// femtoseconds is therefore an interval the stepper can take — case (b)'s
/// landing contract does not apply, the activation is genuinely reachable —
/// and yet the manager treats it as coincident with the point just solved.
///
/// What that cost: the activation was registered as a runtime breakpoint by
/// the accepted point that scheduled it, and deleted by the same accepted
/// point's `mark_breakpoint_solved`, which discards every runtime breakpoint
/// within the merge tolerance. The next attempt had nothing to land on, stepped
/// over the tick, and the module refused the run —
/// `MixedSignalError::MissedDigitalBreakpoint`, reporting an activation the
/// engine itself had dropped. Under a default `tmax` the window is
/// `(2e-13, 2e-12) * tstop`: a picosecond follow-up in a millisecond transient
/// is inside it.
///
/// The fix is a delivery-path one — a mixed module's next activation is folded
/// into the stepper's own landing targets, where no merge tolerance can reach
/// it — so this asserts the delivery rather than the absence of one error: the
/// run reaches `tstop`, and every nanosecond activation has its follow-up. The
/// module runs for the first twenty nanoseconds; the rest of the millisecond
/// is quiet.
#[test]
fn an_activation_inside_the_breakpoint_merge_tolerance_is_delivered() {
    const WINDOW: f64 = 20.0e-9;
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;
    const FOLLOW_UP: f64 = 50.0e-15;

    // The window this case is about, stated as the rules that produce it
    // rather than as the two numbers they come to.
    let hard_minimum = MAX_STEP.min(TSTOP) * 1.0e-11;
    let merge_tolerance = MAX_STEP.min(TSTOP) * 1.0e-10;
    assert!(
        FOLLOW_UP > hard_minimum && FOLLOW_UP <= merge_tolerance,
        "the follow-up must be reachable ({hard_minimum:e}s) and inside the merge \
         tolerance ({merge_tolerance:e}s), it is {FOLLOW_UP:e}s"
    );

    // One cycle is a nanosecond plus the follow-up delay; the window holds
    // this many whole ones.
    let period = 1.0e-9 + FOLLOW_UP;
    let cycles = (WINDOW / period).floor() as usize;
    let model = ModelFile::new("merge_window_follow", &merge_window_follow(cycles));
    let result = run(&merge_window_deck(&model, TSTOP), TSTOP, MAX_STEP);
    pin_fixture("hardening_merge_window", &result);

    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= TSTOP - 1.0e-12,
        "the run must reach tstop {TSTOP:e}s, it stopped at {last:e}s"
    );
    // One follow-up per cycle, minus the initial level the trace opens with.
    let qd = digital_points(&result, "qd");
    let edges = qd.len().saturating_sub(1);
    assert_eq!(
        edges, cycles,
        "a {period:e}s cadence over {WINDOW:e}s owes {cycles} follow-ups, saw {edges}: {qd:?}"
    );
    // Each one is the follow-up of the nanosecond activation before it, so it
    // lands on its own tick, one period after the last.
    for (index, point) in qd.iter().enumerate().skip(1) {
        let scheduled = index as f64 * period;
        assert!(
            (point.0 - scheduled).abs() <= merge_tolerance,
            "follow-up {index} is scheduled at {scheduled:e}s and must be delivered within \
             the merge tolerance {merge_tolerance:e}s of it, landed at {:e}s",
            point.0
        );
    }
}

//=============================================================================
// Crossing instants
//=============================================================================
//
// **Property 5.** A transition that crosses a domain boundary is dated by the
// instant it happened, and the three mappings that quantize such an instant
// are the three `xspice::verilog::mixed` documents — no more, and never one
// standing in for another.
//
// * An A/D crossing interior to an analog step is dated at the interpolated
//   crossing, which is both what `$abstime` reads in the process it wakes and
//   what names the tick its event lands on. The endpoint of the step that
//   discovered it is a different instant and is not either answer.
// * Two bridges that crossed at two instants are two events at two ticks,
//   published earliest first. One bank at the latest of their ticks delays the
//   earlier transition by a whole tick.
// * The ticks one trial publishes at never decrease, however far back into the
//   step a later Newton iteration's crossing interpolates. The instant stays
//   the crossing's own; the tick is clamped forward onto the trial's
//   high-water mark, because a wheel that runs backwards dates an effect
//   before its cause.
// * A crossing the discrete half's own feedback caused — a D/A level or a
//   variable the analog block reads, moved inside the step — is dated at the
//   trial's endpoint, where its cause is. Interpolating it over the whole step
//   dates it wherever two Newton iterates happen to differ, which can be
//   before the edge that caused it.
// * A wake from the other event kernel — an XSPICE code model's output — is
//   dated at the tick *at or after* it, because the reverse direction hands an
//   HDL tick to XSPICE at exactly the instant that tick names. Nearest-tick
//   would let a `#1` from the woken process elapse in under one time unit.

/// The threshold every A/D bridge below is declared at: half of the 3.3 V
/// supply, which is what the deck route gives a boundary net.
const CROSSING_THRESHOLD: f64 = 1.65;

/// Where a linear ramp from zero volts to `voltage` over `[time - dt, time]`
/// passes [`CROSSING_THRESHOLD`].
///
/// Written as the interpolation the bridge itself performs rather than as a
/// fraction of the step, so a measured crossing is compared with the
/// arithmetic that produced it and not with a restatement of it.
fn analytic_crossing(time: f64, dt: f64, voltage: f64) -> f64 {
    time - dt * (voltage - CROSSING_THRESHOLD) / voltage
}

/// The candidate voltage whose ramp crosses the threshold `fraction` of the
/// way through a step.
fn ramp_reaching_threshold_at(fraction: f64) -> f64 {
    CROSSING_THRESHOLD / fraction
}

/// A module-level `real` read back out of a four-state register.
///
/// `$realtobits` is the only exact route from the discrete half's real
/// arithmetic to something [`MixedSignalHost::read_digital`] can report, and
/// exactness is the whole point: the quantity under test is a sub-tick instant
/// and any scaling would round away the difference being measured.
fn read_real_bits(host: &MixedSignalHost, signal: &str) -> f64 {
    let spelling = host
        .read_digital(signal)
        .unwrap_or_else(|error| panic!("`{signal}` is readable: {error}"));
    let bits = u64::from_str_radix(&spelling, 2)
        .unwrap_or_else(|_| panic!("`{signal}` holds `{spelling}`, not a known 64-bit pattern"));
    f64::from_bits(bits)
}

/// A module that records the simulation time an A/D crossing woke it at, and
/// reacts a declared delay later so the tick it was published into is readable
/// through `next_event_time`.
const CROSSING_STAMP: &str = r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module crossing_stamp(p, n, c, y);
    inout p, n;
    electrical p, n;
    input c;
    output y;
    wire c;
    reg y;
    reg [63:0] woke;
    initial begin y = 1'b0; woke = 64'd0; end
    always @(posedge c) begin
        woke = $realtobits($abstime);
        #3 y = ~y;
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// Two independent A/D bridges on one instance, each recording its own wake
/// instant and reacting one tick later.
const TWO_CROSSINGS: &str = r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module two_crossings(p, n, ca, cb, ya, yb);
    inout p, n;
    electrical p, n;
    input ca, cb;
    output ya, yb;
    wire ca, cb;
    reg ya, yb;
    reg [63:0] woke_a, woke_b;
    initial begin
        ya = 1'b0; yb = 1'b0; woke_a = 64'd0; woke_b = 64'd0;
    end
    always @(posedge ca) begin woke_a = $realtobits($abstime); #1 ya = ~ya; end
    always @(posedge cb) begin woke_b = $realtobits($abstime); #1 yb = ~yb; end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// Two A/D bridges whose processes record the digital tick they ran on as well
/// as the physical instant that woke them.
///
/// `gain` is the discrete quantity the first crossing's process writes and the
/// analog half reads back — the feedback that makes the solver re-solve the
/// same trial and find the second bridge's crossing on a later Newton
/// iteration.
const FEEDBACK_CROSSINGS: &str = r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module feedback_crossings(p, n, ca, cb, ya, yb);
    inout p, n;
    electrical p, n;
    input ca, cb;
    output ya, yb;
    wire ca, cb;
    reg ya, yb;
    reg [63:0] at_a, at_b, rt_a, rt_b;
    integer gain;
    initial begin
        ya = 1'b0; yb = 1'b0; gain = 1;
        at_a = 64'd0; at_b = 64'd0; rt_a = 64'd0; rt_b = 64'd0;
    end
    always @(posedge ca) begin
        gain = 2;
        at_a = $realtobits($abstime);
        rt_a = $realtobits($realtime);
        #1 ya = ~ya;
    end
    always @(posedge cb) begin
        at_b = $realtobits($abstime);
        rt_b = $realtobits($realtime);
        #1 yb = ~yb;
    end
    analog I(p, n) <+ gain * V(p, n) / 1000000.0;
endmodule
"#;

/// Drive one standalone host the way a transient stepper without boundary
/// refinement drives it: accept a point, open the next trial over the whole
/// interval to it, settle, accept.
///
/// Refinement is deliberately absent. `boundary_refinement_time` asks
/// the engine to re-solve on an interior crossing, which drives the accepted
/// endpoint onto the crossing and hides the distinction being measured here;
/// an interval a controller chose for truncation error does not, and that is
/// the interval a crossing is genuinely interior to.
struct CrossingDriver {
    host: MixedSignalHost,
    accepted: f64,
    open: f64,
}

impl CrossingDriver {
    fn new(host: MixedSignalHost, voltages: &[f64]) -> Self {
        let mut driver = Self {
            host,
            accepted: f64::NEG_INFINITY,
            open: 0.0,
        };
        driver.begin_and_settle(0.0, voltages);
        driver.accept();
        driver
    }

    fn begin_and_settle(&mut self, time: f64, voltages: &[f64]) {
        let first = !self.accepted.is_finite();
        let dt = if first { 0.0 } else { time - self.accepted };
        self.open = time;
        self.host
            .begin_trial(time, dt, IntegrationCoefficients::inactive(), first, false)
            .unwrap_or_else(|error| panic!("a trial at {time:e} s begins: {error}"));
        self.settle(voltages);
    }

    /// Settle the open trial against one solution, to quiescence.
    ///
    /// Called a second time on the same trial with a different solution, this
    /// is the next Newton iteration: the solver re-solved the same candidate
    /// timepoint because the discrete half moved something the analog half
    /// reads, and the bridges are sampled again against the new iterate. The
    /// trial is the same trial — a crossing found here is found *after* every
    /// crossing the earlier iterations published.
    fn settle(&mut self, voltages: &[f64]) {
        let time = self.open;
        while self
            .host
            .settle_analog_bridges(voltages)
            .unwrap_or_else(|error| panic!("the bridges settle at {time:e} s: {error}"))
        {}
    }

    fn accept(&mut self) {
        let time = self.open;
        self.host
            .accept_trial()
            .unwrap_or_else(|error| panic!("a quiet trial at {time:e} s commits: {error}"));
        self.accepted = time;
    }

    fn step_to(&mut self, time: f64, voltages: &[f64]) {
        self.begin_and_settle(time, voltages);
        self.accept();
    }

    fn next_event(&self) -> f64 {
        self.host
            .next_event_time()
            .expect("the schedule is readable")
            .expect("a published boundary change schedules the module's reaction")
    }

    fn scheduled(&self) -> Option<f64> {
        self.host
            .next_event_time()
            .expect("the schedule is readable")
    }
}

/// **Property 5, case a.** `$abstime` inside a process woken by an A/D
/// crossing is the crossing, not the endpoint of the step that found it.
///
/// The ramp is linear and starts at the accepted point, so the crossing has a
/// closed form and the module's own reading of it can be compared with
/// arithmetic rather than with a recorded trace. Two fractions are measured
/// because the tick the transition is published into is the *nearest* one to
/// the crossing and the two fractions fall either side of a half tick: at 0.4
/// of a tick past the accepted point the crossing rounds back onto the trial's
/// own tick, at 0.8 it rounds forward onto the next one. `$abstime` is the
/// same quantity in both, and `$realtime` follows it rather than the endpoint.
#[test]
fn an_a_d_woken_process_reads_the_crossing_as_its_absolute_time() {
    /// The module waits this many ticks after the crossing that woke it.
    const REACTION: u64 = 3;
    const START: f64 = 10.0e-9;
    const STEP: f64 = 0.9e-9;

    for fraction in [0.4 / 0.9, 0.8 / 0.9] {
        let mut host = MixedSignalHost::compile(
            CROSSING_STAMP,
            None,
            "xstamp",
            &[1, 0],
            SchedulerLimits::default(),
        )
        .expect("the crossing-stamp module compiles");
        host.add_adc_bridge("c", 0, (2, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
            .expect("the A/D bridge is declarable");

        let mut driver = CrossingDriver::new(host, &[0.0, 0.0]);
        driver.step_to(START, &[0.0, 0.0]);

        let candidate = START + STEP;
        let voltage = ramp_reaching_threshold_at(fraction);
        driver.begin_and_settle(candidate, &[0.0, voltage]);

        let expected = analytic_crossing(candidate, STEP, voltage);
        let woke = read_real_bits(&driver.host, "woke");
        assert!(
            (woke - expected).abs() <= 1.0e-21,
            "a process woken by the crossing at {expected:.16e} s read $abstime \
             {woke:.16e} s (the step ran from {START:.16e} s to {candidate:.16e} s)"
        );

        // The tick the transition was published into, recovered through the
        // reaction delay: the process waits REACTION ticks after the change.
        driver.accept();
        let published = floor_ticks(driver.next_event()) - REACTION;
        let nearest = (expected / tick_seconds()).round() as u64;
        assert_eq!(
            published,
            nearest.max(floor_ticks(candidate)),
            "the crossing at {expected:.16e} s belongs to tick {nearest}, and $realtime \
             must name it rather than the endpoint's tick {}",
            floor_ticks(candidate)
        );
    }
}

/// **Property 5, case b.** Two bridges that crossed at two instants inside one
/// step publish at two ticks, earliest first.
///
/// The crossings are placed 0.4 and 0.6 of a tick past the accepted point, so
/// they round to two different ticks, and the step ends before the next tick
/// so neither is clamped forward onto the endpoint's. Each reaction is a
/// single tick, which turns the two publication ticks into two activations the
/// driver can land on separately: one process flips at the first, the other
/// only at the second.
#[test]
fn two_crossings_in_one_step_publish_at_their_own_ticks_in_order() {
    const START: f64 = 10.0e-9;
    const STEP: f64 = 0.9e-9;

    let mut host = MixedSignalHost::compile(
        TWO_CROSSINGS,
        None,
        "xpair",
        &[1, 0],
        SchedulerLimits::default(),
    )
    .expect("the two-crossing module compiles");
    host.add_adc_bridge("ca", 0, (2, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
        .expect("the first A/D bridge is declarable");
    host.add_adc_bridge("cb", 0, (3, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
        .expect("the second A/D bridge is declarable");

    let quiet = [0.0, 0.0, 0.0];
    let mut driver = CrossingDriver::new(host, &quiet);
    driver.step_to(START, &quiet);

    let candidate = START + STEP;
    let early = ramp_reaching_threshold_at(0.4 / 0.9);
    let late = ramp_reaching_threshold_at(0.6 / 0.9);
    let high = [0.0, early, late];
    driver.begin_and_settle(candidate, &high);

    let expected_early = analytic_crossing(candidate, STEP, early);
    let expected_late = analytic_crossing(candidate, STEP, late);
    for (signal, expected) in [("woke_a", expected_early), ("woke_b", expected_late)] {
        let woke = read_real_bits(&driver.host, signal);
        assert!(
            (woke - expected).abs() <= 1.0e-21,
            "`{signal}` must read its own crossing {expected:.16e} s, read {woke:.16e} s"
        );
    }
    assert!(
        expected_early < expected_late,
        "the fixture must place one crossing before the other: {expected_early:.16e} s \
         against {expected_late:.16e} s"
    );
    driver.accept();

    let first = driver.next_event();
    assert_eq!(
        first.to_bits(),
        tick_to_seconds((expected_early / tick_seconds()).round() as u64 + 1).to_bits(),
        "the earlier crossing's reaction is one tick after its own tick, saw {first:.16e} s"
    );
    driver.step_to(first, &high);
    assert_eq!(
        driver
            .host
            .read_digital("ya")
            .expect("the first reaction is readable"),
        "1",
        "the earlier crossing must have published and woken its own process first"
    );
    assert_eq!(
        driver
            .host
            .read_digital("yb")
            .expect("the second reaction is readable"),
        "0",
        "the later crossing must not have been dragged onto the earlier one's tick"
    );

    let second = driver.scheduled().unwrap_or_else(|| {
        panic!("the later crossing owes an activation of its own after {first:.16e} s")
    });
    assert_eq!(
        second.to_bits(),
        tick_to_seconds((expected_late / tick_seconds()).round() as u64 + 1).to_bits(),
        "the later crossing's reaction is one tick after *its* tick, saw {second:.16e} s"
    );
    driver.step_to(second, &high);
    assert_eq!(
        driver
            .host
            .read_digital("yb")
            .expect("the second reaction is readable"),
        "1",
        "the later crossing must still reach its own process"
    );
}

/// **Property 5, case b′.** A crossing a later Newton iteration of the same
/// trial finds is never published at a tick the trial has already left.
///
/// The interpolated instant of such a crossing is not ordered against the
/// instants of the crossings already published: the second iterate is a
/// different solution over the *whole* step, so its root can sit anywhere
/// inside the interval — including before a crossing the first iterate
/// published and the discrete half has already reacted to. Here `ca` crosses
/// 0.6 of the way through the step on the first iterate and publishes at the
/// tick after the trial's; the `posedge ca` process writes `gain`, the analog
/// half reads it, and the re-solve carries `cb` across its threshold. That
/// second crossing is the feedback's own and is dated at the trial's endpoint,
/// whose floored tick is the tick the trial started on — a tick below the one
/// already published.
///
/// The digital clock may not run backwards inside one trial. `$abstime` still
/// answers "when did this happen" — the two quantities are separately reported
/// precisely so the tick can be clamped without lying about the physics — but
/// `$realtime` is where the process sits on the wheel, and an effect dated a
/// tick before a cause it followed is not a time base. The second publication
/// is therefore clamped forward onto the trial's high-water mark, exactly as
/// an interior crossing is clamped forward onto the trial's own tick. The
/// clamp is what is under test here whatever dates the instant: the case
/// beside this one holds the instants still.
///
/// The second solution is handed to the host rather than solved for, because a
/// standalone host has no solver: the two vectors are the two iterates a
/// coupled engine would have produced.
#[test]
fn a_crossing_found_on_a_later_iteration_publishes_no_earlier_than_one_already_published() {
    const START: f64 = 10.0e-9;
    const STEP: f64 = 0.9e-9;

    let mut host = MixedSignalHost::compile(
        FEEDBACK_CROSSINGS,
        None,
        "xfeedback",
        &[1, 0],
        SchedulerLimits::default(),
    )
    .expect("the feedback-crossing module compiles");
    host.add_adc_bridge("ca", 0, (2, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
        .expect("the first A/D bridge is declarable");
    host.add_adc_bridge("cb", 0, (3, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
        .expect("the second A/D bridge is declarable");

    let quiet = [0.0, 0.0, 0.0];
    let mut driver = CrossingDriver::new(host, &quiet);
    driver.step_to(START, &quiet);

    let candidate = START + STEP;
    let late = ramp_reaching_threshold_at(0.6 / 0.9);
    let early = ramp_reaching_threshold_at(0.2 / 0.9);
    // The first iterate: only `ca` has moved, and it crossed in the upper half
    // of the trial's tick, so it publishes at the tick after it.
    driver.begin_and_settle(candidate, &[0.0, late, 0.0]);
    // The re-solve `gain` caused: `cb` now crosses too, in the lower half.
    driver.settle(&[0.0, late, early]);

    let crossing_a = analytic_crossing(candidate, STEP, late);
    let crossing_b = analytic_crossing(candidate, STEP, early);
    assert!(
        crossing_b < crossing_a,
        "the fixture must find the second crossing at an earlier instant than the \
         first: {crossing_b:.16e} s against {crossing_a:.16e} s"
    );

    // `ca` is interior — nothing digital had moved when the first iterate
    // found it — and reads its own crossing. `cb` was carried across by the
    // feedback `ca` caused and is dated at the trial's endpoint instead; the
    // case beside this one is where that rule is pinned.
    for (signal, expected) in [("at_a", crossing_a), ("at_b", candidate)] {
        let woke = read_real_bits(&driver.host, signal);
        assert!(
            (woke - expected).abs() <= 1.0e-21,
            "`{signal}` must read {expected:.16e} s, read {woke:.16e} s"
        );
    }

    // `$realtime` is in module units, which are ticks here.
    let first_tick = read_real_bits(&driver.host, "rt_a");
    let second_tick = read_real_bits(&driver.host, "rt_b");
    let nearest_a = (crossing_a / tick_seconds()).round();
    assert_eq!(
        first_tick.to_bits(),
        nearest_a.to_bits(),
        "the fixture needs the first publication past the trial's own tick {}: it \
         landed on {first_tick}",
        floor_ticks(candidate)
    );
    assert!(
        second_tick >= first_tick,
        "a crossing published after another one in the same trial may not be dated \
         before it: $realtime was {second_tick} after {first_tick}"
    );

    // And the wheel agrees: nothing the second publication scheduled comes due
    // before the reaction of the publication it followed.
    driver.accept();
    let due = driver.next_event();
    let earliest = tick_to_seconds(nearest_a as u64 + 1);
    assert!(
        due >= earliest,
        "the first reaction due after the trial is at {due:.16e} s, before the \
         {earliest:.16e} s one tick after the first publication"
    );
}

/// What one Newton iterate of the open trial published, per bridge: the
/// instant a plain interpolation over the whole step would date the crossing
/// at, the tick the transition was published into, and the `$abstime` the
/// process it woke actually read.
///
/// Printed rather than only asserted because the defect this pins is a pair of
/// instants that cannot both be true, and the pair is only legible side by
/// side.
fn report_crossings(driver: &CrossingDriver, label: &str, interpolated: [f64; 2]) {
    for (bridge, at, rt, interpolated) in [
        ("ca", "at_a", "rt_a", interpolated[0]),
        ("cb", "at_b", "rt_b", interpolated[1]),
    ] {
        println!(
            "{label}: bridge `{bridge}` interpolates to {interpolated:.16e} s, \
             published tick {}, $abstime {:.16e} s",
            read_real_bits(&driver.host, rt),
            read_real_bits(&driver.host, at),
        );
    }
}

/// **Property 5, case d.** A crossing the discrete half's own feedback caused
/// is dated at the trial's endpoint, not interpolated as an interior root.
///
/// The same two-iterate trial as the case above, read for its *instants*
/// rather than its ticks. `ca` crosses 0.6 of the way through the step on the
/// first iterate and is interior: nothing digital has moved the analog
/// solution, the root is the circuit's own, and it keeps the interpolated
/// instant. The `posedge ca` process then writes `gain`, which the analog
/// block reads, so the re-solve is a *different* continuous problem over the
/// same interval — and `cb`'s threshold is crossed on that re-solve.
///
/// Interpolating that crossing over the whole step dates it 0.2 of the way in,
/// which is before the 0.6 edge that caused it. An effect cannot precede its
/// cause, and no solve of this interval ever passed `cb` through its threshold
/// on the way: the step it crossed on is the step the discrete half moved the
/// equations in, so the crossing is that movement's own and belongs at the
/// endpoint, exactly where a D/A bridge's movement puts one.
///
/// This is the discrete-variable half of "digital to analog feedback". The
/// module has no D/A bridge at all — the feedback path is a variable the
/// analog block reads — so a rule that watches only bridge bits leaves it
/// interpolated.
#[test]
fn a_feedback_caused_crossing_is_dated_at_the_trial_endpoint() {
    const START: f64 = 10.0e-9;
    const STEP: f64 = 0.9e-9;

    let mut host = MixedSignalHost::compile(
        FEEDBACK_CROSSINGS,
        None,
        "xfeedback",
        &[1, 0],
        SchedulerLimits::default(),
    )
    .expect("the feedback-crossing module compiles");
    host.add_adc_bridge("ca", 0, (2, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
        .expect("the first A/D bridge is declarable");
    host.add_adc_bridge("cb", 0, (3, 0), CROSSING_THRESHOLD, CROSSING_THRESHOLD)
        .expect("the second A/D bridge is declarable");

    let quiet = [0.0, 0.0, 0.0];
    let mut driver = CrossingDriver::new(host, &quiet);
    driver.step_to(START, &quiet);

    let candidate = START + STEP;
    let late = ramp_reaching_threshold_at(0.6 / 0.9);
    let early = ramp_reaching_threshold_at(0.2 / 0.9);
    let crossing_a = analytic_crossing(candidate, STEP, late);
    let crossing_b = analytic_crossing(candidate, STEP, early);
    assert!(
        crossing_b < crossing_a,
        "the fixture must interpolate the second crossing before the first: \
         {crossing_b:.16e} s against {crossing_a:.16e} s"
    );

    // The first iterate: nothing digital has moved the analog equations yet,
    // so `ca`'s root is the circuit's own and is interior.
    driver.begin_and_settle(candidate, &[0.0, late, 0.0]);
    report_crossings(&driver, "iterate 1 (`ca` alone)", [crossing_a, crossing_b]);
    let woke_a = read_real_bits(&driver.host, "at_a");
    assert!(
        (woke_a - crossing_a).abs() <= 1.0e-21,
        "a crossing with no digital feedback before it keeps its interpolated \
         instant {crossing_a:.16e} s, read {woke_a:.16e} s"
    );

    // The re-solve `gain` caused, on the same interval.
    driver.settle(&[0.0, late, early]);
    report_crossings(
        &driver,
        "iterate 2 (the re-solve `gain` caused)",
        [crossing_a, crossing_b],
    );

    let woke_b = read_real_bits(&driver.host, "at_b");
    assert!(
        (woke_b - candidate).abs() <= 1.0e-21,
        "a crossing the discrete half's feedback caused is dated at the trial's \
         endpoint {candidate:.16e} s, read {woke_b:.16e} s (the interpolation over \
         the whole step would have said {crossing_b:.16e} s)"
    );
    assert!(
        woke_b >= woke_a,
        "the crossing at {woke_b:.16e} s was caused by the edge at {woke_a:.16e} s \
         and cannot be dated before it"
    );

    // The tick follows the instant: the trial's own floored tick, clamped
    // forward onto the mark the first publication left, exactly as a D/A
    // movement's transition is dated.
    let first_tick = read_real_bits(&driver.host, "rt_a");
    let second_tick = read_real_bits(&driver.host, "rt_b");
    assert_eq!(
        second_tick.to_bits(),
        first_tick.max(floor_ticks(candidate) as f64).to_bits(),
        "an endpoint-dated crossing belongs on the trial's own tick {}, clamped \
         forward onto {first_tick}: it landed on {second_tick}",
        floor_ticks(candidate)
    );
}

/// The same feedback as [`FEEDBACK_CROSSINGS`], closed through the deck.
///
/// `ca` rising writes `gain`; `gain` sets the source the analog block pushes
/// into `p`; the deck divides `p` onto `q`, and `cb` senses `q`. With `gain`
/// at one the sensed node sits below half the supply and with `gain` at two it
/// sits above, so the edge on `ca` is what carries `cb` across — and no D/A
/// bridge is anywhere on that path. `ya` and `yb` react a tick later, which is
/// what makes each publication's tick readable from the trace.
const FEEDBACK_DECK: &str = r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module feedback_deck(p, n, ca, cb, ya, yb);
    inout p, n;
    electrical p, n;
    input ca, cb;
    output ya, yb;
    wire ca, cb;
    reg ya, yb;
    integer gain;
    initial begin ya = 1'b0; yb = 1'b0; gain = 1; end
    always @(posedge ca) begin gain = 2; #1 ya = 1'b1; end
    always @(posedge cb) #1 yb = 1'b1;
    analog I(p, n) <+ (V(p, n) - gain * 1.0) / 1000.0;
endmodule
"#;

/// **Property 5, case d′.** The engine asks for no interior root on a step its
/// own digital feedback carried a threshold across.
///
/// The standalone cases hand the host two iterates. This one makes the engine
/// produce them: the ramp on `ca` crosses half the supply at 10.6 ns, R2.2's
/// boundary refinement lands the step there, the `posedge ca` process writes
/// `gain`, and `gain` lifts `q` past its threshold from the first instant
/// after that endpoint — the endpoint itself solves the left limit — so `cb`
/// crosses on the step `gain` took and is landed one solver floor past it,
/// as a crossing a D/A step caused is, rather than interpolated into.
///
/// What is pinned here is the consequence the deck can see: cause and effect
/// are published into one tick, so both reactions come due together and `yb`
/// rises once rather than chattering. The *mechanism* — that
/// `boundary_refinement_time` offers the controller no root towards the
/// interpolated instant — is asserted directly in `mixed.rs`'s own
/// `a_crossing_a_rolled_back_probe_fed_back_into_is_dated_where_its_cause_is`,
/// which reproduces the seam this deck actually re-solves across: the write
/// lands in a Newton probe the solver rolls back, so the trial that dates the
/// crossing it carried cannot read it from the store and the fact is latched
/// per candidate instead (`mixed.rs`'s `CandidateLedger`). It is asserted
/// there rather than here because a deck cannot separate the two kinds of
/// re-solve it would take to see it:
/// the controller legitimately walks the step down towards `ca`'s own interior
/// crossing, and lands accepted points a few picoseconds from where the
/// artefact would have put them. The accepted timeline around the crossing is
/// printed rather than asserted for that reason.
#[test]
fn the_engine_asks_for_no_interior_root_on_a_feedback_carried_crossing() {
    let model = ModelFile::new("feedback_deck", FEEDBACK_DECK);
    let deck = format!(
        "* a crossing carried across by the module's own digital feedback\n\
         vramp ca 0 pwl(0 0 21.2n 3.3)\n\
         x1 p 0 ca q ya yb feedback_deck\n\
         rfb p q 1k\n\
         rq q 0 1meg\n\
         rya ya 0 10k\n\
         ryb yb 0 10k\n\
         .va \"{}\" feedback_deck\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 20.0e-9, 1.0e-9);
    pin_fixture("hardening_feedback", &result);

    let accepted: Vec<f64> = result
        .time
        .iter()
        .copied()
        .filter(|time| *time > 9.5e-9 && *time < 11.5e-9)
        .collect();
    println!("accepted timepoints around the crossing: {accepted:?}");

    let rises = |net: &str| -> Vec<f64> {
        digital_points(&result, net)
            .iter()
            .filter(|(_, state)| state.as_str() == "One")
            .map(|(time, _)| *time)
            .collect()
    };
    let rose_a = rises("ya");
    let rose_b = rises("yb");
    println!("`ya` rose at {rose_a:?}, `yb` rose at {rose_b:?}");
    assert_eq!(
        rose_b.len(),
        1,
        "a crossing dated once is a reaction recorded once: `yb` rose at {rose_b:?}"
    );
    assert_eq!(
        rose_a.first().map(|time| time.to_bits()),
        rose_b.first().map(|time| time.to_bits()),
        "the crossing and the edge that caused it are published into one tick, so \
         both reactions are due together: `ya` at {rose_a:?}, `yb` at {rose_b:?}"
    );
}

/// **Property 5, case d″.** The engine lands a feedback-carried crossing once
/// instead of bisecting into it.
///
/// The same deck as the case above, read for its accepted *timeline* rather
/// than for its reactions. The refinement lands the step on `ca`'s root at
/// 10.6 ns, the `posedge ca` process writes `gain`, and the Newton loop feeds
/// that back before the candidate is inspected — so `cb` is found crossing on
/// the landing itself. Interpolated over the whole step, that crossing dates a
/// fifth of the way in, and the refinement then asked the controller for a
/// root *behind* the point it had just reached. The controller re-solved short
/// of the crossing, accepted that point, found the crossing again from the
/// nearer start, and walked in.
///
/// Measured on the tip and at R2.2's own landing (de5d125f6), the identical
/// ladder: 59 accepted timepoints inside one nanosecond of the crossing —
/// twenty-four rungs converging on 1.06e-8 s down to the solver's 1e-20 s
/// floor, then a geometric expansion back out of it. What is pinned here is
/// that the crossing costs a handful of accepted points and that none of them
/// is a bisection rung; the tick assertions of the case above pin that the
/// dating the fix rests on is still the one the deck sees.
///
/// The dating that closes it is causal, not positional: `cb` is dated at the
/// endpoint because the discrete half wrote something the analog equations
/// read before it was found, and that write is remembered across the Newton
/// probes the solver rolls back — `mixed.rs`'s `CandidateLedger`, pinned at the
/// unit level by
/// `a_crossing_a_rolled_back_probe_fed_back_into_is_dated_where_its_cause_is`
/// and by its control
/// `a_probe_that_moved_nothing_the_analog_block_reads_leaves_the_interior_root`.
/// Case d‴ below is this same deck with the feedback and the sensing bridge in
/// two different instances, which is the form no per-instance rule reaches.
#[test]
fn a_feedback_carried_crossing_is_landed_on_once_rather_than_bisected_into() {
    /// The instant `ca`'s ramp reaches half the supply.
    const CROSSING: f64 = 10.6e-9;

    let model = ModelFile::new("feedback_deck", FEEDBACK_DECK);
    let deck = format!(
        "* a crossing carried across by the module's own digital feedback\n\
         vramp ca 0 pwl(0 0 21.2n 3.3)\n\
         x1 p 0 ca q ya yb feedback_deck\n\
         rfb p q 1k\n\
         rq q 0 1meg\n\
         rya ya 0 10k\n\
         ryb yb 0 10k\n\
         .va \"{}\" feedback_deck\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 20.0e-9, 1.0e-9);

    let accepted: Vec<f64> = result
        .time
        .iter()
        .copied()
        .filter(|time| *time > 9.5e-9 && *time < 11.5e-9)
        .collect();
    println!("accepted timepoints around the crossing: {accepted:?}");

    assert!(
        accepted.len() <= 8,
        "one crossing costs a handful of accepted points, not a ladder: {} of them, \
         {accepted:?}",
        accepted.len()
    );
    assert!(
        accepted
            .iter()
            .any(|time| (time - CROSSING).abs() <= 1.0e-20),
        "the crossing itself must be one of the accepted points: {accepted:?}"
    );
    // A rung is what a bisection leaves behind: two accepted points a fraction
    // of the interval apart, each one nearer the same root. The approach and
    // the restart after the landing are both whole steps of the controller.
    let closest = closest_steps(&accepted, CROSSING);
    assert!(
        closest > 1.0e-12,
        "the nearest two accepted points are {closest:e} s apart, which is a \
         bisection rung rather than a step: {accepted:?}"
    );
}

/// The nearest two of `accepted`, leaving out the one landing a solver floor
/// past the point landed on `crossing`.
///
/// `gain` steps at the crossing and acts from the first instant after it, as
/// a D/A step does, so `cb` crosses on the interval leaving the crossing and
/// is landed on that interval's first allowed instant, one floor (1e-20 s)
/// past it. That landing is the step's own, not a bisection rung, and at most
/// one is allowed; any other pair closer than a step still is a rung.
fn closest_steps(accepted: &[f64], crossing: f64) -> f64 {
    // The landing is a few ulps off the decimal instant, so the floor is
    // measured from the accepted point itself.
    let landed = accepted
        .iter()
        .copied()
        .find(|time| (time - crossing).abs() <= 1.0e-20)
        .unwrap_or(crossing);
    let floor_landing = |time: f64| time > landed && time - landed < 2.0e-20;
    assert!(
        accepted.iter().filter(|time| floor_landing(**time)).count() <= 1,
        "a read step adds one floor landing past the crossing, not more: {accepted:?}"
    );
    accepted
        .iter()
        .copied()
        .filter(|time| !floor_landing(*time))
        .collect::<Vec<_>>()
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(f64::INFINITY, f64::min)
}

/// [`FEEDBACK_DECK`]'s feedback reduced to one source, its `gain` declared
/// with the type the deck names.
fn gain_feedback_source(kind: &str, one: &str, two: &str) -> String {
    format!(
        r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module gain_feedback(p, n, ca);
    inout p, n;
    electrical p, n;
    input ca;
    wire ca;
    {kind} gain;
    initial gain = {one};
    always @(posedge ca) gain = {two};
    analog I(p, n) <+ (V(p, n) - gain * 1.0) / 1000.0;
endmodule
"#
    )
}

/// **Property 5, case d⁗.** A real a process writes is a step of the analog
/// equations exactly as an integer is.
///
/// `gain` steps the source the analog block pushes into `p` at `ca`'s 10.6 ns
/// crossing, and the step is the digital half's whether `gain` is declared
/// `integer` or `real`. A real read used to be left to the truncation
/// estimate, because a V-to-real converter republishes a sample of the
/// solution at every point; but a process write is no sample, and the estimate
/// compared the step against smooth history and walked the step down into the
/// edge one halving at a time, down to the solver floor — 115 accepted points
/// against the integer deck's 44. Only a real a
/// code model samples off the analog solution is exempt now, so the two decks
/// are one run: the same accepted grid and the same solution, bit for bit.
#[test]
fn a_real_a_process_writes_is_a_step_of_the_analog_equations_like_an_integer() {
    let run_with = |kind: &str, one: &str, two: &str| {
        let model = ModelFile::new("gain_feedback", &gain_feedback_source(kind, one, two));
        run(
            &format!(
                "* a gain a process writes on an A/D edge, read by the analog block\n\
                 vramp ca 0 pwl(0 0 21.2n 3.3)\n\
                 x1 p 0 ca gain_feedback\n\
                 rfb p q 1k\n\
                 cq q 0 1p\n\
                 rq q 0 1meg\n\
                 .va \"{}\" gain_feedback\n\
                 .tran 1n 20n\n\
                 .end\n",
                model.deck_path()
            ),
            20.0e-9,
            1.0e-9,
        )
    };
    let integer = run_with("integer", "1", "2");
    let real = run_with("real", "1.0", "2.0");
    let near_crossing = |result: &TransientResult| {
        result
            .time
            .iter()
            .filter(|time| (**time - 10.6e-9).abs() < 1.0e-9)
            .count()
    };
    println!(
        "integer: {} points, {} near the crossing; real: {} points, {} near the crossing",
        integer.time.len(),
        near_crossing(&integer),
        real.time.len(),
        near_crossing(&real)
    );
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bits(&real.time),
        bits(&integer.time),
        "a real gain must land on the integer gain's accepted grid: {} points against {}",
        real.time.len(),
        integer.time.len()
    );
    assert_eq!(real.node_names, integer.node_names);
    for (node, (real, integer)) in real
        .node_names
        .iter()
        .zip(real.voltages.iter().zip(&integer.voltages))
    {
        assert_eq!(
            bits(real),
            bits(integer),
            "V({node}) must not depend on whether `gain` is a real"
        );
    }
    // `gain` steps at the crossing and acts from the first instant after it,
    // and the step completes as a zero-time D/A edge does, one picosecond
    // past the point landed on the crossing: that completion is one accepted
    // point of the step's own, allowed once. The rest still is a handful.
    let landed = real
        .time
        .iter()
        .copied()
        .find(|time| (time - 10.6e-9).abs() <= 1.0e-20)
        .expect("the crossing itself is an accepted point");
    let completion = |time: f64| (time - (landed + 1.0e-12)).abs() < 1.0e-18;
    let completions = real.time.iter().filter(|time| completion(**time)).count();
    let nearby: Vec<f64> = real
        .time
        .iter()
        .copied()
        .filter(|time| (time - 10.6e-9).abs() < 1.0e-9)
        .collect();
    assert!(
        completions <= 1,
        "a read step completes once, not {completions} times: {nearby:?}"
    );
    assert!(
        near_crossing(&real) - completions <= 8,
        "one crossing costs a handful of accepted points, not a ladder: {} besides \
         the read step's completion, {nearby:?}",
        near_crossing(&real) - completions
    );
}

/// [`FEEDBACK_DECK`] split across two instances: one carries the feedback, the
/// other senses what it moved.
///
/// `posedge ca` writes `gain` in this one, and `gain` sets the source its
/// analog block pushes into `p`.
const FEEDBACK_SOURCE: &str = r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module feedback_source(p, n, ca, ya);
    inout p, n;
    electrical p, n;
    input ca;
    output ya;
    wire ca;
    reg ya;
    integer gain;
    initial begin ya = 1'b0; gain = 1; end
    always @(posedge ca) begin gain = 2; #1 ya = 1'b1; end
    analog I(p, n) <+ (V(p, n) - gain * 1.0) / 1000.0;
endmodule
"#;

/// The other half of [`FEEDBACK_SOURCE`]: it senses `q`, and nothing it holds
/// reaches any analog equation anywhere.
const FEEDBACK_SENSE: &str = r#"
`timescale 1ns/1ns
module feedback_sense(cb, yb);
    input cb;
    output yb;
    wire cb;
    reg yb;
    initial yb = 1'b0;
    always @(posedge cb) #1 yb = 1'b1;
endmodule
"#;

/// The crossing carried into the module that reads `gain`, with a process that
/// reports *which* value of `gain` it was woken beside.
///
/// `seen` is latched by the `posedge cb` process before any delay, so `yb`
/// rises only if that process ran after the `posedge ca` process wrote 2.
const FEEDBACK_ORDER: &str = r#"
`timescale 1ns/1ns
`include "disciplines.vams"
module feedback_order(p, n, ca, cb, ya, yb);
    inout p, n;
    electrical p, n;
    input ca, cb;
    output ya, yb;
    wire ca, cb;
    reg ya, yb;
    integer gain;
    integer seen;
    initial begin ya = 1'b0; yb = 1'b0; gain = 1; seen = 0; end
    always @(posedge ca) begin gain = 2; #1 ya = 1'b1; end
    always @(posedge cb) begin seen = gain; #1 yb = (seen == 2); end
    analog I(p, n) <+ (V(p, n) - gain * 1.0) / 1000.0;
endmodule
"#;

/// **Property 5, case d‴.** The same landing, with the feedback and the bridge
/// that senses it in two different instances.
///
/// The dating decision belongs to the *circuit*, not to an instance: one
/// module's discrete variable steers the current its analog block pushes into a
/// node any other module may sense, which is the whole reason the coordinator
/// reports feedback as a disjunction over every enrolled instance rather than
/// per host. Here `xa` reads `ca` and writes `gain`; the deck divides what that
/// moves onto `q`; and `xb` — which holds no analog equation at all and reads
/// nothing the write touched — is the instance whose bridge crosses on the
/// re-solve.
///
/// A rule that read one host's own crossings would see, at `xb`, a single
/// crossing on a trial that ended on nothing, treat it as the circuit's own
/// interior root, and walk the controller into it exactly as before. The latch
/// is armed from the fact the coordinator publishes to every instance, so this
/// deck lands the crossing once, like the single-instance form.
#[test]
fn a_crossing_carried_between_two_instances_is_landed_on_once() {
    /// The instant `ca`'s ramp reaches half the supply.
    const CROSSING: f64 = 10.6e-9;

    let source = ModelFile::new("feedback_source", FEEDBACK_SOURCE);
    let sense = ModelFile::new("feedback_sense", FEEDBACK_SENSE);
    let deck = format!(
        "* one instance carries the feedback, another senses what it moved\n\
         vramp ca 0 pwl(0 0 21.2n 3.3)\n\
         xa p 0 ca ya feedback_source\n\
         xb q yb feedback_sense\n\
         rfb p q 1k\n\
         rq q 0 1meg\n\
         rya ya 0 10k\n\
         ryb yb 0 10k\n\
         .va \"{}\" feedback_source\n\
         .va \"{}\" feedback_sense\n\
         .tran 1n 20n\n\
         .end\n",
        source.deck_path(),
        sense.deck_path()
    );
    let result = run(&deck, 20.0e-9, 1.0e-9);
    pin_fixture("hardening_feedback_split", &result);

    let accepted: Vec<f64> = result
        .time
        .iter()
        .copied()
        .filter(|time| *time > 9.5e-9 && *time < 11.5e-9)
        .collect();
    println!("accepted timepoints around the crossing: {accepted:?}");

    assert!(
        accepted.len() <= 8,
        "one crossing costs a handful of accepted points, not a ladder: {} of them, \
         {accepted:?}",
        accepted.len()
    );
    assert!(
        accepted
            .iter()
            .any(|time| (time - CROSSING).abs() <= 1.0e-20),
        "the crossing itself must be one of the accepted points: {accepted:?}"
    );
    let closest = closest_steps(&accepted, CROSSING);
    assert!(
        closest > 1.0e-12,
        "the nearest two accepted points are {closest:e} s apart, which is a \
         bisection rung rather than a step: {accepted:?}"
    );
}

/// **Property 5, case d⁗.** Cause before effect: the process a carried crossing
/// wakes reads what the write that carried it left behind.
///
/// Dating `cb` at the endpoint and `ca` at its own interpolated instant makes
/// them two instants, a few ulps apart, and therefore two publication groups in
/// ascending order: `ca`'s bank publishes, its process writes `gain = 2`, and
/// only then does `cb`'s bank publish and wake the process that reads `gain`.
/// Collapsing the two onto one instant would compose them into a single bank at
/// a single tick, where both processes wake in one delta cycle and which of
/// them sees the write is decided by scheduler order rather than by physics.
///
/// `yb` rises only if the `posedge cb` process was woken after the write, so
/// one rise is the ordering pinned. `ya` and `yb` are both a `#1` after their
/// own publication, and both publications land on one tick — the effect is not
/// a *later* event than its cause, it is a later event *of that tick*.
#[test]
fn a_carried_crossing_wakes_its_process_after_the_write_that_caused_it() {
    let model = ModelFile::new("feedback_order", FEEDBACK_ORDER);
    let deck = format!(
        "* the process a carried crossing wakes reads the value that carried it\n\
         vramp ca 0 pwl(0 0 21.2n 3.3)\n\
         x1 p 0 ca q ya yb feedback_order\n\
         rfb p q 1k\n\
         rq q 0 1meg\n\
         rya ya 0 10k\n\
         ryb yb 0 10k\n\
         .va \"{}\" feedback_order\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 20.0e-9, 1.0e-9);
    pin_fixture("hardening_feedback_order", &result);

    let rises = |net: &str| -> Vec<f64> {
        digital_points(&result, net)
            .iter()
            .filter(|(_, state)| state.as_str() == "One")
            .map(|(time, _)| *time)
            .collect()
    };
    let rose_a = rises("ya");
    let rose_b = rises("yb");
    println!("`ya` rose at {rose_a:?}, `yb` rose at {rose_b:?}");
    assert_eq!(
        rose_b.len(),
        1,
        "`yb` rises exactly when the `posedge cb` process read the `gain` the \
         `posedge ca` process had already written: it rose at {rose_b:?}"
    );
    assert_eq!(
        rose_a.first().map(|time| time.to_bits()),
        rose_b.first().map(|time| time.to_bits()),
        "cause and effect are one tick apart from nothing: `ya` at {rose_a:?}, \
         `yb` at {rose_b:?}"
    );
}

/// Two A/D inputs, one of them curved, and nothing digital fed back.
///
/// The near-race a clock and a data line produce, with the clock on a node the
/// circuit bends. `clk` is `-cos(2π·1 GHz·t)` and rises through half the
/// supply at exactly 1/3 ns; `ca` is a straight ramp that reaches the same
/// threshold 0.67 ps later, at 0.334 ns. Neither edge writes anything an
/// analog block reads, so neither crossing is carried: both are the circuit's
/// own roots, and the engine has to land on each of them, in that order.
///
/// The order is only legible because a crossing is dated by a *chord* —
/// `threshold_crossing_time` interpolates linearly between the accepted sample
/// and the candidate one — and a chord across a concave rise lies later than
/// the rise itself. Over the approach step the controller actually takes here,
/// `[0.3274, 0.4024]` ns, the chord puts `clk` at 0.3345 ns, past `ca`'s
/// 0.3340: the refinement lands the step on `ca` first. On the short interval
/// that lands it, `[0.3274, 0.3340]` ns, the same chord puts `clk` back at
/// 0.33335 ns — which is *behind* the crossing the trial ended on.
///
/// So a rule that reads "this crossing is behind the one the trial landed on"
/// as "this crossing was carried by that landing" reads a genuine, earlier,
/// physically-first edge as an effect of the later one: `clk` is dated at
/// 0.334 ns, bit-for-bit with `ca`, published in the same bank as its supposed
/// cause, and never landed on — a tick late on this deck's `1ps/1ps` grid, and
/// a setup/hold-class error on a sampling edge.
///
/// A crossing is carried when the discrete half moved something the analog
/// equations read before it was found, and by nothing else. This deck moves
/// nothing, so both edges keep their own instants.
///
/// `clk` comes from a behavioral source. Read the native way, a SIN source is
/// resolved every 24.7 ps whatever TSTEP says: the trial from 0.3215 ns then
/// ends at 0.3461 ns, its chord dates `clk` at 0.33361 ns, before `ca`, and no
/// trial lands on the later crossing.
#[test]
fn two_unfed_crossings_keep_their_own_instants_when_a_trial_lands_on_the_later_one() {
    /// `clk` rises through half the supply here: `-cos(2π·10⁹·t) = 0.5`.
    const CURVED: f64 = 1.0e-9 / 3.0;
    /// `ca`'s straight ramp reaches the same threshold here.
    const STRAIGHT: f64 = 0.334e-9;

    let model = ModelFile::new(
        "two_input_sampler",
        r#"
`timescale 1ps/1ps
module two_input_sampler(clk, ca, qa, qb);
    input clk, ca; wire clk, ca;
    output qa, qb; reg qa, qb;
    initial begin qa=0; qb=0; end
    always @(posedge clk) qa<=#25 1;
    always @(posedge ca) qb<=#25 1;
endmodule
"#,
    );
    let deck = format!(
        "* a curved clock and a straight ramp crossing 0.67 ps apart\n\
         .param vcc=1\n\
         Bclk clk 0 V=-cos(2*pi*1e9*time)\n\
         Vramp ca 0 pwl(0 0 0.668n 1)\n\
         X1 clk ca qa qb two_input_sampler\n\
         Rqa qa 0 1k\n\
         Rqb qb 0 1k\n\
         .va \"{}\" two_input_sampler\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 1.0e-9, 75.0e-12);
    pin_points(TWO_CROSSINGS_PIN.1, &result, TWO_CROSSINGS_PIN.2);

    let rising = |net: &str| -> f64 {
        let points = digital_points(&result, net);
        let time = points
            .iter()
            .find(|(_, state)| state.as_str() == "One")
            .unwrap_or_else(|| panic!("`{net}` never rose: {points:?}"))
            .0;
        println!("`{net}` rose at {time:e} ({points:?})");
        time
    };
    let curved = rising("clk");
    let straight = rising("ca");

    assert!(
        (curved - CURVED).abs() < 2.0e-20,
        "`clk`'s own root is {CURVED:e} s, and nothing carried it there: it was \
         dated {curved:e} s, {:e} s late",
        curved - CURVED
    );
    assert!(
        (straight - STRAIGHT).abs() < 2.0e-20,
        "`ca`'s own root is {STRAIGHT:e} s: it was dated {straight:e} s"
    );
    assert!(
        curved < straight,
        "the curved edge is physically first and must publish first: `clk` at \
         {curved:e} s, `ca` at {straight:e} s"
    );
    for (net, instant) in [("clk", curved), ("ca", straight)] {
        assert!(
            result
                .time
                .iter()
                .any(|accepted| (accepted - instant).abs() <= 2.0e-20),
            "the engine lands on a root it publishes: `{net}`'s {instant:e} s is \
             not an accepted timepoint"
        );
    }

    // Every node against its own analytic form, at a tolerance rather than by
    // its bits (see `TWO_CROSSINGS_PIN`): `clk` is the platform's `cos`, so a few
    // ULPs, phase rounding near zero included; `ca` is its ramp; `qa` and `qb`
    // are the converter's 1 V level through its 20 ohm into 1k, held from
    // before each edge on the edge's own point and at the new level from the
    // first instant after it.
    let high = 1000.0 / 1020.0;
    let edge = |net: &str| -> f64 {
        digital_points(&result, net)
            .iter()
            .find(|(_, state)| state.as_str() == "One")
            .unwrap_or_else(|| panic!("`{net}` never rose"))
            .0
    };
    let (qa_edge, qb_edge) = (edge("qa"), edge("qb"));
    let analytic = |node: &str, time: f64| -> (f64, f64) {
        match node {
            "CLK" => (
                -(std::f64::consts::TAU * 1.0e9 * time).cos(),
                8.0 * f64::EPSILON,
            ),
            "CA" => ((time / 0.668e-9).min(1.0), 4.0 * f64::EPSILON),
            "QA" => (if time > qa_edge { high } else { 0.0 }, 1.0e-12),
            "QB" => (if time > qb_edge { high } else { 0.0 }, 1.0e-12),
            other => panic!("node {other} has no analytic form; add one"),
        }
    };
    let mut checked = Vec::new();
    for (name, values) in result.node_names.iter().zip(&result.voltages) {
        if values.is_empty() {
            continue;
        }
        assert_eq!(values.len(), result.time.len(), "{name}");
        for (&time, &voltage) in result.time.iter().zip(values) {
            let (expected, tolerance) = analytic(&name.to_ascii_uppercase(), time);
            assert!(
                (voltage - expected).abs() <= tolerance,
                "{name} at {time:e}: {voltage:e}, expected {expected:e}"
            );
        }
        checked.push(name.to_ascii_uppercase());
    }
    assert_eq!(checked, ["CLK", "CA", "QA", "QB"]);
}

/// A five-nanosecond HDL clock, declared in nanoseconds.
const CEIL_CLOCK: &str = r#"
`timescale 1ns/1ps
module ceil_clock(clk); output clk; reg clk; initial clk=0; always #5 clk=~clk; endmodule
"#;

/// A divider whose unit is one tick, so its `#1` is one tick after whatever
/// tick the code model's output was dated at.
const CEIL_DIVIDER: &str = r#"
`timescale 1ps/1ps
module ceil_divider(fromx, q);
 input fromx; wire fromx;
 output q; reg q;
 initial q = 1'b0;
 always @(posedge fromx) #1 q = ~q;
endmodule
"#;

/// The picosecond grid the deck below runs on, from the resolution rather than
/// written out.
fn picosecond_tick() -> f64 {
    TimeResolution::new(-12)
        .expect("a picosecond resolution is declarable")
        .seconds_per_tick()
}

/// The seconds a tick of that grid names, through the public conversion.
fn picosecond_tick_seconds(ticks: u64) -> f64 {
    TimeResolution::new(-12)
        .expect("a picosecond resolution is declarable")
        .ticks_to_seconds(ticks)
        .expect("a tick inside the exactly-representable range")
}

/// The tick of that grid nearest `seconds`.
fn nearest_picosecond_ticks(seconds: f64) -> u64 {
    let ceil = ceil_picosecond_ticks(seconds);
    if ceil > 0
        && seconds - picosecond_tick_seconds(ceil - 1) < picosecond_tick_seconds(ceil) - seconds
    {
        ceil - 1
    } else {
        ceil
    }
}

/// The least tick of that grid whose own instant is not before `seconds`.
fn ceil_picosecond_ticks(seconds: f64) -> u64 {
    let mut ticks = (seconds / picosecond_tick()).ceil() as u64;
    while ticks > 0 && picosecond_tick_seconds(ticks - 1) >= seconds {
        ticks -= 1;
    }
    while picosecond_tick_seconds(ticks) < seconds {
        ticks += 1;
    }
    ticks
}

/// **Property 5, case c.** A process woken by an XSPICE code model off the
/// tick grid is dated at the nearest tick, the rule Verilog-AMS LRM 2.4
/// section 7.3.6.1 gives an analog event, so whatever crosses into the HDL at
/// one instant reaches it at one tick.
///
/// The deck is the E2 shape: an HDL clock drives a `d_inverter` whose delay is
/// 100.4 ps — four tenths of a tick, in the half that rounds *down* — and the
/// inverter's output drives an HDL divider whose reaction is a single tick.
///
/// Both directions of the boundary are asserted. The HDL-to-XSPICE direction
/// is exact: a clock edge on tick `T` reaches the code model at precisely the
/// instant `T` names, which is why the inverter's output lands on a whole
/// clock edge plus the declared delay and not on a quantized approximation of
/// it. The XSPICE-to-HDL direction dates the wake at the nearest tick, 0.4 ps
/// before the edge, and the `#1` then fires 0.6 ps after it, one unit on the
/// wheel, as an A/D crossing's `#1` does under the same rule.
#[test]
fn an_off_grid_xspice_wake_is_dated_at_the_nearest_tick() {
    /// The code model's declared propagation delay.
    const DELAY: f64 = 100.4e-12;
    const PERIOD: f64 = 5.0e-9;

    let clock = ModelFile::new("ceil_clock", CEIL_CLOCK);
    let divider = ModelFile::new("ceil_divider", CEIL_DIVIDER);
    let deck = format!(
        "* an off-grid code-model wake dated onto the HDL tick grid\n\
         Xclock clk ceil_clock\n\
         Ainv clk fromx inverter\n\
         .model inverter d_inverter (rise_delay=100.4p fall_delay=100.4p)\n\
         Xdivider fromx qdiv ceil_divider\n\
         R1 qdiv out 1k\nC1 out 0 10p\n\
         .va \"{}\" ceil_clock\n.va \"{}\" ceil_divider\n.end\n",
        clock.deck_path(),
        divider.deck_path()
    );
    let result = run(&deck, 41.0e-9, 1.0e-9);
    pin_fixture("hardening_ceil_wake", &result);

    // The HDL-to-XSPICE half: every clock edge reaches the model at the exact
    // instant its tick names, so every inverter output edge is one of those
    // instants plus the declared delay.
    let clk = digital_points(&result, "clk");
    let fromx = digital_points(&result, "fromx");
    assert!(clk.len() >= 8, "the clock must run: {clk:?}");
    for (index, (time, _)) in clk.iter().enumerate().skip(1) {
        let expected = index as f64 * PERIOD;
        assert!(
            (time - expected).abs() < 2.0e-20,
            "clock edge {index} must land on its own tick, {time:.16e} s against \
             {expected:.16e} s"
        );
    }
    for (index, (time, _)) in fromx.iter().enumerate().skip(1) {
        let expected = index as f64 * PERIOD + DELAY;
        assert!(
            (time - expected).abs() < 2.0e-20,
            "code-model edge {index} must land a whole declared delay after an exact \
             clock tick, {time:.16e} s against {expected:.16e} s"
        );
    }

    // The XSPICE-to-HDL half: each rising output edge wakes the divider, and
    // its `#1` lands one tick after the tick that wake was dated at. The
    // inverter's own initial level is one of those edges — the model reports it
    // at time zero, which is on the grid, and the divider reacts to it — so it
    // is counted here even though the timing loop above skipped it.
    let rising: Vec<f64> = fromx
        .iter()
        .filter(|(_, state)| state.as_str() == "One")
        .map(|(time, _)| *time)
        .collect();
    let reactions = digital_points(&result, "qdiv");
    assert!(
        rising.len() >= 3,
        "the fixture needs several code-model wakes: {fromx:?}"
    );
    assert_eq!(
        reactions.len(),
        rising.len() + 1,
        "one reaction per wake, plus the initial level: {reactions:?} against {rising:?}"
    );
    for (index, (wake, (reaction, _))) in rising.iter().zip(reactions.iter().skip(1)).enumerate() {
        let dated = nearest_picosecond_ticks(*wake);
        let expected = picosecond_tick_seconds(dated + 1);
        assert!(
            (reaction - expected).abs() < 2.0e-20,
            "reaction {index} to a wake at {wake:.16e} s must fire one tick after tick \
             {dated}, at {expected:.16e} s, saw {reaction:.16e} s"
        );
    }
}

//=============================================================================
// 5 — a schedule the stepper can never catch up with is bounded, by name
//=============================================================================

/// A module whose discrete half re-arms itself every femtosecond forever, and
/// samples the analog solution each time without driving anything back.
///
/// `#0.001` on a `1ps/1fs` timescale is one unit of the declared *precision*:
/// a free-running one-femtosecond process, a decade below the ten-femtosecond
/// minimum step a millisecond run leaves the solver (ngspice's `delmin` is
/// `delmax * 1e-11`, `delmax` no longer than `tstop`). Every activation is a mandatory analog
/// timepoint and the next one is issued from it, so the run advances one
/// femtosecond per accepted point — 1e9 accepted points per microsecond of
/// simulated time — and reaches no useful `tstop` at any wall-clock budget.
///
/// The counter is deliberately internal. A boundary net that moved on every
/// accepted point would instead trip the interleave guard, which reads a net
/// that flips as fast as the solver samples it as a zero-delay feedback loop;
/// what is being pinned here is the *schedule*, with the analog boundary
/// entirely quiet. It reads `V(p, n)` at each activation, because a schedule
/// that reads nothing of the analog solution and drives nothing into it runs
/// inside the steps that contain it and owes the stepper no point at all: only
/// an activation the analog side can see is landed on.
///
/// It starts at time zero. Its first activation, a femtosecond in, is landed
/// on the floor (see
/// [`an_activation_inside_the_floor_after_the_origin_lands_on_the_floor`]),
/// and from there the schedule holds the stepper as it would from any point.
const FEMTOSECOND_FREE_RUNNING: &str = r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module femtosecond_free_running(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    integer ticks;
    initial begin q = 1'b0; ticks = 0; end
    always #0.001 ticks = ticks + (V(p, n) > 1.0);
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// A module that samples the solution `samples` times, `period_fs`
/// femtoseconds apart from `start_fs` in, and prints each reading beside the
/// instant it is due at.
fn ramp_sampling_cadence(start_fs: u64, period_fs: u64, samples: u64) -> String {
    let start = start_fs as f64 * 1.0e-3;
    let period = period_fs as f64 * 1.0e-3;
    format!(
        r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module ramp_sampling_cadence(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    initial q = 1'b0;
    initial begin
        #{start};
        repeat ({samples}) begin
            $display("%.17e %.17e", $abstime, V(p, n));
            #{period};
        end
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#
    )
}

/// The solver's floor under the 1 ms run [`run_ramp_cadence`] makes:
/// `delmin = 1e-11 * tmax`, restated because the floor is not observable from
/// a result.
const RAMP_CADENCE_FLOOR: f64 = 1.0e-14;

/// Run [`ramp_sampling_cadence`] beside `p`, a 1 V/ns ramp, so a reading
/// names the instant it was taken at, under a 1 ms run. Return the accepted
/// points through the last sample, each sample's instant, and what each
/// sample printed: the instant it read and the value.
fn run_ramp_cadence(
    start_fs: u64,
    period_fs: u64,
    samples: u64,
) -> (Vec<f64>, Vec<f64>, Vec<(f64, f64)>) {
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;
    let model = ModelFile::new(
        "ramp_sampling_cadence",
        &ramp_sampling_cadence(start_fs, period_fs, samples),
    );
    let deck = format!(
        "* a ramp sampled by a femtosecond cadence\n\
         x1 p 0 q ramp_sampling_cadence\n\
         vp p 0 PWL(0 0 2n 2)\n\
         rq q 0 10k\n\
         .va \"{}\" ramp_sampling_cadence\n\
         .tran 1e-4 {TSTOP:e} 0 {MAX_STEP:e}\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let collector = std::sync::Arc::new(rspice_core::config::HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let result = Engine::new(config)
        .run_tran(&netlist, TSTOP, MAX_STEP)
        .expect("the deck runs");
    let femtoseconds = TimeResolution::new(-15).expect("a femtosecond resolution is declarable");
    let due: Vec<f64> = (0..samples)
        .map(|sample| {
            femtoseconds
                .ticks_to_seconds(start_fs + period_fs * sample)
                .expect("a femtosecond tick")
        })
        .collect();
    let last = *due.last().expect("samples are due");
    let window = result
        .time
        .iter()
        .copied()
        .filter(|time| *time <= last)
        .collect();
    let readings = collector
        .take()
        .into_iter()
        .map(|record| {
            let mut fields = record.text.split_whitespace().map(|field| {
                field
                    .parse::<f64>()
                    .unwrap_or_else(|_| panic!("a printed number: {}", record.text))
            });
            let at = fields.next().expect("the instant");
            let value = fields.next().expect("the reading");
            (at, value)
        })
        .collect();
    (window, due, readings)
}

/// The points a ramp cadence is accepted at through its last sample, derived
/// from the stepper's rules: the origin; each sample at its own instant, or
/// on the floor if it is due inside the floor of the origin; and one point a
/// floor after a sample whose successor is two floors away or more. The step
/// from a landing restarts at a tenth of the step it interrupted, raised to
/// the floor. `fit_model_interval` counts the intervals a gap holds as its
/// quotient by the floor, rounded down: a gap holding one is taken in one
/// step, and one holding two is left a floor short, for the step after.
fn ramp_cadence_grid(due: &[f64]) -> Vec<f64> {
    let mut grid = vec![0.0];
    for (index, &at) in due.iter().enumerate() {
        let landed = at.max(RAMP_CADENCE_FLOOR);
        grid.push(landed);
        if due
            .get(index + 1)
            .is_some_and(|next| ((next - landed) / RAMP_CADENCE_FLOOR).floor() >= 2.0)
        {
            grid.push(landed + RAMP_CADENCE_FLOOR);
        }
    }
    grid
}

/// Assert a ramp cadence was accepted at [`ramp_cadence_grid`]'s points, and
/// that each sample kept its own tick and read the ramp at its point.
fn assert_ramp_cadence(
    label: &str,
    (window, due, readings): (Vec<f64>, Vec<f64>, Vec<(f64, f64)>),
) {
    // The ramp's slope, from `PWL(0 0 2n 2)`.
    const SLOPE: f64 = 1.0e9;
    let grid = ramp_cadence_grid(&due);
    assert_eq!(
        window.len(),
        grid.len(),
        "{label}: the points through the last sample are {window:?}, against {grid:?}"
    );
    for (point, expected) in window.iter().zip(&grid) {
        assert!(
            (point - expected).abs() <= 4.0 * f64::EPSILON * expected,
            "{label}: a point at {point:e}s where {expected:e}s is due, in {window:?}"
        );
    }
    assert_eq!(
        readings.len(),
        due.len(),
        "{label}: one line per sample: {readings:?}"
    );
    for (index, (&(at, value), &due)) in readings.iter().zip(&due).enumerate() {
        assert_eq!(
            at.to_bits(),
            due.to_bits(),
            "{label}: sample {index} keeps its own tick, {due:e}s, and read {at:e}s"
        );
        let point = due.max(RAMP_CADENCE_FLOOR);
        assert!(
            window
                .iter()
                .any(|time| (time - point).abs() <= 4.0 * f64::EPSILON * point),
            "{label}: sample {index} has a point at {point:e}s: {window:?}"
        );
        // The source interpolates its ramp with a few roundings of its own.
        let expected = SLOPE * point;
        assert!(
            (value - expected).abs() <= 8.0 * f64::EPSILON * expected,
            "{label}: sample {index} must read the solution at {point:e}s, {expected:e} V, and \
             read {value:e} V"
        );
    }
}

/// **Property 4, case e.** An activation less than one floor after the
/// origin is landed on the floor, and the first step no longer runs over it.
///
/// A millisecond run puts the solver's floor at ten femtoseconds, and the
/// first sample is due six femtoseconds in. After any other point an
/// activation that close is landed on the floor; at the origin it was not,
/// because the runtime breakpoint list hides everything within its merge
/// tolerance of time zero and the fold that lands an activation dropped one
/// inside the floor. The first step ran its whole 20 ps over this sample and
/// the three after it, and each read the solution at 20 ps.
///
/// The first sample now runs at the floor and reads the solution there. Each
/// later one is due fifteen femtoseconds after the one before, less than two
/// floors, so the stepper reaches it in one step at its own instant and the
/// sample reads the solution there. Through the last sample the run accepts
/// the origin, the floor and one point per later sample: five points.
#[test]
fn an_activation_inside_the_floor_after_the_origin_lands_on_the_floor() {
    let run = run_ramp_cadence(6, 15, 4);
    assert_eq!(
        run.0.len(),
        5,
        "five points through the last sample: {:?}",
        run.0
    );
    assert_ramp_cadence("6 fs, then every 15 fs", run);
}

/// **Property 4, case f.** A sample two floors after a landing is a point at
/// its own instant and reads the solution there.
///
/// The step from a landing restarts at one floor, so with the next sample two
/// floors away it ends a floor short of it, at a point of its own. The
/// acceptance used to take any breakpoint within the merge tolerance, ten
/// floors, ahead of that point as reached, and relabelled the point with the
/// breakpoint's time. Integrated to 30 fs, the point was called 40 fs, and the
/// sample due there read the ramp at 30 fs: 3e-5 V for 4e-5 V. A breakpoint
/// is reached now only less than one floor ahead, where no step can end, and
/// one further ahead is the next step's target.
///
/// Two cadences 20 fs apart under a 1 ms run (floor 10 fs). One starts at
/// 20 fs. The gaps measure 2e-14, 1.9999999999999997e-14 and 2e-14, so
/// seven points are accepted through the last sample: the origin, four
/// samples, and a point a floor after the first and third. The other starts at 6 fs, which the
/// origin lands on the floor, and is accepted at the origin, 10, 26, 36,
/// 46 and 66 fs. Its 46 fs sample is the one that read the ramp at 36 fs.
#[test]
fn a_sample_two_floors_after_a_landing_reads_the_solution_at_its_own_instant() {
    let from_twenty = run_ramp_cadence(20, 20, 4);
    assert_eq!(from_twenty.0.len(), 7, "{:?}", from_twenty.0);
    assert_ramp_cadence("20 fs, then every 20 fs", from_twenty);
    let from_six = run_ramp_cadence(6, 20, 4);
    assert_eq!(from_six.0.len(), 6, "{:?}", from_six.0);
    assert_ramp_cadence("6 fs, then every 20 fs", from_six);
}

/// The same cadence, interrupted: a run of femtosecond activations the solver
/// cannot resolve, then one picosecond gap it can, for `cycles` cycles from
/// time zero.
///
/// The gap is a hundred times the ten-femtosecond minimum, so the run advances
/// a picosecond per cycle and reaches any horizon. Nothing here is
/// pathological, and the interesting part is that the analog side spends every
/// accepted point well under the floor-`dt` livelock detector's `64 * delmin`
/// ceiling while doing so.
///
/// The run length is a parameter because one sub-resolution edge per cycle
/// proves too little: the counter leaves zero for at most one point, which no
/// assertion about the run's *outcome* can see. A run of them is a stretch of
/// digital time the analog side crosses one minimum step at a time — the
/// breakpoint tolerance is ten minimum steps, so ten of these ticks are
/// consumed per accepted point — and the count climbs one point per step
/// before falling back to zero at the gap. The deck is then sized so that the
/// total across the analysis is well past the refusal threshold, which is
/// what makes reaching `tstop` a statement about the reset: without it these
/// same points would end the run.
fn interrupted_femtosecond_cadence(sub_minimum_run: usize, cycles: usize) -> String {
    // Each activation samples the solution, as [`FEMTOSECOND_FREE_RUNNING`]'s
    // does, so each is one the stepper lands on.
    let ticks = "        #0.001 ticks = ticks + (V(p, n) > 1.0);\n".repeat(sub_minimum_run);
    format!(
        r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module interrupted_femtosecond_cadence(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    integer ticks;
    initial begin q = 1'b0; ticks = 0; end
    initial repeat ({cycles}) begin
{ticks}        #1 ticks = ticks + 1;
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#
    )
}

/// A femtosecond schedule beside an analog side that is not the subject.
///
/// The solver's minimum is `1e-11` of its step ceiling (`delmin = 1e-11 *
/// tmax`), and the ceiling is the maximum timestep or `tstop`, whichever is
/// shorter, so a femtosecond schedule comes near it only in a run longer than
/// about a tenth of a millisecond. These fixtures run a millisecond under a
/// millisecond maximum step, which puts the minimum at ten femtoseconds. A
/// schedule that has to reach `tstop` stops after the stretch its case is
/// about, and the rest of the millisecond is a few long steps.
fn free_running_deck(model: &ModelFile, module: &str, tstop: f64, max_step: f64) -> String {
    format!(
        "* a free-running digital schedule beside a quiet analog boundary\n\
         x1 p 0 q {module}\n\
         rp p 0 1meg\n\
         rq q 0 10k\n\
         .va \"{}\" {module}\n\
         .tran {:e} {tstop:e} 0 {max_step:e}\n\
         .end\n",
        model.deck_path(),
        tstop / 10.0,
    )
}

/// A nanosecond schedule, so a deck can hold two mixed instances that schedule
/// orders of magnitude apart.
const NANOSECOND_FREE_RUNNING: &str = r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module nanosecond_free_running(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    integer ticks;
    initial begin q = 1'b0; ticks = 0; end
    always #1 ticks = ticks + 1;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// **Property 5, case a.** A schedule finer than the solver's minimum that
/// never widens is refused, and the refusal names the module that holds the
/// stepper instead of blaming the circuit.
///
/// Before this bound the same deck failed after 64 accepted points as
/// `the circuit is numerically ill-conditioned at this operating point` — the
/// floor-`dt` livelock detector, whose ceiling is 64 `delmin` and therefore
/// covers every picosecond-scale digital cadence under a millisecond maximum
/// step. Nothing about this circuit is ill-conditioned: one resistor and one
/// quiet boundary net. The module's schedule is the fact, and the diagnostic
/// has to carry it — the instance, the floor it is under, how many points in a
/// row it has held, the maximum timestep that floor is derived from, and what
/// reaching `tstop` would cost at that rate.
///
/// See [`free_running_deck`] for the millisecond run that puts the solver's
/// minimum at ten femtoseconds: under a shorter one this guard is not
/// reachable at all.
#[test]
fn a_free_running_sub_minimum_schedule_is_refused_by_naming_the_module_that_holds_the_stepper() {
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;

    let model = ModelFile::new("femtosecond_free_running", FEMTOSECOND_FREE_RUNNING);
    let error = error_for(
        &free_running_deck(&model, "femtosecond_free_running", TSTOP, MAX_STEP),
        TSTOP,
        MAX_STEP,
    );
    let lowered = error.to_lowercase();
    assert!(
        lowered.contains("instance 'x1'"),
        "the module that owns the schedule must be named: {error}"
    );
    assert!(
        lowered.contains("16384"),
        "the count that ended the run is the evidence and must be reported: {error}"
    );
    assert!(
        lowered.contains("1.000e-14"),
        "the solver minimum the schedule is under must be reported: {error}"
    );
    assert!(
        lowered.contains("at or closer together"),
        "a schedule exactly at the minimum is counted too, and the wording must admit it: {error}"
    );
    assert!(
        lowered.contains("tmax=1.000e-3"),
        "the maximum timestep the minimum is derived from is the first lever: {error}"
    );
    assert!(
        lowered.contains("at least"),
        "the remaining-point count is a lower bound, because a snapped point realizes one \
         tick rather than one minimum step: {error}"
    );
    assert!(
        !lowered.contains("ill-conditioned"),
        "the circuit is not the subject of this refusal: {error}"
    );
}

/// **Property 5, case b.** A resolvable interval in the schedule keeps the run
/// alive, and a cadence with sub-resolution edges in it is not a trapped
/// controller.
///
/// The base refused this deck's ancestor as `numerically ill-conditioned`:
/// every accepted point sat under the floor-`dt` livelock detector's
/// `64 * delmin` ceiling — 640 fs when the requested maximum step is a
/// millisecond — so the streak reached the restart limit twice and ended the
/// run. It is not ill-conditioned: the picosecond gaps are intervals the
/// solver takes, which is exactly what both counts here have to see.
///
/// The module emits a *run* of `SUB_MINIMUM_RUN` femtosecond activations
/// before each of those gaps, which is what makes the reset observable from
/// the outside. Each run drives the sub-minimum count up to nearly its own
/// length and each gap drops it back to zero; the deck is sized so that the
/// analysis as a whole produces several times the 16384 points the refusal
/// needs. Reaching `tstop` therefore says the count restarted — with the
/// count accumulating instead, these same points would end the run — which is
/// what the one-edge-per-cycle ancestor could not say: its count left zero for
/// a single point and no outcome of the run depended on it.
///
/// See [`free_running_deck`] for the millisecond run this configuration
/// needs. The cadence fills the first 1.5 ns.
#[test]
fn a_resolvable_interval_keeps_an_interrupted_sub_minimum_cadence_running() {
    // One cycle is `SUB_MINIMUM_RUN` femtoseconds of unresolvable schedule
    // plus one picosecond of resolvable gap. The analog side crosses the
    // femtosecond part one minimum step at a time, so each cycle costs about
    // twenty-five counted points and the window below holds enough cycles
    // for roughly thirty thousand of them, against a 16384-point refusal.
    const SUB_MINIMUM_RUN: usize = 256;
    const WINDOW: f64 = 1.5e-9;
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;
    // `delmin = 1e-11 * tmax`, restated because the controller's floor is not
    // observable from a result.
    const SOLVER_FLOOR: f64 = MAX_STEP * 1.0e-11;
    let cycles = (WINDOW / (SUB_MINIMUM_RUN as f64 * 1.0e-15 + 1.0e-12)).floor() as usize;

    let model = ModelFile::new(
        "interrupted_femtosecond_cadence",
        &interrupted_femtosecond_cadence(SUB_MINIMUM_RUN, cycles),
    );
    let result = run(
        &free_running_deck(&model, "interrupted_femtosecond_cadence", TSTOP, MAX_STEP),
        TSTOP,
        MAX_STEP,
    );
    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= TSTOP - 1.0e-15,
        "the run must reach tstop {TSTOP:e}s, it stopped at {last:e}s"
    );
    // How many counted points the run must have produced. Each femtosecond
    // run is a stretch of digital time the analog side can only cross one
    // minimum step at a time, and every one of those steps is a point the
    // schedule paced and the clock did not advance past the floor at — which
    // is exactly what the counter counts.
    let counted = cycles * (SUB_MINIMUM_RUN as f64 * 1.0e-15 / SOLVER_FLOOR).floor() as usize;
    assert!(
        counted > 16384,
        "the fixture must produce more sub-minimum points ({counted}) than the refusal \
         threshold, or reaching tstop says nothing about the count restarting"
    );
    // And the arithmetic above has to agree with the run: every one of those
    // steps is an accepted point, so a run that finished with fewer points
    // than that crossed the femtosecond stretches some other way and proves
    // nothing about the count.
    assert!(
        result.time.len() >= counted,
        "every minimum step of a femtosecond stretch is an accepted point, saw {} for \
         {counted} sub-minimum activations",
        result.time.len()
    );
}

/// **Property 5, case d.** Two mixed instances share one process queue, and
/// the refusal still names the one whose schedule is holding the stepper.
///
/// Enrolling collapses every instance's queue into the circuit's single
/// coordinator, so "the earliest activation" stops being attributable by
/// asking the hosts — an enrolled host answers `None`. Before the coordinator
/// reported the owning process, a deck with two mixed modules was refused
/// without a name at all, which is the one case where naming matters most:
/// with one module there is nothing to choose between.
#[test]
fn a_sub_minimum_schedule_is_attributed_among_several_mixed_instances() {
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;

    let fast = ModelFile::new("femtosecond_free_running", FEMTOSECOND_FREE_RUNNING);
    let slow = ModelFile::new("nanosecond_free_running", NANOSECOND_FREE_RUNNING);
    let deck = format!(
        "* two mixed instances, one scheduling below the solver's minimum\n\
         x1 p 0 q femtosecond_free_running\n\
         x2 r 0 s nanosecond_free_running\n\
         rp p 0 1meg\n\
         rq q 0 10k\n\
         rr r 0 1meg\n\
         rs s 0 10k\n\
         .va \"{}\" femtosecond_free_running\n\
         .va \"{}\" nanosecond_free_running\n\
         .tran 1n {TSTOP:e} 0 {MAX_STEP:e}\n\
         .end\n",
        fast.deck_path(),
        slow.deck_path()
    );

    let error = error_for(&deck, TSTOP, MAX_STEP);
    let lowered = error.to_lowercase();
    assert!(
        lowered.contains("instance 'x1'"),
        "the femtosecond instance is the one holding the stepper: {error}"
    );
    assert!(
        !lowered.contains("'x2'"),
        "the nanosecond instance schedules a hundred thousand minimum steps away and is \
         not the subject: {error}"
    );
}

/// A module that does nothing but arm a code-model ring at 1 ns and, given a
/// `disarm` delay in nanoseconds, disarm it that long after.
///
/// Digital-only and quiet after those activations: its whole job is to put an
/// HDL event net in the deck for a code model to read, which is what couples
/// the two event domains, and to give the ring below a starting edge. A gate's
/// first output is emitted with zero delay (XSPICE dates it at time zero), so
/// a ring armed at time zero would be a delta-cycle loop rather than a
/// schedule; one ns of quiet analog time first is what makes it a schedule.
/// Disarmed, the gate copies its own output and the ring stops, so a run that
/// has to reach `tstop` holds the ring to the stretch its case is about.
fn ring_enable(disarm: Option<&str>) -> String {
    let disarm = disarm.map_or_else(String::new, |delay| format!(" #{delay} en = 1'b0;"));
    format!(
        "`timescale 1ns/1fs\nmodule ring_enable(en); output en; reg en; \
         initial begin en = 1'b0; #1 en = 1'b1;{disarm} end endmodule\n"
    )
}

/// A code-model ring at the tightest cadence XSPICE permits, beside a quiet
/// analog circuit.
///
/// `d_xor` with one input tied to its own output is a one-gate oscillator: once
/// `en` is high the output is the inverse of the net it drives, so every event
/// it publishes schedules the next one a propagation delay later, for as long
/// as the analysis runs. That delay is the *smallest an XSPICE code model can
/// ask for*: `rise_delay`/`fall_delay` are clamped to ngspice's official lower
/// limit of 1 ps (`OFFICIAL_DIGITAL_DELAY_MIN`), so a picosecond is the finest
/// schedule this path can produce at all.
///
/// Which makes the `.tran` line the other half of the fixture. A schedule is
/// under the solver's minimum step only when that minimum is coarser than it,
/// and the minimum is `1e-11 * tmax`, `tmax` no longer than `tstop` — so a
/// one-second run under a one-second maximum timestep is what puts a 1 ps
/// cadence a tenth of a step wide. That is the same shape
/// [`free_running_deck`] documents for the mixed fixtures; it is the region
/// the sub-minimum activation bound exists to end.
///
/// `delay` spells the cadence in the model card's own units, so the same deck
/// serves a schedule well under the resulting minimum (`1p`) and one exactly
/// at it (`10p` under a one-second maximum step).
fn code_model_ring_deck(enable: &ModelFile, delay: &str, tstop: f64, max_step: f64) -> String {
    format!(
        "* a code-model ring at the official gate-delay floor, coupled to a mixed module\n\
         xenable en ring_enable\n\
         aring [en rb] rb ringxor\n\
         .model ringxor d_xor (rise_delay={delay} fall_delay={delay})\n\
         rload load 0 1k\n\
         cload load 0 10p\n\
         .va \"{}\" ring_enable\n\
         .tran {:e} {tstop:e} 0 {max_step:e}\n\
         .end\n",
        enable.deck_path(),
        tstop / 10.0,
    )
}

/// `delmin = 1e-11 * tmax` for the one-second runs below, restated because the
/// controller's floor is not observable from a result.
const RING_SOLVER_FLOOR: f64 = 1.0e-11;

/// The instant [`RING_ENABLE`]'s single `` #1 `` arms the ring at, under its
/// `` `timescale 1ns/1ps ``, and therefore the origin of the floor grid every
/// landing after it stands on.
const RING_ARMED_AT: f64 = 1.0e-9;

/// **Property 5, case e.** A coupled code-model schedule finer than the
/// solver's minimum step is landed like any other, and what bounds a ring that
/// never widens is the schedule bound — naming the code model.
///
/// The sub-minimum activation bound classifies a shared code-model event
/// alongside a mixed one — `CircuitData::veriloga_scheduled_activation` folds
/// the XSPICE queue whenever the deck has coupled event nets, and names the
/// code-model instance the kernel says queued it — because
/// `accepted_veriloga_event_time` lands both on the same contract and a run
/// pinned at the floor by one is the same fact about the same stepper.
///
/// Reaching that classification took carrying one rule across the two kernels.
/// `landed_veriloga_event_time` coalesces an activation inside the floor onto
/// `accepted + hard_min` deliberately — there is no analog instant between the
/// accepted point and it — which steps the solver *past* it, and the coupled
/// Active participant used to refuse any queued XSPICE event earlier than the
/// physical time its wave opened at, with no reachability tolerance at all. So
/// the first event this ring schedules, one picosecond after the enable and a
/// tenth of the ten-picosecond minimum this `.tran` line leaves the solver,
/// ended the run at the *second* accepted point:
/// `missed XSPICE breakpoint at 1.0010000000000002e-9s before shared Active
/// work at 1.0100000000000000e-9s`. The mixed half had the rule already
/// (`SharedDigitalRuntime::activation_was_reachable`); the coupled participant
/// now states it for the code-model queue against the same floor
/// (`XspiceDigitalParticipant::event_was_reachable`).
///
/// What is left is the fact about the deck, and it is not a defect: a gate
/// whose output feeds its own input at ngspice's clamped 1 ps minimum asks for
/// another activation from every point the solver lands, so progress is pinned
/// at the floor for the rest of the interval. Sixteen thousand consecutive
/// points of it is the bound, and the run before it is what the count proves.
#[test]
fn a_coupled_code_model_ring_inside_the_floor_is_bounded_as_the_code_model_it_is() {
    const TSTOP: f64 = 1.0;
    const MAX_STEP: f64 = TSTOP;

    let enable = ModelFile::new("ring_enable", &ring_enable(None));
    let error = error_for(
        &code_model_ring_deck(&enable, "1p", TSTOP, MAX_STEP),
        TSTOP,
        MAX_STEP,
    );
    let lowered = error.to_lowercase();
    assert!(
        !lowered.contains("missed xspice breakpoint"),
        "an activation the stepper had no legal interval to is landed, not refused: {error}"
    );
    assert!(
        !lowered.contains("ill-conditioned"),
        "and the livelock detector stands aside from a schedule-paced point: {error}"
    );
    assert!(
        lowered.contains("xspice code-model instance 'aring'"),
        "the bound must name the code model that holds the stepper, as the kind of thing it \
         is rather than as a Verilog-A module: {error}"
    );
    assert!(
        lowered.contains("at or closer together than the transient solver's minimum timestep"),
        "and it must be the sub-minimum activation bound that ends the run: {error}"
    );

    let count = error
        .split("has scheduled ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|word| word.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("no consecutive-activation count in {error}"));
    assert!(
        count >= 1024,
        "the run has to reach the bound's own reporting length to be bounded by it, not end \
         at the second accepted point: {count} consecutive activations"
    );
    let held_near = error
        .split("near t=")
        .nth(1)
        .and_then(|rest| rest.split('s').next())
        .and_then(|number| number.trim().parse::<f64>().ok())
        .unwrap_or_else(|| panic!("no held-at time in {error}"));
    assert!(
        held_near > RING_ARMED_AT + 1024.0 * RING_SOLVER_FLOOR,
        "and the clock has to have advanced through those points rather than stopped at the \
         {:e}s wave the participant used to refuse: held at {held_near:e}s",
        RING_ARMED_AT + RING_SOLVER_FLOOR
    );
}

/// Assert that the trace records the ring's own schedule up to `window`, that
/// the analog points it was delivered at there stand on the floor grid, and
/// that the run reached `tstop`.
///
/// Two clocks, one claim each. The code model keeps its own times and its own
/// ordering, and a waveform records an event at the instant it happened
/// (a4108d405), so after the enable the trace holds every publication of the
/// gate at `armed + k * delay`, alternating, with none missing. The analog
/// side owes that schedule a timepoint at or after each event, and
/// `landed_veriloga_event_time` lands a run of sub-floor activations on
/// `origin + k * hard_min` with the enable as the origin, so every accepted
/// point between the enable and the end of the ring's stretch is on that grid.
/// Past `window` the ring is disarmed, and the gate's evaluation of the disarm
/// publishes once more as it stops, a delay after the disarm rather than on
/// the ring's schedule; neither claim reaches past it.
fn assert_ring_schedule_and_landing(
    result: &TransientResult,
    (window, tstop): (f64, f64),
    delay: f64,
    publications: usize,
) {
    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= tstop - RING_SOLVER_FLOOR,
        "the run must reach tstop {tstop:e}s, it stopped at {last:e}s"
    );
    let ring: Vec<(f64, String)> = digital_points(result, "rb")
        .into_iter()
        .filter(|(time, _)| *time > RING_ARMED_AT && *time <= window)
        .collect();
    println!("{} ring publications after the enable", ring.len());
    assert!(
        ring.len() >= publications,
        "the ring must publish {publications} times between the enable and {window:e}s, \
         saw {ring:?}"
    );
    for (index, (time, state)) in ring.iter().enumerate() {
        let expected = RING_ARMED_AT + (index + 1) as f64 * delay;
        assert!(
            (time - expected).abs() <= RING_SOLVER_FLOOR * 1.0e-6,
            "ring publication {index} is recorded at {time:e}s, not at the gate's own instant \
             {expected:e}s: {ring:?}"
        );
        let toggled = if index % 2 == 0 { "One" } else { "Zero" };
        assert_eq!(
            state, toggled,
            "ring publication {index} must invert the one before it: {ring:?}"
        );
    }
    let landed: Vec<f64> = result
        .time
        .iter()
        .copied()
        .filter(|time| *time > RING_ARMED_AT && *time <= window)
        .collect();
    for time in &landed {
        let steps = ((time - RING_ARMED_AT) / RING_SOLVER_FLOOR).round();
        assert!(
            steps >= 1.0
                && (time - (RING_ARMED_AT + steps * RING_SOLVER_FLOOR)).abs()
                    <= RING_SOLVER_FLOOR * 1.0e-6,
            "accepted point {time:e}s is not on the floor grid the landing contract places the \
             schedule on ({RING_ARMED_AT:e}s + k x {RING_SOLVER_FLOOR:e}s): {landed:?}"
        );
    }
}

/// **Property 5, case f.** The events of a schedule inside the floor are
/// delivered at the timepoints the landing contract coalesces them onto,
/// recorded at their own instants, and the run finishes.
///
/// The same ring as case e, disarmed 50.5 ps after it starts (between two of
/// its publications), so a floor march crosses its stretch and the delivery is
/// readable from the trace instead of inferred from a count, and nothing else
/// drives `rb`: every value in it is one the code model published inside a
/// wave the stepper opened. The rest of the second is quiet.
///
/// Ten picosecond activations fall inside each ten-picosecond step, and
/// coalescing is what the landing contract does with them on the analog side:
/// they are drained in queue order at the one analog timepoint and the gate
/// re-evaluates after each, so the accepted grid is the floor grid, a point
/// every ten picoseconds through the ring's stretch. The digital
/// side keeps every one of them: each publication is recorded at the
/// picosecond it happened at, not at the analog point that delivered it, so
/// the trace holds the full one-picosecond oscillation.
#[test]
fn a_coupled_code_model_schedule_inside_the_floor_is_delivered_at_the_landed_points() {
    const WINDOW: f64 = 1.05e-9;
    const TSTOP: f64 = 1.0;
    const MAX_STEP: f64 = TSTOP;

    let enable = ModelFile::new("ring_enable", &ring_enable(Some("0.0505")));
    let deck = code_model_ring_deck(&enable, "1p", TSTOP, MAX_STEP);
    let result = run(&deck, TSTOP, MAX_STEP);
    pin_fixture("hardening_ring_1p", &result);
    assert_ring_schedule_and_landing(&result, (WINDOW, TSTOP), 1.0e-12, 49);
}

/// **Property 5, case g.** A cadence exactly at the solver's minimum step runs
/// too, which it could not while the coupled guard measured an ulp.
///
/// Ten picoseconds is precisely the minimum a one-second run under a
/// one-second maximum timestep leaves this deck, so nothing here is finer than
/// the analog resolution — and
/// yet the request measures under it: `(1e-9 + 1e-11) - 1e-9` is
/// `9.99999999999996547e-12`, a hair below the floor, for every accepted point
/// in the decade. The code model's next event is its own running sum of those
/// additions while the stepper's landing is a grid point `origin + k * floor`,
/// and after a few steps the two stand an ulp apart in whichever direction the
/// rounding fell. Measured on the guard that refused it: the wave opened at
/// `1.0500000000000001e-9`s with the event due at `1.0499999999999999e-9`s —
/// two ulps of "missed breakpoint" on a schedule the solver was tracking
/// exactly. The reachability rule answers it without an epsilon of its own: an
/// interval that measures under one floor had no analog instant in it, whether
/// it is a tenth of a floor or a hair under one.
///
/// One activation per step, so every landed point carries one and the grid is
/// legible: five toggles across the fifty picoseconds after the enable, which
/// disarms the ring at its sixth publication, 60 ps after it starts and on the
/// floor grid. Each lands at a point of its own and is recorded at its own
/// instant, as the landing contract asks.
#[test]
fn a_coupled_code_model_cadence_exactly_at_the_solver_floor_runs() {
    const WINDOW: f64 = 1.05e-9;
    const TSTOP: f64 = 1.0;
    const MAX_STEP: f64 = TSTOP;

    let enable = ModelFile::new("ring_enable", &ring_enable(Some("0.06")));
    let deck = code_model_ring_deck(&enable, "10p", TSTOP, MAX_STEP);
    let result = run(&deck, TSTOP, MAX_STEP);
    pin_fixture("hardening_ring_10p", &result);
    assert_ring_schedule_and_landing(&result, (WINDOW, TSTOP), 1.0e-11, 5);
}

//=============================================================================
// 6 — a clock on the boundary is a schedule, not a loop
//=============================================================================

/// A clock whose toggles cross a D/A bridge, at a cadence the caller chooses
/// in units of the solver's minimum step.
///
/// The declared precision is a femtosecond, so `delay_ps` spells a cadence
/// anywhere from a tenth of the ten-femtosecond minimum a millisecond run
/// leaves the solver up to many times it. Nothing else in the module touches
/// the boundary and the analog half is one linear resistor: every movement of
/// `q` is the schedule's, which is what makes the refusals below attributable.
/// Given a count of `toggles`, the clock stops after them, so a run that has
/// to reach `tstop` spends the rest of it in a few long steps. It starts at
/// time zero.
fn toggling_clock_source(delay_ps: &str, toggles: Option<usize>) -> String {
    let clock = toggles.map_or_else(
        || format!("initial forever #{delay_ps} q = ~q;"),
        |toggles| format!("initial repeat ({toggles}) #{delay_ps} q = ~q;"),
    );
    format!(
        r#"
`timescale 1ps/1fs
`include "disciplines.vams"
module toggling_clock(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    initial q = 1'b0;
    {clock}
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#
    )
}

/// Run a toggling-clock deck at one cadence, or return the refusal.
fn toggling_clock_run(
    (delay_ps, toggles): (&str, Option<usize>),
    tstop: f64,
    max_step: f64,
) -> Result<TransientResult, String> {
    let model = ModelFile::new("toggling_clock", &toggling_clock_source(delay_ps, toggles));
    let deck = free_running_deck(&model, "toggling_clock", tstop, max_step);
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, max_step)
        .map_err(|error| error.to_string())
}

/// Assert a finished run crossed the flip ceiling with the boundary moving at
/// essentially every accepted point, which is what makes it the case the
/// ceiling used to refuse.
fn assert_boundary_moved_past_the_flip_ceiling(result: &TransientResult, tstop: f64) {
    let last = result.time.last().copied().unwrap_or(0.0);
    assert!(
        last >= tstop - 1.0e-15,
        "the run must reach tstop {tstop:e}s, it stopped at {last:e}s"
    );
    assert!(
        result.time.len() > 128,
        "the run must accept more timepoints than the 128-point flip ceiling, saw {}",
        result.time.len()
    );
    let transitions = digital_points(result, "q");
    assert!(
        transitions.len() > 128,
        "and the boundary must have moved at more of them than the ceiling, or the case \
         never reaches the guard at all: {} transitions",
        transitions.len()
    );
}

/// **Property 6, case a.** A clock whose period is a few minimum steps moves
/// its D/A bridge at every accepted timepoint, and that is a schedule rather
/// than a zero-delay loop.
///
/// The interleave used to refuse this deck at its 129th accepted point as
/// `the analog/digital boundary moved on 128 consecutive accepted timepoints`,
/// naming a zero-delay loop and asking for a delay, a `connectrules`
/// transition time or analog hysteresis — with the analog half a single
/// resistor that takes no part in any of it. The cause is the step controller:
/// the step after a landed activation restarts at a tenth of the gap to the
/// next one and the floor clamps it back up, so at this cadence the stepper
/// lands on every tick and on nothing else, and the boundary moves at every
/// point it accepts. There is nothing wrong with the deck — twenty femtoseconds
/// per point crosses five picoseconds in two hundred and fifty of them.
#[test]
fn a_toggling_boundary_clock_is_not_refused_as_a_zero_delay_loop() {
    // Two minimum steps per toggle (`delmin = 1e-11 * tmax` = 10 fs here), for
    // the five picoseconds of toggles that crossing takes at that rate.
    const WINDOW: f64 = 5.0e-12;
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;
    let toggles = (WINDOW / 20.0e-15).round() as usize;

    let result = toggling_clock_run(("0.02", Some(toggles)), TSTOP, MAX_STEP)
        .unwrap_or_else(|error| panic!("a twenty-femtosecond clock must run: {error}"));
    pin_fixture("hardening_toggling_two_minimums", &result);
    assert_boundary_moved_past_the_flip_ceiling(&result, TSTOP);
}

/// **Property 6, case b.** The same clock at five minimum steps — inside the
/// window where the flip ceiling and the sub-minimum schedule bound were
/// thought to overlap — is refused by neither.
///
/// It is worth pinning because the overlap is not where reading the two guards
/// suggests. This cadence trips the flip ceiling on the base for the same
/// reason case (a) does, one accepted point per tick; but the schedule bound
/// keys on the *realized advance* of a point, and five minimum steps of
/// advance is progress, so it never counts one. With the flip ceiling no
/// longer counting a scheduled move, the deck simply runs, which is the right
/// answer: it reaches any horizon at five minimum steps per point. It toggles
/// for twenty picoseconds and the rest of the millisecond is quiet.
#[test]
fn a_clock_five_minimum_steps_wide_is_refused_by_neither_guard() {
    const WINDOW: f64 = 2.0e-11;
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;
    let toggles = (WINDOW / 50.0e-15).round() as usize;

    let result = toggling_clock_run(("0.05", Some(toggles)), TSTOP, MAX_STEP)
        .unwrap_or_else(|error| panic!("a fifty-femtosecond clock must run: {error}"));
    pin_fixture("hardening_toggling_five_minimums", &result);
    assert_boundary_moved_past_the_flip_ceiling(&result, TSTOP);
}

/// **Property 6, case c.** A toggling clock *below* the solver's minimum is
/// still bounded — by the bound that belongs to a schedule, with the schedule's
/// wording, rather than by the flip ceiling.
///
/// This is the deck the flip ceiling was answering before: one femtosecond per
/// toggle against a ten-femtosecond minimum, which no horizon is reachable at.
/// It is refused, and it has to be; what changes is the subject. The refusal
/// names the instance, the minimum, the maximum timestep the minimum is
/// derived from and the rate — and it no longer tells the author to break a
/// feedback loop that does not exist.
///
/// See [`free_running_deck`] for the millisecond run that puts the minimum at
/// ten femtoseconds.
#[test]
fn a_sub_minimum_toggling_clock_is_bounded_by_its_schedule_and_not_by_the_flip_ceiling() {
    // A tenth of the minimum per toggle; the schedule bound refuses after
    // 16384 such points, which is 1.6e-11 s of simulated time at this rate.
    const TSTOP: f64 = 1.0e-3;
    const MAX_STEP: f64 = TSTOP;

    let error = toggling_clock_run(("0.001", None), TSTOP, MAX_STEP)
        .expect_err("a schedule ten times finer than the solver's minimum must be refused");
    let lowered = error.to_lowercase();
    assert!(
        lowered.contains("instance 'x1'"),
        "the module that owns the schedule must be named: {error}"
    );
    assert!(
        lowered.contains("at or closer together") && lowered.contains("16384"),
        "the schedule bound's own wording and count are what must end this run: {error}"
    );
    assert!(
        lowered.contains("1.000e-14") && lowered.contains("tmax=1.000e-3"),
        "with the minimum it is under and the lever that moves it: {error}"
    );
    assert!(
        !lowered.contains("consecutive accepted timepoints")
            && !lowered.contains("no consistent value"),
        "the boundary is not the subject: a clock is not a zero-delay loop: {error}"
    );
}

/// Three activations 1 fs apart: `q` goes 1 at 1 us, 0 a femtosecond later
/// and 1 again a femtosecond after that.
const FEMTOSECOND_GLITCH: &str = "`timescale 1ns/1fs\n\
module glitch(q);\n\
  output q;\n\
  reg q;\n\
  initial begin\n\
    q = 1'b0;\n\
    #1000 q = 1'b1;\n\
    #0.000001 q = 1'b0;\n\
    #0.000001 q = 1'b1;\n\
  end\n\
endmodule\n";

/// A step to an activation closer than the solver's floor integrates only the
/// clock's advance.
///
/// A 1 ms maximum step puts the floor at 10 fs. The edges 1 fs and 2 fs after
/// the one at 1 us lie inside it; the step to each was raised to the floor and
/// then snapped back onto the activation's own time, 1 fs after the point
/// before it. Three such landings advanced the clock 12 fs over 30 fs of
/// integration, so the response to the edge led its labels by 19 fs out to
/// about 60 ps and the 1 fs glitch was swallowed. The closed form is the
/// oracle: ngspice-46 stops on this deck with "timestep too small". Each step
/// now ends on the activation it reaches, and the response is held to within
/// one floor of the closed form, glitch included.
#[test]
fn a_step_to_an_activation_inside_the_floor_integrates_only_the_clocks_advance() {
    // The built-in D/A drives 1.8 V behind 20 Ohm into 1 kOhm and 1 pF.
    const TAU: f64 = 1020.0e-12;
    const SUPPLY: f64 = 1.8;
    const EDGE: f64 = 1.0e-6;
    const FLOOR: f64 = 1.0e-14;
    let step = |since: f64| {
        if since <= 0.0 {
            0.0
        } else {
            1.0 - (-since / TAU).exp()
        }
    };
    let model = ModelFile::with_extension("femtosecond_glitch", FEMTOSECOND_GLITCH, "v");
    let deck = format!(
        "* three activations inside the floor\n\
         .hdl \"{}\"\n\
         .param vcc=1.8\n\
         xb q glitch\n\
         r1 q out 1k\n\
         c1 out 0 1p\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 3.0e-6, 1.0e-3);
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .map(|index| &result.voltages[index])
        .expect("out is recorded");
    let mut checked = 0;
    for (&time, &value) in result.time.iter().zip(out) {
        let since = time - EDGE;
        if !(since > 0.0 && since < 10.0e-12) {
            continue;
        }
        let exact = SUPPLY * (step(since) - step(since - 1.0e-15) + step(since - 2.0e-15));
        let slope = SUPPLY / TAU * (-since / TAU).exp();
        let shift = (exact - value) / slope;
        assert!(
            shift.abs() <= FLOOR,
            "v(out) at {since:e}s after the edge is {value:e} V against {exact:e} V, \
             {shift:e}s off its label: it must stay within one floor ({FLOOR:e}s) of the closed form"
        );
        checked += 1;
    }
    assert!(
        checked >= 3,
        "only {checked} points in the 10 ps after the edge"
    );
}
