//! The energy ledger and the efficiency report: each device's power from its own terminal
//! currents, integrated over the run, summing to zero by Tellegen's theorem, and read over a
//! window as averages, RMS and peak currents.

use rspice_core::engine::{
    EfficiencyPick, EfficiencyReport, EfficiencyWindow, Engine, SimulationConfig,
    TransientEnergyLedger, TransientResult,
};
use rspice_core::netlist::{EfficiencyOptions, Netlist};

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, max_step)
        .expect("transient solves")
}

fn ledger(result: &TransientResult) -> &TransientEnergyLedger {
    result
        .energy
        .as_ref()
        .expect("a deck asking for a report keeps a ledger")
}

fn report(result: &TransientResult) -> &EfficiencyReport {
    ledger(result)
        .report
        .as_ref()
        .expect("the run reports over its own window")
}

fn dissipation(report: &EfficiencyReport, name: &str) -> f64 {
    report
        .devices
        .iter()
        .find(|device| device.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("{name} is in the report"))
        .dissipation
}

/// The device a pick names, in lower case.
fn picked(pick: &EfficiencyPick) -> Option<String> {
    pick.device().map(str::to_ascii_lowercase)
}

/// The checksum as a fraction of the power through the circuit.
fn relative_checksum(report: &EfficiencyReport) -> f64 {
    let through: f64 = report
        .devices
        .iter()
        .map(|device| device.dissipation.abs())
        .sum();
    report.checksum.abs() / (0.5 * through * report.span())
}

const CCM_BUCK: &str = "\
* ccm buck, 500 kHz, 12 V to about 6 V into 1 ohm
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 0.99u 2u)
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 10u
c1 out 0 10u
rload out 0 1
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 2m steady
.end
";

const DCM_BUCK: &str = "\
* dcm buck: the inductor current falls to zero before each cycle ends
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 0.39u 2u)
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 4.7u
c1 out 0 2u
rload out 0 50
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 3m steady
.end
";

const BOOST: &str = "\
* boost, 500 kHz, 5 V to about 10 V
vin in 0 5
vg g 0 pulse(0 5 0 10n 10n 0.99u 2u)
l1 in sw 2.2u
s1 sw 0 g 0 swm
d1 sw out dmod
c1 out 0 4.7u
rload out 0 4
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 2m steady
.end
";

const FLYBACK: &str = "\
* flyback with coupled windings, 200 kHz
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 1.49u 5u)
lp in drain 20u
ls 0 sec 20u
k1 lp ls 0.98
s1 drain 0 g 0 swm
rsn drain snub 50
csn snub 0 1n
d1 sec out dmod
c1 out 0 22u
rload out 0 10
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 4m steady
.end
";

const SOFT_START_BUCK: &str = "\
* voltage-mode buck closing its loop on a soft-start reference
vin in 0 12
vref ref 0 pwl(0 0 200u 5)
vramp ramp 0 pulse(0 1 0 1.98u 10n 10n 2u)
gerr 0 ea ref out 0.2m
rea ea 0 1meg
rz ea z 20k
cz z 0 2n
s1 in sw ea ramp swm
d1 0 sw dmod
l1 sw out 10u
c1 out 0 10u
rload out 0 2
.model swm sw(ron=0.01 roff=1meg vt=0)
.model dmod d(is=1e-9 rs=0.01)
.options effinput=vin
.tran 0 3m steady
.end
";

const HYSTERETIC_BUCK: &str = "\
* hysteretic buck: it clocks itself, so the switching node clocks the run
vin in 0 12
vref ref 0 5
s1 in sw ref fb swm
d1 0 sw dmod
l1 sw out 10u
c1 out x 10u
resr x 0 0.05
rload out 0 5
rf out fb 1
.model swm sw(ron=0.01 roff=1meg vt=0 vh=0.05)
.model dmod d(is=1e-9 rs=0.01)
.options ststnode=sw effinput=vin
.tran 0 3m uic steady
.end
";

#[test]
fn every_switcher_s_energies_sum_to_zero_over_its_steady_window() {
    for (deck, tstop, max_step) in [
        (CCM_BUCK, 2e-3, 50e-9),
        (DCM_BUCK, 3e-3, 50e-9),
        (BOOST, 2e-3, 50e-9),
        (FLYBACK, 4e-3, 100e-9),
        (SOFT_START_BUCK, 3e-3, 50e-9),
        (HYSTERETIC_BUCK, 3e-3, 10e-9),
    ] {
        let title = deck.lines().next().unwrap_or_default();
        let result = run(deck, tstop, max_step);
        let report = report(&result);
        assert_eq!(report.window_kind, EfficiencyWindow::SteadyState, "{title}");
        assert!(
            report.uncovered.is_empty(),
            "{title}: {:?}",
            report.uncovered
        );
        assert!(
            report.checksum_holds(),
            "{title}: checksum {} J against {} J",
            report.checksum,
            report.checksum_tolerance
        );
        assert!(
            relative_checksum(report) < 1e-6,
            "{title}: {}",
            relative_checksum(report)
        );
        assert_eq!(picked(&report.input).as_deref(), Some("vin"), "{title}");
        assert_eq!(picked(&report.load).as_deref(), Some("rload"), "{title}");
        let efficiency = report.efficiency.expect("input and load are settled");
        assert!(
            efficiency > 0.5 && efficiency < 1.0,
            "{title}: {efficiency}"
        );
        // The load is the resistor the report names, and its power is V^2/R on average.
        assert!(dissipation(report, "rload") > 0.0, "{title}");
    }
}

#[test]
fn a_dcm_inductor_stores_nothing_over_whole_cycles() {
    // Its current starts and ends every cycle at zero, so over whole cycles it gains only what
    // the backward-Euler steps leaving the gate's edges damp, however coarsely the run steps
    // across the diode turning off.
    let result = run(DCM_BUCK, 3e-3, 3e-3 / 50.0);
    let report = report(&result);
    let input = report.input_power.expect("vin is the input");
    let inductor = dissipation(report, "l1");
    assert!(
        inductor.abs() < 1e-4 * input,
        "{inductor} W against {input} W in"
    );
}

#[test]
fn an_unsettled_self_clocked_run_reports_over_its_node_s_last_period() {
    // Stopped one cycle after its start-up, the hysteretic buck has a period but no window. Its
    // cycles repeat from about 55 us, to well inside SSTOL, so a 100 us run finds its window.
    let deck = HYSTERETIC_BUCK.replace(".tran 0 3m uic steady", ".tran 0 60u uic steady");
    let result = run(&deck, 60e-6, 10e-9);
    let steady = result
        .steady_state
        .as_ref()
        .expect("the run counts its cycles");
    assert_eq!(steady.window, None);
    let period = steady.period.expect("the switching node has crossed");
    let report = report(&result);
    assert_eq!(report.window_kind, EfficiencyWindow::LastPeriod);
    assert!((report.window.1 - 60e-6).abs() < 1e-15);
    assert!((report.span() - period).abs() < 1e-12 * period);
    assert!(report.checksum_holds(), "{}", report.checksum);
}

#[test]
fn a_pulsed_gate_drive_is_drive_power_never_the_input() {
    let result = run(CCM_BUCK, 2e-3, 50e-9);
    let report = report(&result);
    let ledger = ledger(&result);
    let gate = ledger
        .device("vg")
        .expect("the gate drive is in the ledger");
    assert!(ledger.devices[gate].periodic);
    assert_eq!(picked(&report.input).as_deref(), Some("vin"));
    // The gate drives only the switch's control, which draws nothing.
    assert!(report.drive_power.abs() < 1e-9, "{}", report.drive_power);
}

#[test]
fn a_resistor_charging_a_capacitor_takes_half_the_energy_the_source_gives() {
    // Over a chosen window long against RC, the source gives C V^2, the resistor turns half of
    // it to heat and the capacitor stores the other half.
    let deck = "\
* rc charge
v1 in 0 pwl(0 0 1n 10)
r1 in out 1k
c1 out 0 1u
.options effinput=v1 effload=r1
.tran 0 20m
.end
";
    let result = run(deck, 20e-3, 20e-6);
    let ledger = ledger(&result);
    let report = ledger
        .report(
            (0.0, 20e-3),
            EfficiencyWindow::Chosen,
            &EfficiencyOptions::default(),
        )
        .expect("the window is the run");
    let stored = 0.5 * 1e-6 * 10.0 * 10.0;
    let span = report.span();
    assert!((dissipation(&report, "c1") * span - stored).abs() < 1e-3 * stored);
    assert!((dissipation(&report, "r1") * span - stored).abs() < 1e-3 * stored);
    assert!((dissipation(&report, "v1") * span + 2.0 * stored).abs() < 1e-3 * stored);
    assert!((report.stored_energy_change - stored).abs() < 1e-3 * stored);
    assert!(report.checksum_holds(), "{}", report.checksum);
}

#[test]
fn an_ideal_switch_pwm_into_a_resistor_matches_the_analytic_power() {
    // The gate's edges are instants: the switch is on for exactly 4 us of every 10 us.
    let deck = "\
* ideal switch pwm into a resistor
vin in 0 10
vg g 0 pwl(0 5 4u 5 4u 0 10u 0 10u 5) r=0
s1 in out g 0 swm
rload out 0 10
.model swm sw(ron=0.01 roff=1g vt=2.5)
.options effinput=vin effload=rload
.tran 0 100u
.end
";
    let result = run(deck, 100e-6, 1e-6);
    let report = report(&result);
    assert_eq!(report.window_kind, EfficiencyWindow::LastPeriod);
    let (start, end) = report.window;
    assert!((start - 90e-6).abs() < 1e-12 && (end - 100e-6).abs() < 1e-12);
    let on = 10.0 * 10.0 * 10.0 / (10.01_f64 * 10.01);
    let off = 10.0 * 10.0 * 10.0 / ((1e9_f64 + 10.0) * (1e9 + 10.0));
    let analytic = 0.4 * on + 0.6 * off;
    let load = dissipation(report, "rload");
    assert!(
        (load - analytic).abs() < 1e-9 * analytic,
        "{load} W against {analytic} W"
    );
    assert!(report.checksum_holds(), "{}", report.checksum);
}

const BJT_STAGE: &str = "\
* common-emitter stage with charge, series resistances and a split base-collector capacitance
vcc vcc 0 10
vin in 0 sin(0.75 0.05 100k)
rbias in b 1k
q1 c b 0 qn
rc vcc c 2k
.model qn npn(is=1e-15 bf=100 br=2 rb=50 rc=5 re=1 cje=2p cjc=1p xcjc=0.5 tf=0.3n tr=10n
+ cjs=0.5p vaf=50)
.options effinput=vcc effload=rc
.tran 0 50u
.end
";

const MOSFET_INVERTERS: &str = "\
* level 1 and level 3 inverters with series resistances and overlap capacitance
vdd vdd 0 5
vg g 0 pulse(0 5 0 20n 20n 0.48u 1u)
rd1 vdd d1 1k
m1 d1 g 0 0 n1 l=1u w=10u
rd3 vdd d3 1k
m3 d3 g 0 0 n3 l=1u w=10u
.model n1 nmos(level=1 vto=1 kp=50u rd=5 rs=5 cgso=1n cgdo=1n cbd=10f cbs=10f lambda=0.02)
.model n3 nmos(level=3 vto=1 kp=50u rd=5 rs=5 cgso=1n cgdo=1n cbd=10f cbs=10f)
.options effinput=vdd effload=rd1
.tran 0 10u
.end
";

const JFET_STAGE: &str = "\
* jfet stage with series resistances and gate capacitance
vdd vdd 0 10
vg g 0 sin(-1 0.5 100k)
rd vdd d 2k
j1 d g 0 jn
.model jn njf(vto=-2 beta=1m rd=10 rs=10 cgs=2p cgd=1p lambda=0.01)
.options effinput=vdd effload=rd
.tran 0 50u
.end
";

const CONTROLLED_SOURCES: &str = "\
* every controlled source and a behavioural source, each into its own resistor
vin in 0 sin(0 1 10k)
vs in a 0
r1 a 0 1k
e1 b 0 a 0 2
rb b 0 1k
f1 0 c vs 3
rc c 0 500
g1 0 d a 0 1m
rd d 0 2k
h1 e 0 vs 1k
re e 0 1k
b1 f 0 v=v(a)*v(a)
rf f 0 1k
b2 0 h i=v(a)*1m
rh h 0 1k
.options effinput=vin effload=rb
.tran 0 200u
.end
";

#[test]
fn transistors_and_controlled_sources_keep_the_checksum() {
    for (deck, tstop, max_step, devices) in [
        (BJT_STAGE, 50e-6, 50e-9, &["q1"][..]),
        (MOSFET_INVERTERS, 10e-6, 10e-9, &["m1", "m3"][..]),
        (JFET_STAGE, 50e-6, 50e-9, &["j1"][..]),
        (
            CONTROLLED_SOURCES,
            200e-6,
            1e-6,
            &["e1", "f1", "g1", "h1", "b1", "b2"][..],
        ),
    ] {
        let title = deck.lines().next().unwrap_or_default();
        let result = run(deck, tstop, max_step);
        let report = report(&result);
        assert_eq!(report.window_kind, EfficiencyWindow::LastPeriod, "{title}");
        assert!(
            report.uncovered.is_empty(),
            "{title}: {:?}",
            report.uncovered
        );
        assert!(
            report.checksum_holds(),
            "{title}: checksum {} J against {} J, {} of the power through it",
            report.checksum,
            report.checksum_tolerance,
            relative_checksum(report)
        );
        for device in devices {
            // A transistor dissipates; a controlled source delivers its load's power.
            let power = dissipation(report, device);
            assert!(
                power.is_finite() && power != 0.0,
                "{title}: {device} {power}"
            );
        }
    }
}

const VDMOS_BUCK: &str = "\
* vdmos buck, 250 kHz, 12 V to about 6 V into 2 ohm
vin in 0 12
vg gd sw pulse(0 10 0 20n 20n 1.96u 4u)
rg gd g 4.7
m1 in g sw nm
d1 0 sw dmod
l1 sw out 22u
c1 out 0 22u
rload out 0 2
.model nm vdmos(vto=3 kp=8 rd=20m rs=10m cgdmax=800p cgdmin=60p a=0.6 cgs=900p cjo=400p is=1e-11 rb=20m)
.model dmod d(is=1e-9 rs=0.01 cjo=100p)
.tran 0 2m steady
.end
";

/// LTspice 26.1.1's average power in the VDMOS buck's switch and diode over RSpice's
/// steady-state window, in watts.
const M1_LTSPICE: f64 = 0.2408177;
const D1_LTSPICE: f64 = 0.8237547;

#[test]
fn a_vdmos_buck_s_switch_loses_what_ltspice_says_it_does() {
    let result = run(VDMOS_BUCK, 2e-3, 40e-9);
    let report = report(&result);
    assert!(report.uncovered.is_empty(), "{:?}", report.uncovered);
    assert!(
        report.checksum_holds(),
        "checksum {} J against {} J",
        report.checksum,
        report.checksum_tolerance
    );
    // LTspice 26.1.1's .MEAS AVG of the device's terminal power over the same window, at the
    // same step ceiling.
    let input = report.input_power.expect("vin is the input");
    for (device, ltspice) in [("m1", M1_LTSPICE), ("d1", D1_LTSPICE)] {
        let power = dissipation(report, device);
        assert!(
            (power - ltspice).abs() < 2e-3 * input,
            "{device}: {power} W, LTspice {ltspice} W, of {input} W in"
        );
    }
}

const COMPACT_STAGE: &str = "\
* {family}: a pulsed gate into a resistor and a capacitor
vdd vdd 0 1.8
vg g 0 pulse(0 1.8 0 1n 1n 9n 20n)
rd vdd d 20k
cl d 0 20f
m1 d g 0 0 nmod w=10u l=1u
.model nmod nmos {card}
.options effinput=vdd effload=rd
.end
";

#[test]
fn compact_models_keep_the_checksum() {
    use rspice_core::engine::SpiceDialect;
    // LEVEL=55 is BSIM3-SOI FD in ngspice; the Best dialect runs it on EKV 2.6.
    for (family, card, dialect) in [
        ("BSIM3", "level=8", SpiceDialect::BestAvailable),
        ("BSIM4", "level=54 version=4.8", SpiceDialect::BestAvailable),
        ("B3SOI FD", "level=55", SpiceDialect::Ngspice),
        ("B3SOI DD", "level=56", SpiceDialect::BestAvailable),
        ("B3SOI PD", "level=57", SpiceDialect::BestAvailable),
    ] {
        let deck = COMPACT_STAGE
            .replace("{family}", family)
            .replace("{card}", card);
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_tran(&netlist, 100e-9, 0.2e-9)
            .expect("transient solves");
        let report = report(&result);
        assert_eq!(report.window_kind, EfficiencyWindow::LastPeriod, "{family}");
        assert!(
            report.uncovered.is_empty(),
            "{family}: {:?}",
            report.uncovered
        );
        assert!(
            report.checksum_holds(),
            "{family}: checksum {} J against {} J, {} of the power through it",
            report.checksum,
            report.checksum_tolerance,
            relative_checksum(report)
        );
        let power = dissipation(report, "m1");
        assert!(power > 0.0, "{family}: m1 {power} W");
    }
}

#[test]
fn a_core_s_windings_carry_its_power() {
    for (title, windings, load) in [
        ("one winding", "l1 2 0 200\nk1 l1 1 nlcore\n", "r1"),
        (
            "two windings",
            "l1 2 0 200\nl2 3 0 100\nr2 3 0 1k\nk1 l1 l2 1 nlcore\n",
            "r2",
        ),
    ] {
        let deck = format!(
            "* a nonlinear core, {title}\nvs 1 0 sin(0 1 1k)\nr1 1 2 1k\n{windings}\
             .model nlcore core gap=.1 path=1 area=1e-4\n\
             .options effinput=vs effload={load}\n.end\n"
        );
        let result = run(&deck, 2e-3, 2e-6);
        let report = report(&result);
        assert!(
            report.uncovered.is_empty(),
            "{title}: {:?}",
            report.uncovered
        );
        assert!(
            report.checksum_holds(),
            "{title}: checksum {} J against {} J",
            report.checksum,
            report.checksum_tolerance
        );
    }
}

#[test]
fn a_transmission_line_delivers_what_its_ports_take_in() {
    for (title, line) in [
        ("lossless", "t1 a 0 b 0 z0=50 td=1n"),
        (
            "lossy",
            "o1 a 0 b 0 lline\n.model lline ltra r=1 l=250n g=0 c=100p len=1",
        ),
    ] {
        let deck = format!(
            "* a {title} line between two resistors\n\
             vs s 0 pulse(0 1 0 1n 1n 9n 20n)\nrs s a 25\n{line}\nrl b 0 100\n\
             .options effinput=vs effload=rl\n.end\n"
        );
        let result = run(&deck, 200e-9, 0.1e-9);
        let report = report(&result);
        assert!(
            report.uncovered.is_empty(),
            "{title}: {:?}",
            report.uncovered
        );
        assert!(
            report.checksum_holds(),
            "{title}: checksum {} J against {} J",
            report.checksum,
            report.checksum_tolerance
        );
    }
}

#[test]
fn a_report_naming_a_device_the_circuit_lacks_is_refused_before_it_solves() {
    let deck = "\
* no such load
v1 in 0 1
r1 in 0 1k
.options effload=rmissing
.tran 0 1m
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-3, 1e-5)
        .expect_err("the load is not a device");
    assert!(error.to_string().contains("EFFLOAD"), "{error}");
}

#[test]
fn the_result_document_carries_the_report_as_numbers() {
    use rspice_core::execution::result_document::ScalarValue;
    use rspice_core::execution::{AnalysisInstanceId, AnalysisKind, AnalysisResultDocument};
    let result = run(CCM_BUCK, 2e-3, 50e-9);
    let report = report(&result);
    let document = AnalysisResultDocument::from_transient(
        AnalysisInstanceId::new(AnalysisKind::Tran, 0),
        &result,
        None,
        vec![],
    )
    .expect("the transient makes a document")
    .build()
    .expect("the document builds");
    let restored =
        AnalysisResultDocument::from_json(&document.to_json().expect("the document serializes"))
            .expect("the document reads back");
    assert_eq!(document, restored);
    let scalar = |name: &str| {
        let scalar = document
            .scalars()
            .iter()
            .find(|scalar| scalar.name() == name)
            .unwrap_or_else(|| panic!("{name} is a scalar"));
        match scalar.value() {
            ScalarValue::Real { value: Some(value) } => *value,
            other => panic!("{name} is {other:?}"),
        }
    };
    assert_eq!(scalar("efficiency"), report.efficiency.expect("settled"));
    assert_eq!(scalar("energy_checksum"), report.checksum);
    assert_eq!(scalar("dissipation(rload)"), dissipation(report, "rload"));
    // Every scalar is a number, so a flat table carries the report.
    assert!(
        document
            .scalars()
            .iter()
            .all(|scalar| matches!(scalar.value(), ScalarValue::Real { .. }))
    );
}

#[test]
fn a_stored_run_keeps_its_ledger_and_an_older_one_reads_as_having_none() {
    use rspice_core::engine::{decode_transient_shell, encode_transient_shell};
    let result = run(CCM_BUCK, 2e-3, 50e-9);
    let shell =
        decode_transient_shell(&encode_transient_shell(&result)).expect("the shell decodes");
    assert_eq!(shell.energy, result.energy);
    assert!(
        shell
            .energy
            .as_ref()
            .is_some_and(|ledger| ledger.report.is_some())
    );
    // A shell written before the ledger was stored: version 3, the same bytes without it.
    let mut older = result.clone();
    older.energy = None;
    let mut bytes = encode_transient_shell(&older);
    assert_eq!(bytes.pop(), Some(0), "no ledger is one empty option");
    bytes[0] = 3;
    let shell = decode_transient_shell(&bytes).expect("a version-3 shell decodes");
    assert_eq!(shell.energy, None);
    assert_eq!(shell.steady_state, result.steady_state);
}

#[test]
fn a_plain_transient_keeps_no_ledger() {
    let result = run(
        "* plain\nv1 in 0 1\nr1 in 0 1k\n.tran 0 1m\n.end\n",
        1e-3,
        1e-5,
    );
    assert!(result.energy.is_none());
}
