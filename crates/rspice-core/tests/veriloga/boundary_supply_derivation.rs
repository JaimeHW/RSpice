//! Where a mixed boundary's supply comes from when the deck does not say.
//!
//! Both boundary routes — the XSPICE auto-bridge and the Verilog-AMS mixed
//! module — convert between an event level and an analog one, and both need a
//! supply to do it. A deck that sets `.param vcc` says what it is. A deck that
//! did not used to get 3.3 V silently, whatever its rails were, so a 1 V core
//! and a 5 V I/O ring both converted at 3.3 V with nothing said.
//!
//! These cases pin the replacement. The rail that reaches the boundary net
//! through the passive network is the supply, said out loud; no rail is 3.3 V,
//! said out loud; two rails is a refusal naming both. A `.param vcc` and a
//! `connectrules` `vsup` both outrank the derivation and stay silent.
//!
//! A PSpice U-device names its supply: its DPWR pin, which outranks both.

use std::path::{Path, PathBuf};

use rspice_core::circuit::{ConverterInsertion, ConverterSource};
use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;
use rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES;

//=============================================================================
// Warning capture
//=============================================================================

use super::log_capture;

/// Run `body` with the supply warnings it emits collected, deduplicated and
/// sorted: a build repeated for a second analysis says the same sentence
/// again, and what is pinned here is which sentences a run produces.
fn supply_warnings_of<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
    let (value, lines) = log_capture::lines_logged(log::LevelFilter::Warn, body);
    let mut warnings: Vec<String> = lines
        .into_iter()
        .filter(|line| line.contains("boundary net"))
        .collect();
    warnings.sort();
    warnings.dedup();
    (value, warnings)
}

//=============================================================================
// Decks
//=============================================================================

struct TempDirectory(PathBuf);

impl TempDirectory {
    fn new(label: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock follows Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rspice-supply-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&path).expect("create isolated supply test directory");
        Self(path)
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, source).expect("write the test source");
        path
    }

    /// The shipped connect modules plus one `connectrules` block.
    fn write_library(&self, rules: &str) -> PathBuf {
        let mut source = String::new();
        for (_, module) in BUILTIN_CONNECT_MODULES {
            source.push_str(module);
        }
        source.push_str(rules);
        self.write("connect_lib.va", &source)
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn slashed(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

const FIVE_VOLT_RAIL: &str = "V1 vdd 0 DC 5\n";
const ONE_VOLT_RAIL: &str = "V1 vdd 0 DC 1\n";

/// A digital pull-up on an analog node, with `rail` the only rail in the deck
/// and a 10k path from it to the boundary net.
///
/// The generated `dac_bridge` drives `mix` through a branch equation, so the
/// pull-up sets no divider: `mix` reads the bridge's own high level.
fn auto_bridge_deck(rail: &str, parameters: &str) -> String {
    format!(
        "* auto-bridge output level against the deck's rail\n\
         {parameters}\
         {rail}\
         Rpull mix vdd 10k\n\
         .model pull d_pullup\n\
         apull [mix] pull\n\
         .end\n"
    )
}

/// A rising ramp into a digital inverter, with one rail reaching the
/// analog-to-discrete boundary and another reaching the discrete-to-analog
/// one. With `rails` naming the same node twice the two boundaries share it.
fn inverter_deck(rails: &str, input_rail: &str, output_rail: &str, library: &str) -> String {
    format!(
        "* auto-bridge thresholds and levels against the deck's rails\n\
         {library}\
         {rails}\
         Vin din 0 PWL(0 0 100n 5)\n\
         Rin din {input_rail} 1g\n\
         ainv din dout inverter\n\
         .model inverter d_inverter\n\
         Rout dout {output_rail} 1g\n\
         .end\n"
    )
}

/// A pure-discrete Verilog module whose output lands on a deck node: the mixed
/// route's discrete-to-analog boundary.
const TIMER_MODULE: &str =
    "module t4(q);\n output q; reg q;\n initial begin q=0; #4 q=1; end\nendmodule\n";

fn mixed_deck(model: &Path, rail: &str) -> String {
    format!(
        "* mixed boundary output level against the deck's rail\n\
         X1 q t4\n\
         .va \"{}\" t4\n\
         {rail}\
         Rpull q vdd 10k\n\
         .end\n",
        slashed(model)
    )
}

//=============================================================================
// Measurement
//=============================================================================

fn run(deck: &str, tstop: f64, step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}"));
    Engine::default()
        .run_tran(&netlist, tstop, step)
        .unwrap_or_else(|error| panic!("{error}\n--- deck ---\n{deck}"))
}

fn build_error(deck: &str) -> String {
    let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}"));
    Engine::default()
        .build_circuit(&netlist)
        .err()
        .unwrap_or_else(|| panic!("the build must refuse\n--- deck ---\n{deck}"))
        .to_string()
}

fn series<'a>(result: &'a TransientResult, node: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    &result.voltages[index]
}

fn value_at(result: &TransientResult, node: &str, time: f64) -> f64 {
    let values = series(result, node);
    result
        .time
        .iter()
        .zip(values)
        .find(|(sample, _)| **sample >= time)
        .map(|(_, value)| *value)
        .unwrap_or_else(|| panic!("{node} has no sample at or after {time:e}"))
}

/// The time `node` first falls below one volt, in nanoseconds.
fn fall_time_ns(result: &TransientResult, node: &str) -> f64 {
    result
        .time
        .iter()
        .zip(series(result, node))
        .find(|(_, voltage)| **voltage < 1.0)
        .map(|(time, _)| *time * 1e9)
        .unwrap_or_else(|| panic!("{node} never falls"))
}

fn assert_level(label: &str, observed: f64, expected: f64) {
    println!("SUPPLY {label}={observed:.6}");
    assert!(
        (observed - expected).abs() < 0.02,
        "{label} is {observed}, expected the {expected} V supply"
    );
}

fn the_only_warning(warnings: &[String]) -> &str {
    match warnings {
        [only] => only.as_str(),
        other => panic!("expected one supply warning, got {other:?}"),
    }
}

//=============================================================================
// The derivation: one rail reaching the boundary is the supply
//=============================================================================

#[test]
fn a_one_volt_rail_sets_the_auto_bridge_output_level() {
    let (result, warnings) =
        supply_warnings_of(|| run(&auto_bridge_deck(ONE_VOLT_RAIL, ""), 10e-9, 0.5e-9));
    assert_level(
        "auto_bridge_1v_rail_output",
        value_at(&result, "mix", 5e-9),
        1.0,
    );
    let warning = the_only_warning(&warnings);
    println!("SUPPLY warning={warning}");
    assert!(
        warning.contains("derived from V1 = 1 V") && warning.to_lowercase().contains("'mix'"),
        "the warning must name the source, the level and the net, got: {warning}"
    );
    assert!(
        warning.contains("bound live to net 'VDD' (inferred)"),
        "the auto-bridge route binds the inferred rail live, got: {warning}"
    );
}

#[test]
fn a_five_volt_rail_sets_the_auto_bridge_output_level() {
    let (result, warnings) =
        supply_warnings_of(|| run(&auto_bridge_deck(FIVE_VOLT_RAIL, ""), 10e-9, 0.5e-9));
    assert_level(
        "auto_bridge_5v_rail_output",
        value_at(&result, "mix", 5e-9),
        5.0,
    );
    let warning = the_only_warning(&warnings);
    println!("SUPPLY warning={warning}");
    assert!(
        warning.contains("derived from V1 = 5 V") && warning.contains(".param vcc=5"),
        "the warning must name the level and the parameter that fixes it, got: {warning}"
    );
}

#[test]
fn a_five_volt_rail_sets_the_auto_bridge_input_threshold() {
    let deck = inverter_deck(FIVE_VOLT_RAIL, "vdd", "vdd", "");
    let (result, warnings) = supply_warnings_of(|| run(&deck, 100e-9, 1e-9));
    assert_level(
        "threshold_5v_dout_high",
        value_at(&result, "dout", 0.0),
        5.0,
    );
    // The ramp is 0 to 5 V over 100 ns and the threshold is half the supply,
    // so it is crossed just past the halfway point rather than at the 33 ns a
    // 3.3 V supply's 1.65 V put it. The inverter's own delay and the D/A ramp
    // add a few nanoseconds on top, so the window is loose on the late side.
    let fall = fall_time_ns(&result, "dout");
    println!("SUPPLY threshold_5v_fall_time_ns={fall:.3}");
    assert!(
        (45.0..60.0).contains(&fall),
        "a 2.5 V threshold on a 5 V/100 ns ramp falls just past 50 ns, got {fall} ns"
    );
    assert_eq!(
        warnings.len(),
        2,
        "one sentence per boundary net, and this deck has two: {warnings:?}"
    );
}

#[test]
fn a_five_volt_rail_sets_the_mixed_boundary_output_level() {
    let directory = TempDirectory::new("mixed-5v");
    let model = directory.write("t4.va", TIMER_MODULE);
    let (result, warnings) =
        supply_warnings_of(|| run(&mixed_deck(&model, FIVE_VOLT_RAIL), 6e-9, 0.05e-9));
    assert_level("mixed_5v_rail_output", value_at(&result, "q", 5e-9), 5.0);
    let warning = the_only_warning(&warnings);
    println!("SUPPLY warning={warning}");
    assert!(
        warning.contains("derived from V1 = 5 V"),
        "the mixed route derives the same rail the auto-bridge route does, got: {warning}"
    );
    assert!(
        warning.contains("bound live to net 'VDD' (inferred)"),
        "the report names the supply net and says the binding is live, got: {warning}"
    );
}

/// One deck, two boundary nets, two rails: the supply is a property of the net.
#[test]
fn one_deck_answers_each_boundary_net_from_its_own_rail() {
    let deck = inverter_deck(
        "Vone vone 0 DC 1\nVfive vfive 0 DC 5\n",
        "vone",
        "vfive",
        "",
    );
    let (result, warnings) = supply_warnings_of(|| run(&deck, 100e-9, 1e-9));
    assert_level("two_net_dout_high", value_at(&result, "dout", 0.0), 5.0);
    // `din` sits on the 1 V rail, so its threshold is 0.5 V and the 0-to-5 V
    // ramp crosses it in the first tenth of the run.
    let fall = fall_time_ns(&result, "dout");
    println!("SUPPLY two_net_fall_time_ns={fall:.3}");
    assert!(
        fall < 20.0,
        "a 0.5 V threshold is crossed early in the ramp, got {fall} ns"
    );
    assert_eq!(
        warnings.len(),
        2,
        "one sentence per boundary net, not per route: {warnings:?}"
    );
    assert!(
        warnings.iter().any(|line| line.contains("VONE = 1 V"))
            && warnings.iter().any(|line| line.contains("VFIVE = 5 V")),
        "each net names its own rail: {warnings:?}"
    );
}

//=============================================================================
// What outranks the derivation, and what has no rail at all
//=============================================================================

#[test]
fn an_explicit_supply_parameter_outranks_the_rail_and_says_nothing() {
    let (result, warnings) = supply_warnings_of(|| {
        run(
            &auto_bridge_deck(FIVE_VOLT_RAIL, ".param vcc=3.3\n"),
            10e-9,
            0.5e-9,
        )
    });
    assert_level("explicit_vcc_output", value_at(&result, "mix", 5e-9), 3.3);
    assert!(
        warnings.is_empty(),
        "a deck that states its supply is not told what its rails are: {warnings:?}"
    );
}

#[test]
fn a_connect_rule_supply_outranks_the_rail_and_says_nothing() {
    let directory = TempDirectory::new("vsup");
    let library = directory.write_library(
        "\
connectrules deck;
    connect a2d #(.vsup(1.0));
    connect d2a #(.vsup(1.0));
endconnectrules
",
    );
    let deck = inverter_deck(
        FIVE_VOLT_RAIL,
        "vdd",
        "vdd",
        &format!(".veriloga \"{}\"\n", slashed(&library)),
    );
    let (result, warnings) = supply_warnings_of(|| run(&deck, 100e-9, 1e-9));
    assert_level("vsup_dout_high", value_at(&result, "dout", 0.0), 1.0);
    assert!(
        warnings.is_empty(),
        "a boundary whose connect statement states vsup derives nothing: {warnings:?}"
    );
}

#[test]
fn a_boundary_no_rail_reaches_defaults_to_three_point_three() {
    let deck = "* nothing but a load on the boundary net\n\
                Rload mix 0 1k\n\
                .model pull d_pullup\n\
                apull [mix] pull\n\
                .end\n";
    let (result, warnings) = supply_warnings_of(|| run(deck, 10e-9, 0.5e-9));
    assert_level("no_rail_output", value_at(&result, "mix", 5e-9), 3.3);
    let warning = the_only_warning(&warnings);
    println!("SUPPLY warning={warning}");
    assert!(
        warning.contains("no supply reaches boundary net")
            && warning.contains("defaulting to 3.3 V"),
        "the default is said out loud too, got: {warning}"
    );
}

/// An authored connect module converts against its supply ports and the
/// `vsup` its statement states, and against nothing else (VAMS-2.4 section
/// 7.7). One with neither consults no supply, so no rail is derived for its
/// boundary and no default is announced: its own levels, 0.7 V and 1.3 V,
/// are what the net reads.
#[test]
fn an_authored_connect_module_with_no_supply_says_nothing_of_one() {
    let directory = TempDirectory::new("authored-no-supply");
    let source = directory.write(
        "drv.vams",
        "`include \"disciplines.vams\"\n\
         `timescale 1ns/1ps\n\
         module drv(o); output o; reg o; initial begin o = 0; #10 o = 1; end endmodule\n\
         connectmodule d2a_a(d, a); input d; logic d; output a; electrical a;\n\
         \x20 real lv; initial lv = 0.7; always @(d) lv = (d === 1'b1) ? 1.3 : 0.7;\n\
         \x20 analog V(a) <+ transition(lv, 0, 0.1n);\n\
         endmodule\n\
         connectrules mine; connect d2a_a input logic, output electrical; endconnectrules\n",
    );
    let deck = format!(
        "* an authored D/A on a boundary no rail reaches\n\
         .hdl \"{}\" module=drv\n\
         .options connectrules=mine\n\
         x1 o drv\n\
         r1 o 0 1meg\n\
         .end\n",
        slashed(&source)
    );
    let (result, warnings) = supply_warnings_of(|| run(&deck, 20e-9, 0.1e-9));
    assert_level("authored_low", value_at(&result, "o", 5e-9), 0.7);
    assert_level("authored_high", value_at(&result, "o", 15e-9), 1.3);
    assert!(
        warnings.is_empty(),
        "an authored module with no supply is told of none: {warnings:?}"
    );
}

/// A rail only reaches a boundary through the passive network. A source card
/// carrying a waveform is stimulus rather than supply, and ground is not a
/// path: every rail touches it, so a walk through it would reach everything.
#[test]
fn a_stimulus_source_is_not_a_supply() {
    let deck = "* a ramp reaching the boundary net, and no rail anywhere\n\
                Vramp in 0 PWL(0 0 10n 5)\n\
                Rin in mix 1k\n\
                Rload mix 0 1k\n\
                .model pull d_pullup\n\
                apull [mix] pull\n\
                .end\n";
    let (_, warnings) = supply_warnings_of(|| run(deck, 10e-9, 0.5e-9));
    let warning = the_only_warning(&warnings);
    println!("SUPPLY warning={warning}");
    assert!(
        warning.contains("no supply reaches boundary net"),
        "a PWL card is not a rail, got: {warning}"
    );
}

//=============================================================================
// Two rails is a refusal
//=============================================================================

#[test]
fn two_rails_reaching_one_boundary_are_refused() {
    let deck = "* a 1.8 V core rail and a 5 V I/O rail on one boundary net\n\
                Vcore vcore 0 DC 1.8\n\
                Vio vio 0 DC 5\n\
                Rcore mix vcore 10k\n\
                Rio mix vio 10k\n\
                .model pull d_pullup\n\
                apull [mix] pull\n\
                .end\n";
    let error = build_error(deck);
    println!("SUPPLY refusal={error}");
    let lowered = error.to_lowercase();
    assert!(
        lowered.contains("boundary net") && lowered.contains("'mix'"),
        "the refusal names the net, got: {error}"
    );
    assert!(
        error.contains("VCORE = 1.8 V") && error.contains("VIO = 5 V"),
        "the refusal names both rails and both levels, got: {error}"
    );
    assert!(
        error.contains(".param vcc=<volts>") && error.contains("vsup"),
        "the refusal names both fixes, got: {error}"
    );
}

/// The refusal is about ambiguity, not about having two rails: a deck that
/// states its supply is never asked which rail it meant.
#[test]
fn two_rails_with_an_explicit_supply_parameter_build() {
    let deck = "* two rails and a deck that says which supply the boundary uses\n\
                .param vcc=1.8\n\
                Vcore vcore 0 DC 1.8\n\
                Vio vio 0 DC 5\n\
                Rcore mix vcore 10k\n\
                Rio mix vio 10k\n\
                .model pull d_pullup\n\
                apull [mix] pull\n\
                .end\n";
    let (result, warnings) = supply_warnings_of(|| run(deck, 10e-9, 0.5e-9));
    assert_level(
        "two_rails_explicit_output",
        value_at(&result, "mix", 5e-9),
        1.8,
    );
    assert!(warnings.is_empty(), "nothing is derived: {warnings:?}");
}

//=============================================================================
// A PSpice U-device converts at its DPWR pin
//=============================================================================

/// Run `body` with every supply line it logs, notes included, collected,
/// deduplicated and sorted.
fn supply_lines_of<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
    let (value, lines) = log_capture::lines_logged(log::LevelFilter::Info, body);
    let mut lines: Vec<String> = lines
        .into_iter()
        .filter(|line| line.contains("boundary net"))
        .collect();
    lines.sort();
    lines.dedup();
    (value, lines)
}

/// A PSpice inverter on `line`, its input a 5 V pulse that rises at 10 ns,
/// after the cards in `header`.
fn u_inverter_deck(header: &str, line: &str) -> String {
    format!(
        "* PSpice U inverter\n\
         {header}\
         VIN in 0 PULSE(0 5 10n 1n 1n 50n 100n)\n\
         {line}\n\
         .model D0_GATE UGATE (TPLHTY=5n TPHLTY=5n)\n\
         .model IO_STD UIO (DRVH=96.4 DRVL=104)\n\
         RL out 0 10k\n\
         .end\n"
    )
}

/// The inverter's output before the input rises, and once its fall has
/// settled.
fn assert_inverter_swings(label: &str, result: &TransientResult, supply: f64) {
    assert_level(
        &format!("{label}_high"),
        value_at(result, "out", 5e-9),
        supply,
    );
    assert_level(&format!("{label}_low"), value_at(result, "out", 35e-9), 0.0);
}

#[test]
fn a_u_device_converts_at_its_dpwr_pin_whatever_vcc_says() {
    let deck = u_inverter_deck(
        ".param vcc=3.3\nVDD vdd 0 5\n",
        "U1 INV vdd 0 in out D0_GATE IO_STD",
    );
    let (result, lines) = supply_lines_of(|| run(&deck, 40e-9, 0.5e-9));
    assert_inverter_swings("u_dpwr_5v", &result, 5.0);
    assert_eq!(
        lines,
        [
            "supply for boundary net 'IN' is the DPWR pin of U1, net 'VDD' = 5 V, bound live",
            "supply for boundary net 'OUT' is the DPWR pin of U1, net 'VDD' = 5 V, bound live",
        ]
    );
}

/// PSpice's DIGIFPWR holds `$G_DPWR` at 5 V when the deck does not drive it.
#[test]
fn an_undriven_global_dpwr_converts_at_five_volts() {
    let deck = u_inverter_deck("", "U1 INV $G_DPWR $G_DGND in out D0_GATE IO_STD");
    let (result, lines) = supply_lines_of(|| run(&deck, 40e-9, 0.5e-9));
    assert_inverter_swings("u_global_dpwr", &result, 5.0);
    assert_eq!(
        lines,
        [
            "supply for boundary net 'IN' is the DPWR pin of U1 at 5 V",
            "supply for boundary net 'OUT' is the DPWR pin of U1 at 5 V",
        ]
    );
}

/// A library part takes its rails through `OPTIONAL:` pins: the global ones
/// unless its X line names others.
#[test]
fn a_library_part_converts_at_the_rail_its_optional_pins_reach() {
    let part = ".subckt INVS A Y\n\
                + optional: DPWR=$G_DPWR DGND=$G_DGND\n\
                U1 INV DPWR DGND A Y D0_GATE IO_STD\n\
                .ends\n";
    for (label, header, line, supply) in [
        (
            "part_global_rails",
            "VDD $G_DPWR 0 5\n",
            "X1 in out INVS",
            5.0,
        ),
        (
            "part_named_rails",
            "VDD vdd3 0 3.3\n",
            "X1 in out vdd3 0 INVS",
            3.3,
        ),
    ] {
        let deck = u_inverter_deck(&format!("{header}{part}"), line);
        let (result, lines) = supply_lines_of(|| run(&deck, 40e-9, 0.5e-9));
        assert_inverter_swings(label, &result, supply);
        assert!(
            lines
                .iter()
                .all(|line| line.contains("the DPWR pin of X1.U1")),
            "{label}: {lines:?}"
        );
    }
}

//=============================================================================
// A functional logic part drives its own level
//=============================================================================

/// A functional Buffer, its input a pulse between its own levels, driving a
/// one-bit DAC's digital input at `y`. `settings` are further instance
/// settings and `lines` further deck lines.
fn driven_deck(high: f64, low: f64, settings: &str, lines: &str) -> String {
    format!(
        "* a functional part driving a converter's digital input\n\
         {lines}\
         V1 a 0 PULSE({low} {high} 10n 1n 1n 50n 100n)\n\
         X1 a y RSPICE_FN_BUF VHIGH={high} VLOW={low} TD=0 TRISE=1n TFALL=1n {settings}\n\
         ADAC [y] null null null out dac1\n\
         .model dac1 dac\n\
         .end\n"
    )
}

/// The one converter on `node`.
fn record_on(deck: &str, node: &str) -> ConverterInsertion {
    let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}"));
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .unwrap_or_else(|error| panic!("{error}\n--- deck ---\n{deck}"));
    let mut here = circuit
        .converter_insertions()
        .iter()
        .filter(|record| record.boundary.eq_ignore_ascii_case(node));
    let record = here
        .next()
        .unwrap_or_else(|| panic!("no converter on {node}\n--- deck ---\n{deck}"))
        .clone();
    assert!(here.next().is_none(), "one converter on {node}");
    record
}

fn supply_of(record: &ConverterInsertion) -> (f64, ConverterSource) {
    let supply = record
        .supply
        .as_ref()
        .unwrap_or_else(|| panic!("a supply in {record:#?}"));
    (supply.level, supply.source.clone())
}

fn parameter_of(record: &ConverterInsertion, name: &str) -> f64 {
    record
        .parameters
        .iter()
        .find(|parameter| parameter.name == name)
        .map(|parameter| parameter.value)
        .unwrap_or_else(|| panic!("{name} in {record:#?}"))
}

/// The converter's supply is `part`'s VHIGH, `level`.
fn assert_driven(record: &ConverterInsertion, part: &str, level: f64) {
    match supply_of(record) {
        (
            supplied,
            ConverterSource::DrivingPart {
                part: named,
                level: stated,
            },
        ) if named.eq_ignore_ascii_case(part) && supplied == level && stated == level => {}
        other => panic!("expected the VHIGH of {part}, {level} V, got {other:?}"),
    }
}

fn assert_near(label: &str, observed: f64, expected: f64) {
    assert!(
        (observed - expected).abs() < 0.02,
        "{label} is {observed}, expected {expected}"
    );
}

/// A 1 V gate used to be read at half of a 3.3 V default nothing in the
/// circuit stated, so it never read high. The part states its own level, and
/// nothing is said of a supply.
#[test]
fn a_one_volt_gate_is_read_at_its_own_level_and_says_nothing() {
    let deck = driven_deck(1.0, 0.0, "", "");
    let (result, warnings) = supply_warnings_of(|| run(&deck, 300e-9, 1e-9));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_near(
        "output while the gate is high",
        value_at(&result, "out", 50e-9),
        0.5,
    );
    assert_near(
        "output while the gate is low",
        value_at(&result, "out", 90e-9),
        0.0,
    );
    let record = record_on(&deck, "y");
    assert_driven(&record, "X1", 1.0);
    assert_eq!(parameter_of(&record, "in_low"), 0.5);
    assert_eq!(parameter_of(&record, "in_high"), 0.5);
}

/// An open drain lets go of its high, so the pull-up's rail sets the net's
/// level: a 1.8 V pull-up is read at 0.9 V.
#[test]
fn an_open_drain_leaves_the_level_to_its_pull_up_rail() {
    let deck = driven_deck(5.0, 0.0, "OUTPUT=1", "VDD vdd 0 DC 1.8\nRPU y vdd 10k\n");
    let record = record_on(&deck, "y");
    match supply_of(&record) {
        (level, ConverterSource::Inferred { source, .. })
            if level == 1.8 && source.eq_ignore_ascii_case("VDD") => {}
        other => panic!("expected the pull-up's rail, got {other:?}"),
    }
    assert!((parameter_of(&record, "in_low") - 0.9).abs() < 1e-12);
}

/// Tri-state outputs of one level share a bus: whichever drives it drives
/// that level.
#[test]
fn tri_state_outputs_of_one_level_share_a_net() {
    let deck = "* two tri-state buffers of one level on one net\n\
                V1 a 0 PULSE(0 1.5 10n 1n 1n 50n 100n)\n\
                VE1 e1 0 DC 1.5\n\
                VE2 e2 0 DC 0\n\
                X1 a e1 y RSPICE_FN_TRISTATE VHIGH=1.5 VLOW=0\n\
                X2 a e2 y RSPICE_FN_TRISTATE VHIGH=1.5 VLOW=0\n\
                ADAC [y] null null null out dac1\n\
                .model dac1 dac\n\
                .end\n";
    let record = record_on(deck, "y");
    assert_driven(&record, "X1", 1.5);
    assert_eq!(parameter_of(&record, "in_low"), 0.75);
}

/// Parts driving one net at different levels leave no one level to read it
/// at, and the refusal names both.
#[test]
fn parts_driving_one_net_at_different_levels_are_refused_by_name() {
    let deck = driven_deck(1.0, 0.0, "", "X2 a y RSPICE_FN_BUF VHIGH=5 VLOW=0\n");
    let error = build_error(&deck).to_ascii_lowercase();
    assert!(
        error.contains("x1 at 1 v") && error.contains("x2 at 5 v"),
        "{error}"
    );
}

/// The deck's own supply parameter outranks the part, so the author can
/// always say: a 1 V gate read at half of `.param vcc=5` never reads high.
#[test]
fn an_explicit_supply_parameter_outranks_the_driving_part() {
    let deck = driven_deck(1.0, 0.0, "", ".param vcc=5\n");
    let (result, warnings) = supply_warnings_of(|| run(&deck, 300e-9, 1e-9));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_near("output", value_at(&result, "out", 50e-9), 0.0);
    match supply_of(&record_on(&deck, "y")) {
        (level, ConverterSource::Parameter(name)) if level == 5.0 && name == "vcc" => {}
        other => panic!("expected .param vcc, got {other:?}"),
    }
}

/// A swing that does not start at ground is read at its midpoint: 0.5 V to
/// 1.5 V at 1 V, which half of 1.5 V would not be.
#[test]
fn a_swing_off_ground_is_read_at_its_midpoint() {
    let deck = driven_deck(1.5, 0.5, "", "");
    let (result, warnings) = supply_warnings_of(|| run(&deck, 300e-9, 1e-9));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_near(
        "output while the part is high",
        value_at(&result, "out", 50e-9),
        0.5,
    );
    assert_near(
        "output while the part is low",
        value_at(&result, "out", 90e-9),
        0.0,
    );
    let record = record_on(&deck, "y");
    assert_driven(&record, "X1", 1.5);
    assert_eq!(parameter_of(&record, "in_low"), 1.0);
    assert_eq!(parameter_of(&record, "in_high"), 1.0);
}

/// The run's converter report states the level each stock bridge works at and
/// what set it: the driving part's swing, or ngspice's default supply where
/// nothing states one.
#[test]
fn the_report_states_the_levels_a_stock_bridge_uses() {
    let headlines = |deck: &str| {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let circuit = Engine::default().build_circuit(&netlist).expect("builds");
        circuit
            .converter_report()
            .iter()
            .map(|group| group.headline())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        headlines(&driven_deck(1.0, 0.0, "", "")),
        [
            "1 analog-to-digital converter, adc_bridge (ngspice auto-bridge at the driving part's \
          levels: threshold 500 mV)"
        ]
    );
    assert_eq!(
        headlines(&driven_deck(1.5, 0.5, "", "")),
        [
            "1 analog-to-digital converter, adc_bridge (ngspice auto-bridge at the driving part's \
          levels: threshold 1 V)"
        ]
    );
    let undriven = "* a pull-up driving a net nothing powers\n\
                    R1 mix 0 1k\n\
                    APULL [mix] pull\n\
                    .model pull d_pullup\n\
                    .end\n";
    assert_eq!(
        headlines(undriven),
        ["1 digital-to-analog converter, dac_bridge (ngspice auto-bridge default: 0 to 3.3 V)"]
    );
}

/// ngspice gives an auto-bridge template one number, the supply above ground,
/// in every `%g`, whether the template is the general one or a family's. So
/// `'%g/2'` under a part driving 0.5 V to 1.5 V is 0.75 V, as it is in ngspice
/// under `.param vcc=1.5`, and not the swing's 1 V midpoint: a net resting at
/// 0.9 V, between the two, reads high through the template and low through the
/// bridge RSpice inserts itself. The run says so, except of a template that
/// takes nothing from the supply.
#[test]
fn a_template_is_given_one_supply_above_ground_as_ngspice_gives_it() {
    use rspice_core::netlist::XspiceAutoBridgeTemplate;

    let (high, low): (f64, f64) = (1.5, 0.5);
    let resting = 0.9;
    let (from_ground, midpoint) = (high / 2.0, (high + low) / 2.0);
    assert!(from_ground < resting && resting < midpoint);
    // The divider the load makes with the part's output holds the net between
    // the two thresholds while the part drives high.
    let output = |template: Option<&str>, low: f64| {
        let deck = driven_deck(
            high,
            low,
            &format!("ROUT={}", high - resting),
            "IL y 0 DC 1\n",
        );
        let mut netlist = Netlist::parse(&deck).expect("deck parses");
        if let Some(levels) = template {
            netlist
                .options
                .auto_bridge_templates
                .push(XspiceAutoBridgeTemplate {
                    key: "auto_bridge_d_in".into(),
                    setup_card: format!(".model auto_adc adc_bridge({levels})"),
                    device_card: "auto_adc%d [ %s ] [ %s ] auto_adc".into(),
                    max_nodes: None,
                });
        }
        let (result, warnings) = supply_warnings_of(|| {
            Engine::default()
                .run_tran(&netlist, 60e-9, 1e-9)
                .unwrap_or_else(|error| panic!("{error}\n--- deck ---\n{deck}"))
        });
        assert_near("the resting level", value_at(&result, "y", 50e-9), resting);
        (value_at(&result, "out", 50e-9), warnings)
    };
    let supplied = "in_low='%g/2' in_high='%g/2'";

    let (native, warnings) = output(None, low);
    assert_near("RSpice's own bridge", native, 0.0);
    assert!(warnings.is_empty(), "{warnings:?}");

    let (templated, warnings) = output(Some(supplied), low);
    assert_near("a template given the supply", templated, 0.5);
    let warning = the_only_warning(&warnings);
    assert!(
        warning
            .to_ascii_lowercase()
            .contains("driven by x1 between 0.5 v and 1.5 v")
            && warning.contains("vcc = 1.5 V"),
        "{warning}"
    );

    let (own, warnings) = output(Some("in_low=1 in_high=1"), low);
    assert_near("a template with its own levels", own, 0.0);
    assert!(warnings.is_empty(), "{warnings:?}");

    let (_, warnings) = output(Some(supplied), 0.0);
    assert!(warnings.is_empty(), "a swing from ground: {warnings:?}");
}

/// A Verilog input reads a functional part through the built-in A/D, whose
/// thresholds take the part's swing: 0 V to 1 V meets them at 0.5 V, and
/// 0.5 V to 1.5 V at 1 V.
#[test]
fn a_verilog_input_reads_a_driving_part_at_its_midpoint() {
    let directory = TempDirectory::new("driven-hdl");
    let model = directory.write(
        "rd.va",
        "module rd(a, q);\n input a;\n output q;\n assign q = a;\nendmodule\n",
    );
    for (high, low, threshold) in [(1.0, 0.0, 0.5), (1.5, 0.5, 1.0)] {
        let deck = format!(
            "* a functional part driving a Verilog input\n\
             V1 a 0 PULSE({low} {high} 10n 1n 1n 50n 100n)\n\
             X1 a y RSPICE_FN_BUF VHIGH={high} VLOW={low}\n\
             X2 y q rd\n\
             .va \"{}\" rd\n\
             RQ q 0 1meg\n\
             .end\n",
            slashed(&model)
        );
        let record = record_on(&deck, "y");
        assert_driven(&record, "X1", high);
        assert_eq!(parameter_of(&record, "vthi"), threshold, "{deck}");
        assert_eq!(parameter_of(&record, "vtlo"), threshold, "{deck}");
    }
}

/// An authored connect module converts by its own body: its thresholds are
/// its own, and a supply it reads comes through a port bound to a net, never
/// the level the build resolves. So a part's swing off ground has nothing to
/// be told to it, and the boundary runs: 0.5 V to 1.5 V crosses the body's
/// own 1.2 V and 0.8 V.
#[test]
fn an_authored_connect_module_reads_a_swing_off_ground_by_its_own_body() {
    let directory = TempDirectory::new("driven-authored");
    let source = directory.write(
        "rx.vams",
        "`include \"disciplines.vams\"\n\
         `timescale 1ns/1ps\n\
         module rx(in, o); input in; output o; reg o; initial o = 0; always @(in) o = in; endmodule\n\
         connectmodule a2d_h(a, d); input a; output d; electrical a; logic d; reg d;\n\
         \x20 parameter real vhi = 1.2, vlo = 0.8;\n\
         \x20 initial d = 0;\n\
         \x20 always @(cross(V(a) - vhi, +1)) d = 1;\n\
         \x20 always @(cross(V(a) - vlo, -1)) d = 0;\n\
         endmodule\n\
         connectmodule d2a_s(d, a); input d; output a; logic d; electrical a;\n\
         \x20 analog V(a) <+ transition(d ? 2.0 : 0.0, 0, 1n);\n\
         endmodule\n\
         connectrules mine; connect a2d_h; connect d2a_s; endconnectrules\n",
    );
    let deck = format!(
        "* a functional swing off ground into an authored connect module\n\
         .hdl \"{}\" module=rx\n\
         .options connectrules=mine\n\
         V1 a 0 PULSE(0.5 1.5 10n 1n 1n 50n 100n)\n\
         X1 a y RSPICE_FN_BUF VHIGH=1.5 VLOW=0.5 TD=0 TRISE=1n TFALL=1n\n\
         X2 y o rx\n\
         RO o 0 1meg\n\
         .end\n",
        slashed(&source)
    );
    let result = run(&deck, 150e-9, 0.5e-9);
    assert_near(
        "output while the part is high",
        value_at(&result, "o", 50e-9),
        2.0,
    );
    assert_near(
        "output while the part is low",
        value_at(&result, "o", 90e-9),
        0.0,
    );
}
