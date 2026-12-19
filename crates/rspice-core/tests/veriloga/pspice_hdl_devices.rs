//! PSpice CONSTRAINT and PINDLY devices, run as the Verilog modules RSpice
//! writes for them.
//!
//! Each test is a deck whose stimulus is a STIM device, and each expectation
//! is derived by hand from the PSpice Reference Guide's account of the
//! primitive: which clock edges are checked, what each check measures, when
//! a delayed output lands. The timing checks are compared with the warnings
//! the run reported, at the instant each was found; the delays with the
//! output's event transitions.

use rspice_core::config::{HdlOutputCollector, HdlOutputRecord, HdlStream};
use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;
use std::sync::Arc;

/// Run `deck` to `stop` and return its result and every HDL record.
fn run(deck: &str, stop: f64) -> (TransientResult, Vec<HdlOutputRecord>) {
    let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}"));
    let collector = Arc::new(HdlOutputCollector::new());
    let mut config = rspice_core::SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let result = Engine::new(config)
        .run_tran(&netlist, stop, 1.0e-9)
        .unwrap_or_else(|error| panic!("transient solves: {error}"));
    (result, collector.take())
}

/// Each warning the run reported: its time in picoseconds and its text.
fn warnings(records: &[HdlOutputRecord]) -> Vec<(i64, String)> {
    records
        .iter()
        .filter(|record| matches!(record.stream, HdlStream::Diagnostic { .. }))
        .map(|record| {
            (
                (record.seconds * 1.0e12).round() as i64,
                record.text.trim_end().to_owned(),
            )
        })
        .collect()
}

/// A CONSTRAINT on CLK and D with `sections`, driven by a STIM of CLK and D
/// with `rows`.
fn setup_hold_deck(sections: &str, rows: &str) -> String {
    format!(
        "pspice constraint\n\
         U1 STIM(2,11) $G_DPWR $G_DGND CLK D IO_STM\n{rows}\
         U2 CONSTRAINT(2) $G_DPWR $G_DGND CLK D IO_STD\n{sections}\
         .end\n"
    )
}

fn ns(value: i64) -> i64 {
    value * 1000
}

/// The setup and hold times are those of D's level at the edge. D rises 3 ns
/// before the edge at 20 ns, within the low-level time but not the high:
/// no violation. D falls 3 ns before the edge at 40 ns: the low-level time
/// is 5 ns, a violation. D rises 2 ns before the edge at 60 ns, exactly the
/// high-level time: no violation.
#[test]
fn setup_time_is_the_one_for_the_data_level_at_the_edge() {
    let (_, records) = run(
        &setup_hold_deck(
            "+ SETUP_HOLD: CLOCK LH = CLK DATA(1) = D\n\
             + SETUPTIME_LO = 5ns SETUPTIME_HI = 2ns\n",
            "+ 0s 00\n+ 17ns 01\n+ 20ns 11\n+ 30ns 01\n+ 37ns 00\n+ 40ns 10\n\
             + 50ns 00\n+ 58ns 01\n+ 60ns 11\n+ 70ns 01\n",
        ),
        80.0e-9,
    );
    assert_eq!(
        warnings(&records),
        [(
            ns(40),
            "D changed 3 ns before CLK rose; the setup time is 5 ns.".to_owned()
        )]
    );
}

/// Neither an unknown data level nor an unknown clock is checked. D is X at
/// the edge at 20 ns; CLK goes X and then 1 at 40 ns, which is no rising
/// edge, with D changing 2 ns before it. Only the edge at 60 ns, D having
/// risen 3 ns before it, is a violation.
#[test]
fn an_unknown_clock_or_data_level_is_never_checked() {
    let (_, records) = run(
        &setup_hold_deck(
            "+ SETUP_HOLD: CLOCK LH = CLK DATA(1) = D SETUPTIME = 5ns\n",
            "+ 0s 00\n+ 17ns 0X\n+ 20ns 1X\n+ 30ns 0X\n+ 35ns X0\n+ 38ns X1\n\
             + 40ns 11\n+ 50ns 00\n+ 57ns 01\n+ 60ns 11\n+ 70ns 01\n",
        ),
        80.0e-9,
    );
    assert_eq!(
        warnings(&records),
        [(
            ns(60),
            "D changed 3 ns before CLK rose; the setup time is 5 ns.".to_owned()
        )]
    );
}

/// WHEN, read at the clock edge, decides whether the whole cycle is checked.
/// At 20 ns EN is 0: neither the setup violation before it nor the hold
/// violation at 21 ns counts, though EN is 1 by then. At 40 ns EN is 1: the
/// setup and the hold violation both count, though EN is 0 again after.
#[test]
fn when_decides_at_the_edge_whether_the_cycle_is_checked() {
    let (_, records) = run(
        "pspice constraint when\n\
         U1 STIM(3,111) $G_DPWR $G_DGND CLK D EN IO_STM\n\
         + 0s 000\n+ 17ns 010\n+ 20ns 110\n+ 20.5ns 111\n+ 21ns 101\n\
         + 30ns 001\n+ 37ns 011\n+ 40ns 111\n+ 41ns 101\n+ 42ns 100\n+ 50ns 000\n\
         U2 CONSTRAINT(3) $G_DPWR $G_DGND CLK D EN IO_STD\n\
         + SETUP_HOLD: CLOCK LH = CLK DATA(1) = D SETUPTIME = 5ns HOLDTIME = 3ns\n\
         + WHEN = { EN=='1 }\n\
         .end\n",
        60.0e-9,
    );
    assert_eq!(
        warnings(&records),
        [
            (
                ns(40),
                "D changed 3 ns before CLK rose; the setup time is 5 ns.".to_owned()
            ),
            (
                ns(41),
                "D changed 1 ns after CLK rose; the hold time is 3 ns.".to_owned()
            ),
        ]
    );
}

/// A release time is a setup time for data edges of its direction, and a
/// data edge at the clock edge's instant always violates it. D rises 5 ns
/// before the edge at 20 ns: no violation. D rises 2 ns before the edge at
/// 40 ns: a violation. D falls 1 ns before the edge at 60 ns, which a
/// rising release time does not check. D rises as CLK rises at 80 ns: a
/// violation.
#[test]
fn a_release_time_checks_its_edges_and_flags_simultaneous_ones() {
    let (_, records) = run(
        &setup_hold_deck(
            "+ SETUP_HOLD: CLOCK LH = CLK DATA(1) = D RELEASETIME_LH = 4ns\n",
            "+ 0s 00\n+ 15ns 01\n+ 20ns 11\n+ 25ns 10\n+ 30ns 00\n+ 38ns 01\n\
             + 40ns 11\n+ 45ns 10\n+ 50ns 00\n+ 55ns 01\n+ 59ns 00\n+ 60ns 10\n\
             + 70ns 00\n+ 80ns 11\n+ 90ns 01\n",
        ),
        100.0e-9,
    );
    assert_eq!(
        warnings(&records),
        [
            (
                ns(40),
                "D rose 2 ns before CLK rose; the release time is 4 ns.".to_owned()
            ),
            (
                ns(80),
                "D rose as CLK rose; the release time is 4 ns.".to_owned()
            ),
        ]
    );
}

/// MINFREQ is the longest period allowed: 40 MHz allows 25 ns. The periods
/// are 20, 20, 30 and 20 ns; the third, ending at 80 ns, is too long.
#[test]
fn minfreq_reports_a_period_too_long() {
    let (_, records) = run(
        "pspice constraint minfreq\n\
         U1 STIM(1,1) $G_DPWR $G_DGND CLK IO_STM\n\
         + 0s 0\n+ 10ns 1\n+ 20ns 0\n+ 30ns 1\n+ 40ns 0\n+ 50ns 1\n+ 60ns 0\n\
         + 80ns 1\n+ 90ns 0\n+ 100ns 1\n+ 110ns 0\n\
         U2 CONSTRAINT(1) $G_DPWR $G_DGND CLK IO_STD\n\
         + FREQ: NODE = CLK MINFREQ = 40MEG\n\
         .end\n",
        120.0e-9,
    );
    assert_eq!(
        warnings(&records),
        [(
            ns(80),
            "CLK's period was 30 ns; its minimum frequency, 40 MHz, allows no more than 25 ns."
                .to_owned()
        )]
    );
}

/// After a frequency violation none is reported until a period passes: with
/// MAXFREQ 25 MHz, the least period is 40 ns. CLK rises at 20, 40, 60, 100
/// and 120 ns: the period ending at 40 ns is reported, the one ending at
/// 60 ns is not, the 40 ns period ending at 100 ns passes, and the one
/// ending at 120 ns is reported again. ERRORLIMIT=1 stops the check after
/// its first report.
#[test]
fn freq_waits_for_a_valid_period_and_stops_at_its_error_limit() {
    let deck = |limit: &str| {
        format!(
            "pspice constraint maxfreq\n\
             U1 STIM(1,1) $G_DPWR $G_DGND CLK IO_STM\n\
             + 0s 0\n+ 20ns 1\n+ 30ns 0\n+ 40ns 1\n+ 50ns 0\n+ 60ns 1\n+ 70ns 0\n\
             + 100ns 1\n+ 110ns 0\n+ 120ns 1\n+ 130ns 0\n\
             U2 CONSTRAINT(1) $G_DPWR $G_DGND CLK IO_STD\n\
             + FREQ: NODE = CLK MAXFREQ = 25MEG{limit}\n\
             .end\n"
        )
    };
    let report = |at: i64| {
        (
            ns(at),
            "CLK's period was 20 ns; its maximum frequency, 25 MHz, allows no less than 40 ns."
                .to_owned(),
        )
    };
    let (_, records) = run(&deck(""), 140.0e-9);
    assert_eq!(warnings(&records), [report(40), report(120)]);
    let (_, records) = run(&deck(" ERRORLIMIT = 1"), 140.0e-9);
    assert_eq!(warnings(&records), [report(40)]);
}

/// The event transitions of a digital net from when it is first driven, as
/// (picoseconds, ngspice token). A PINDLY output starts at the level the
/// bias point gives it, at time zero.
fn transitions(result: &TransientResult, node: &str) -> Vec<(i64, String)> {
    result
        .digital_trace_named(node)
        .unwrap_or_else(|| panic!("digital trace {node} missing from {:?}", result.node_names))
        .iter()
        .map(|point| {
            (
                (point.time * 1.0e12).round() as i64,
                point.value.to_ngspice_token(),
            )
        })
        .skip_while(|(_, token)| token == "Uu" || token == "Us")
        .collect()
}

fn expect(rows: &[(i64, &str)]) -> Vec<(i64, String)> {
    rows.iter()
        .map(|(at, token)| (ns(*at), (*token).to_owned()))
        .collect()
}

/// PSpice's example of a PINDLY CASE: an output transition the reference's
/// rising edge causes takes the clocked delay of its direction, any other
/// the default. Typical delays: 13 ns clocked rising, 18 ns clocked falling,
/// 5 ns otherwise. IN rises alone at 10 ns, and OUT 5 ns later; IN falls as
/// REF rises at 40 ns, and OUT 18 ns later; IN rises as REF falls at 80 ns,
/// unclocked; IN falls as REF rises at 100 ns; IN rises as REF rises at
/// 130 ns, and OUT 13 ns later. OUT starts low, IN's level at the bias
/// point. DIGMNTYMX=3 takes the maximum delays, 24, 27 and 8 ns, instead.
#[test]
fn a_pindly_case_picks_each_transitions_delay() {
    let deck = |options: &str| {
        format!(
            "pspice pindly case\n\
             U1 STIM(2,11) $G_DPWR $G_DGND IN REF IO_STM\n\
             + 0s 00\n+ 10ns 10\n+ 40ns 01\n+ 80ns 10\n+ 100ns 01\n+ 120ns 00\n+ 130ns 11\n\
             U2 PINDLY(1,0,1) $G_DPWR $G_DGND IN REF OUT IO_STD\n\
             + BOOLEAN: CLOCK = {{ CHANGED_LH(REF, 0) }}\n\
             + PINDLY: OUT = {{ CASE(\n\
             +   CLOCK & TRN_LH, DELAY(-1, 13ns, 24ns),\n\
             +   CLOCK & TRN_HL, DELAY(-1, 18ns, 27ns),\n\
             +   DELAY(-1, 5ns, 8ns)) }}\n\
             {options}.end\n"
        )
    };
    let (result, _) = run(&deck(""), 180.0e-9);
    assert_eq!(
        transitions(&result, "OUT"),
        expect(&[
            (0, "0s"),
            (15, "1s"),
            (58, "0s"),
            (85, "1s"),
            (118, "0s"),
            (143, "1s")
        ])
    );
    let (result, _) = run(&deck(".options digmntymx=3\n"), 180.0e-9);
    assert_eq!(
        transitions(&result, "OUT"),
        expect(&[
            (0, "0s"),
            (18, "1s"),
            (67, "0s"),
            (88, "1s"),
            (127, "0s"),
            (154, "1s")
        ])
    );
}

/// A PINDLY delay is inertial: a 5 ns pulse through a 10 ns delay never
/// reaches the output, and a 20 ns one arrives whole, 10 ns late. OUT starts
/// low, IN's level at the bias point.
#[test]
fn a_pindly_drops_a_pulse_shorter_than_its_delay() {
    let (result, _) = run(
        "pspice pindly inertial\n\
         U1 STIM(1,1) $G_DPWR $G_DGND IN IO_STM\n\
         + 0s 0\n+ 10ns 1\n+ 15ns 0\n+ 30ns 1\n+ 50ns 0\n\
         U2 PINDLY(1,0,0) $G_DPWR $G_DGND IN OUT IO_STD\n\
         + PINDLY: OUT = { DELAY(-1, 10ns, -1) }\n\
         .end\n",
        80.0e-9,
    );
    assert_eq!(
        transitions(&result, "OUT"),
        expect(&[(0, "0s"), (40, "1s"), (60, "0s")])
    );
}

/// A TRISTATE output is Z while its enable is not active, and each
/// transition to or from Z takes its own delay: Z to 1 7 ns, Z to 0 6 ns,
/// 1 to Z 4 ns, 0 to Z 3 ns, any other 10 ns. OUT starts at Z, since EN is
/// low at the bias point. ngspice spells Z `Uz`.
/// Nothing else is on OUT, which stays a digital net, as it is in PSpice:
/// no converter puts it in the analog system to float while it is Z.
#[test]
fn a_pindly_tristate_output_takes_each_z_transitions_delay() {
    let (result, _) = run(
        "pspice pindly tristate\n\
         U1 STIM(2,11) $G_DPWR $G_DGND IN EN IO_STM\n\
         + 0s 00\n+ 20ns 11\n+ 40ns 01\n+ 60ns 00\n+ 80ns 01\n+ 100ns 11\n+ 120ns 10\n\
         U2 PINDLY(1,1,0) $G_DPWR $G_DGND IN EN OUT IO_STD\n\
         + TRISTATE: ENABLE HI = EN\n\
         + OUT = { CASE(TRN_ZH, DELAY(-1, 7ns, -1), TRN_ZL, DELAY(-1, 6ns, -1),\n\
         +   TRN_HZ, DELAY(-1, 4ns, -1), TRN_LZ, DELAY(-1, 3ns, -1), DELAY(-1, 10ns, -1)) }\n\
         .end\n",
        140.0e-9,
    );
    assert_eq!(
        transitions(&result, "OUT"),
        expect(&[
            (0, "Uz"),
            (27, "1s"),
            (50, "0s"),
            (63, "Uz"),
            (86, "0s"),
            (110, "1s"),
            (124, "Uz"),
        ])
    );
}

/// A RAM's URAM card checks its writes. TSUDEW 5 ns: D0 rises 2 ns before
/// WE rises at 12 ns. TWEWH 10 ns: WE falls 6 ns later. THAEW 2 ns: A0
/// changes 1 ns after WE falls. The second write, WE high from 40 to 60 ns
/// with D0 and A0 long settled, is clean. Each report names the RAM, at its
/// card.
#[test]
fn a_ram_s_timing_card_checks_its_writes() {
    let (_, records) = run(
        "pspice ram write checks\n\
         U1 STIM(4,1111) $G_DPWR $G_DGND RE WE A0 D0 IO_STM\n\
         + 0s 0000\n+ 10ns 0001\n+ 12ns 0101\n+ 18ns 0001\n+ 19ns 0011\n\
         + 40ns 0111\n+ 60ns 0011\n\
         U2 RAM(1,1) $G_DPWR $G_DGND RE WE A0 D0 Q0 TRAM IO_STD\n\
         .model TRAM URAM(TSUDEWTY=5ns THAEWTY=2ns TWEWHTY=10ns)\n\
         .end\n",
        80.0e-9,
    );
    assert_eq!(
        warnings(&records),
        [
            (
                ns(12),
                "D0 changed 2 ns before WE rose; the setup time is 5 ns.".to_owned()
            ),
            (
                ns(18),
                "WE was high for 6 ns; the minimum high width is 10 ns.".to_owned()
            ),
            (
                ns(19),
                "A0 changed 1 ns after WE fell; the hold time is 2 ns.".to_owned()
            ),
        ]
    );
    for record in &records {
        let card = record
            .origin
            .card
            .as_ref()
            .expect("a generated module's record names its card");
        assert_eq!((card.device.as_str(), card.line), ("U2", 10), "{record:?}");
    }
}
