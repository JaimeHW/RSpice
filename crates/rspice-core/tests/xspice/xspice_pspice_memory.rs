//! PSpice `ROM` and `RAM` U-devices, end to end.
//!
//! The expected times are derived by hand from the PSpice Reference Guide's
//! ROM and RAM descriptions: each output bit changes after the delay its
//! change takes. Address to data takes TPADH rising and TPADL falling. An
//! enable taking the outputs out of Z takes TPEDH/TPERDH or TPEDL/TPERDL,
//! and back to Z takes TPEDHZ/TPERDHZ from high or TPEDLZ/TPERDLZ from low.
//! A RAM writes as its write enable falls.

use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).unwrap_or_else(|err| panic!("deck parses: {err}"));
    Engine::default()
        .run_tran(&netlist, tstop, max_step)
        .expect("transient solves")
}

/// The net's events as `(time, token)`, its value at time zero first.
fn events(result: &TransientResult, node: &str) -> Vec<(f64, String)> {
    result
        .digital_trace_named(node)
        .unwrap_or_else(|| panic!("digital trace {node} missing from {:?}", result.node_names))
        .iter()
        .map(|point| (point.time, point.value.to_ngspice_token()))
        .collect()
}

fn assert_events(result: &TransientResult, node: &str, expected: &[(f64, &str)]) {
    let got = events(result, node);
    assert_eq!(
        got.len(),
        expected.len(),
        "{node}: {got:?}, expected {expected:?}"
    );
    for ((time, token), (expected_time, expected_token)) in got.iter().zip(expected) {
        assert!(
            (time - expected_time).abs() <= 1e-18 && token == expected_token,
            "{node}: {got:?}, expected {expected:?}"
        );
    }
}

const ROM_TIMING: &str = ".model ROMT UROM (TPADHTY=5n TPADLTY=3n TPEDHTY=7n TPEDLTY=6n \
                          TPEDHZTY=2n TPEDLZTY=1n)\n";

/// A 4-word ROM programmed 1, 2, 4, 8 by DATA=X. Enabled at 10 ns, word 0
/// comes out of Z; the address moves to 1 at 30 ns and to 3 at 50 ns; the
/// enable falls at 70 ns and every bit lets go.
#[test]
fn a_rom_shows_its_programmed_words_after_their_delays() {
    let deck = format!(
        "pspice rom\n\
         UEN STIM(1,1) $G_DPWR $G_DGND en IO_STM 0ns 0 10ns 1 70ns 0\n\
         UAD STIM(2,11) $G_DPWR $G_DGND a1 a0 IO_STM 0ns 00 30ns 01 50ns 11\n\
         UROM ROM(2,4) $G_DPWR $G_DGND en a1 a0 d3 d2 d1 d0 ROMT IO_STD DATA=X$1 2 4 8$\n\
         {ROM_TIMING}\
         .tran 1n 100n\n\
         .end\n"
    );
    let result = run(&deck, 100e-9, 1e-9);
    assert_events(
        &result,
        "d0",
        &[(0.0, "Uz"), (17e-9, "1s"), (33e-9, "0s"), (71e-9, "Uz")],
    );
    assert_events(
        &result,
        "d1",
        &[
            (0.0, "Uz"),
            (16e-9, "0s"),
            (35e-9, "1s"),
            (53e-9, "0s"),
            (71e-9, "Uz"),
        ],
    );
    assert_events(&result, "d2", &[(0.0, "Uz"), (16e-9, "0s"), (71e-9, "Uz")]);
    assert_events(
        &result,
        "d3",
        &[(0.0, "Uz"), (16e-9, "0s"), (55e-9, "1s"), (72e-9, "Uz")],
    );
}

/// A cell DATA does not reach reads unknown, and an unknown address reads
/// an unknown word.
#[test]
fn a_rom_reads_unknown_where_it_is_unprogrammed_or_unaddressed() {
    let deck = format!(
        "pspice rom unknown\n\
         UAD STIM(2,11) $G_DPWR $G_DGND a1 a0 IO_STM 0ns 00 20ns 10 40ns X0\n\
         UROM ROM(2,2) $G_DPWR $G_DGND $D_HI a1 a0 d1 d0 ROMT IO_STD DATA=B$10 01$\n\
         {ROM_TIMING}\
         .tran 1n 60n\n\
         .end\n"
    );
    let result = run(&deck, 60e-9, 1e-9);
    // Word 0 is 10 from time zero; word 2 is unprogrammed, X after the
    // shorter address delay; an unknown address reads X too, with no change.
    assert_events(&result, "d1", &[(0.0, "1s"), (23e-9, "Us")]);
    assert_events(&result, "d0", &[(0.0, "0s"), (23e-9, "Us")]);
}

const RAM_TIMING: &str = ".model RAMT URAM (TPADHTY=5n TPADLTY=3n TPERDHTY=7n TPERDLTY=6n \
                          TPERDHZTY=2n TPERDLZTY=1n)\n";

/// A 2-word RAM starts unknown. Word 1 is written 10 while reading is off;
/// the write takes effect as write enable falls at 20 ns, not as it rises.
/// Reading word 1 from 30 ns shows 10; a write of 01 while reading lands on
/// the outputs as write enable falls at 60 ns, after the address delay.
#[test]
fn a_ram_writes_as_its_write_enable_falls() {
    let deck = format!(
        "pspice ram\n\
         URE STIM(1,1) $G_DPWR $G_DGND re IO_STM 0ns 0 30ns 1\n\
         UWE STIM(1,1) $G_DPWR $G_DGND we IO_STM 0ns 0 10ns 1 20ns 0 50ns 1 60ns 0\n\
         UAD STIM(1,1) $G_DPWR $G_DGND a0 IO_STM 0ns 1\n\
         UWD STIM(2,11) $G_DPWR $G_DGND w1 w0 IO_STM 0ns 10 40ns 01\n\
         URAM RAM(1,2) $G_DPWR $G_DGND re we a0 w1 w0 r1 r0 RAMT IO_STD\n\
         {RAM_TIMING}\
         .tran 1n 80n\n\
         .end\n"
    );
    let result = run(&deck, 80e-9, 1e-9);
    assert_events(&result, "r1", &[(0.0, "Uz"), (37e-9, "1s"), (63e-9, "0s")]);
    assert_events(&result, "r0", &[(0.0, "Uz"), (36e-9, "0s"), (65e-9, "1s")]);
}

/// DATA programs a RAM's starting cells, and a ROM line's errors name it.
#[test]
fn a_ram_starts_from_its_data_and_bad_data_is_refused() {
    let deck = format!(
        "pspice ram data\n\
         URAM RAM(1,2) $G_DPWR $G_DGND $D_HI $D_LO $D_LO $D_LO $D_LO r1 r0 RAMT IO_STD \
         DATA=O$4$\n\
         {RAM_TIMING}\
         .tran 1n 10n\n\
         .end\n"
    );
    let result = run(&deck, 10e-9, 1e-9);
    // Octal 4 is 100: word 0 is 10, and word 1 starts with the last 0.
    assert_events(&result, "r1", &[(0.0, "1s")]);
    assert_events(&result, "r0", &[(0.0, "0s")]);

    let error = Netlist::parse(
        "bad rom\n\
         UROM ROM(1,2) $G_DPWR $G_DGND $D_HI a d1 d0 ROMT IO_STD DATA=O$8$\n\
         .end\n",
    )
    .expect_err("8 is no octal digit");
    assert!(
        error
            .to_string()
            .contains("PSpice ROM U-device 'UROM' has DATA holding '8', which is no 3-bit digit"),
        "{error}"
    );
}

/// FILE= programs a ROM from an Intel hex file, byte by byte msb first, and
/// wins over DATA=. Bytes 0x12, 0x34, 0x56 and 0x78 fill words 0 to 3; the
/// address moving from 0 to 2 at 20 ns raises bits 6 and 2.
#[test]
fn a_rom_reads_its_program_from_an_intel_hex_file() {
    let path = "rspice-test-pspice-rom.hex";
    rspice_core::xspice::register_data_file(path, ":0400000012345678E8\n:00000001FF\n")
        .expect("the hex file registers");
    let deck = format!(
        "pspice rom file\n\
         UAD STIM(2,11) $G_DPWR $G_DGND a1 a0 IO_STM 0ns 00 20ns 10\n\
         UROM ROM(2,8) $G_DPWR $G_DGND $D_HI a1 a0 d7 d6 d5 d4 d3 d2 d1 d0 ROMT IO_STD \
         FILE=\"{path}\" DATA=X$FF$\n\
         {ROM_TIMING}\
         .tran 1n 40n\n\
         .end\n"
    );
    let result = run(&deck, 40e-9, 1e-9);
    rspice_core::xspice::unregister_data_file(path).expect("the hex file unregisters");
    assert_events(&result, "d6", &[(0.0, "0s"), (25e-9, "1s")]);
    assert_events(&result, "d4", &[(0.0, "1s")]);
    assert_events(&result, "d2", &[(0.0, "0s"), (25e-9, "1s")]);
    assert_events(&result, "d1", &[(0.0, "1s")]);
    assert_events(&result, "d0", &[(0.0, "0s")]);
}
