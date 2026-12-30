//! Native VDMOS power devices in periodic steady state and the periodic
//! small-signal analyses around it.
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::{PssConfig, PssResult};
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::{Netlist, NoAbort};

fn orbit(deck: &str, config: PssConfig) -> PssResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_pss_with_abort(&netlist, config, &NoAbort)
        .unwrap_or_else(|error| panic!("PSS solves: {error}"))
        .result
}

fn trace<'a>(result: &'a PssResult, node: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("{node} is in {:?}", result.node_names));
    &result.waveforms[index].values
}

/// The orbit's value at `time`, read linearly between its samples.
fn at(result: &PssResult, node: &str, time: f64) -> f64 {
    let values = trace(result, node);
    let after = result
        .time
        .partition_point(|&sample| sample < time)
        .clamp(1, result.time.len() - 1);
    let (t0, t1) = (result.time[after - 1], result.time[after]);
    values[after - 1] + (values[after] - values[after - 1]) * (time - t0) / (t1 - t0)
}

/// The mean over the period, by the trapezoid rule on the orbit's samples.
fn mean(result: &PssResult, node: &str) -> f64 {
    let values = trace(result, node);
    let area: f64 = result
        .time
        .windows(2)
        .zip(values.windows(2))
        .map(|(time, value)| (time[1] - time[0]) * (value[0] + value[1]) / 2.0)
        .sum();
    area / (result.time[result.time.len() - 1] - result.time[0])
}

/// A switch charges a VDMOS's drain through 1 kΩ for half of each 1 µs
/// period; the device, on at 3 V, pulls it down. The switch sends it to
/// event shooting.
const SWITCHED_LOAD: &str = "switched vdmos load\n\
    Vlo lo 0 PULSE(0 1 0 10n 10n 490n 1u)\n\
    Vin in 0 DC 5\n\
    S1 in a lo 0 swm\n\
    R1 a out 1k\n\
    C1 out 0 100p\n\
    Vg g 0 DC 3\n\
    M1 out g 0 0 vd\n\
    .model vd VDMOS(Vto=2 Kp=0.1)\n\
    .model swm SW(Ron=1 Roff=1Meg Vt=0.5 Vh=0.01)\n\
    .end\n";

/// QSPICE's last period of `.tran 0 60u` at a 0.5 ns maximum step: the
/// output's mean and its value 0.1, 0.4 and 0.75 µs into the period.
const QSPICE_SWITCHED_LOAD_MEAN: f64 = 0.025_386_1;
const QSPICE_SWITCHED_LOAD_AT: [(f64, f64); 3] = [
    (0.1e-6, 0.050_730_0),
    (0.4e-6, 0.050_730_0),
    (0.75e-6, 4.995_08e-5),
];

#[test]
fn event_shooting_settles_a_switched_vdmos_load_where_qspice_does() {
    let result = orbit(SWITCHED_LOAD, PssConfig::new(1.0e6));
    let ours = mean(&result, "out");
    assert!(
        (ours - QSPICE_SWITCHED_LOAD_MEAN).abs() <= 5.0e-4 * QSPICE_SWITCHED_LOAD_MEAN,
        "the mean output is {ours} V against QSPICE's {QSPICE_SWITCHED_LOAD_MEAN} V"
    );
    for (time, qspice) in QSPICE_SWITCHED_LOAD_AT {
        let ours = at(&result, "out", time);
        assert!(
            (ours - qspice).abs() <= 5.0e-4 * QSPICE_SWITCHED_LOAD_AT[0].1,
            "at {time} s the output is {ours} V against QSPICE's {qspice} V"
        );
    }
}

/// A buck whose free-wheeling path is a VDMOS's body diode: the device's gate
/// is tied to its source, so its channel is off, and its channel noise is
/// exactly zero for part of the period and not for the rest.
const BODY_DIODE_BUCK: &str = "body-diode buck\n\
    Vin in 0 12\n\
    Vc vc 0 0.45\n\
    Vramp ramp 0 PULSE(0 1 0 9.99u 10n 0 10u)\n\
    S1 in sw vc ramp swm\n\
    M2 sw 0 0 0 pwr\n\
    L1 sw x 22u\n\
    RL x out 20m\n\
    C1 out y 22u\n\
    RC y 0 20m\n\
    Rload out 0 2\n\
    Rsn sw z 100\n\
    Csn z 0 1n\n\
    .model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)\n\
    .model pwr VDMOS(Vto=2.5 Kp=30 Lambda=0.01 Rd=12m Rs=3m Rg=1 Cgs=1n Cgdmax=1n \
    Cgdmin=50p A=0.5 Cjo=500p Is=1e-12 N=1.1 Rb=5m Tt=10n)\n\
    .end\n";

/// A MOSFET whose gate is driven from cut-off to full conduction and back in
/// every period.
const HARD_DRIVEN_STAGE: &str = "hard-driven stage\n\
    VDD vdd 0 5\n\
    R1 vdd out 100\n\
    Co out 0 100p\n\
    M1 out g 0 pwr\n\
    VG g1 0 SIN(2.5 2 1meg)\n\
    Rg g1 g 50\n\
    .model pwr VDMOS(Vto=2.4 Kp=0.34 Lambda=2m Rd=0.3 Rs=0.3 Rg=10 Cgs=17p \
    Cgdmax=150p Cgdmin=3p A=2.3 Cjo=21p Is=1p Rb=0.1 Tt=40n)\n\
    .end\n";

/// The gain from the bias of a hard-driven gate to the mean output is the
/// slope of the steady states over that bias, within the run's own RELTOL.
/// The steady state has thousands of points, and the MOSFET's average
/// conductance is one it has at no instant.
#[test]
fn pac_reads_the_slope_of_the_steady_states_of_a_gate_driven_hard() {
    const RELTOL: f64 = 1.0e-4;
    let deck = HARD_DRIVEN_STAGE.replace(".end\n", ".options reltol=1e-4\n.end\n");
    let level = |bias: &str| {
        let biased = deck.replace("SIN(2.5 ", &format!("SIN({bias} "));
        mean(&orbit(&biased, PssConfig::new(1.0e6)), "out")
    };
    let slope = (level("2.504") - level("2.496")) / 0.008;
    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let points = point.analysis().result.time.len();
    assert!(points > 1000, "the steady state has only {points} points");
    let pac = engine
        .run_pac_from_pss_with_abort(
            &netlist,
            PacConfig::new()
                .with_fundamental(1.0e6)
                .with_sweep(1.0, 1.0, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(0, 0)
                .with_input_source("VG")
                .with_output_node("out"),
            &point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("PAC solves: {error}"));
    let gain = (pac.result.conversion_matrix.get(0, 0, 0)).expect("PAC reads V(out) from VG");
    eprintln!("{points} points: PAC reads {gain:.6}, the steady states {slope:.6}");
    assert!(
        (gain - slope).norm() <= RELTOL * slope.abs(),
        "PAC's gain is {gain} and the steady states' slope {slope}"
    );
}

/// PNOISE on the body-diode buck counts the VDMOS's channel noise as zero
/// where the channel is off, and its gain from Vc to V(out) is PAC's within
/// 0.01 dB at 1 and 10 kHz.
#[test]
fn pnoise_through_a_body_diode_buck_reads_an_absent_source_as_zero_and_agrees_with_pac() {
    let netlist = Netlist::parse(BODY_DIODE_BUCK).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let operating_point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(100.0e-6),
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("PSS solves: {error}"));
    let offsets = [1.0e3, 10.0e3];
    let pnoise = engine
        .run_pnoise_from_pss_with_abort(
            &netlist,
            &offsets,
            "out",
            None,
            Some("Vc"),
            1,
            &operating_point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("PNOISE solves: {error}"));
    assert!(
        pnoise
            .contributors
            .iter()
            .any(|(label, values)| label.eq_ignore_ascii_case("M2:ID")
                && values.iter().all(|value| *value > 0.0)),
        "the channel noise contributes: {:?}",
        pnoise.contributors
    );
    let input_noise = pnoise.input_noise.as_ref().expect("PNOISE refers to Vc");
    for (k, offset) in offsets.into_iter().enumerate() {
        let pac = engine
            .run_pac_from_pss_with_abort(
                &netlist,
                PacConfig::new()
                    .with_fundamental(100.0e3)
                    .with_sweep(offset, offset, 1)
                    .with_sweep_type(PacSweepType::Linear)
                    .with_sidebands(0, 0)
                    .with_input_source("Vc")
                    .with_output_node("out"),
                &operating_point,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("PAC solves: {error}"));
        let transfer = pac
            .result
            .conversion_matrix
            .get(0, 0, 0)
            .expect("PAC reads V(out) from Vc");
        let pac_db = 20.0 * transfer.norm().log10();
        let pnoise_db = 10.0 * (pnoise.output_noise[k] / input_noise[k]).log10();
        eprintln!("{offset} Hz: PNOISE {pnoise_db:.4} dB, PAC {pac_db:.4} dB");
        assert!(
            (pnoise_db - pac_db).abs() <= 0.01,
            "at {offset} Hz PNOISE's gain is {pnoise_db} dB and PAC's {pac_db} dB"
        );
    }
}

/// The gain PAC reads from a buck's control to its output at 1 Hz, far below
/// the filter's corner, is the slope of the mean output over the steady
/// states at two controls 8 mV apart, within the run's own RELTOL.
///
/// The switch's opening leaves the current on the capacitance of the diode
/// that takes it over, and the node slews at 11 V/ns. The step that ends the
/// first stretch after the opening gave a gain 0.04% high with the VDMOS's
/// body diode, and no answer at a RELTOL of 1e-4. A diode with no resistance
/// lays mesh points a tenth of a picosecond apart there, which every trial of
/// the input moves the opening past, and its right answer is still confirmed.
#[test]
fn pac_reads_the_slope_of_the_steady_states_where_a_diode_takes_over_the_current() {
    let vdmos = BODY_DIODE_BUCK;
    let (device, model) = ("M2 sw 0 0 0 pwr\n", ".model pwr VDMOS(");
    let diode = vdmos.replace(device, "D2 0 sw dd\n").replace(
        model,
        ".model dd D(Is=1e-12 N=1.1 Cjo=500p)\n.model unused VDMOS(",
    );
    assert!(!diode.contains(device) && diode.contains(".model dd"));
    let engine = Engine::new(SimulationConfig::default());
    let config = || PssConfig::new(100.0e3).with_tstab(100.0e-6);
    let within = |deck: &str, reltol: f64| {
        deck.replace(".end\n", &format!(".options reltol={reltol:e}\n.end\n"))
    };
    for (deck, reltol) in [(vdmos, 1.0e-4), (diode.as_str(), 1.0e-3)] {
        let level = |control: &str| {
            let deck =
                within(deck, 1.0e-4).replace("Vc vc 0 0.45\n", &format!("Vc vc 0 {control}\n"));
            assert!(deck.contains(control));
            mean(&orbit(&deck, config()), "out")
        };
        let slope = (level("0.454") - level("0.446")) / 0.008;
        let netlist = Netlist::parse(&within(deck, reltol)).expect("the deck parses");
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config(), &NoAbort)
            .unwrap_or_else(|error| panic!("PSS solves: {error}"));
        let pac = engine
            .run_pac_from_pss_with_abort(
                &netlist,
                PacConfig::new()
                    .with_fundamental(100.0e3)
                    .with_sweep(1.0, 1.0, 1)
                    .with_sweep_type(PacSweepType::Linear)
                    .with_sidebands(0, 0)
                    .with_input_source("Vc")
                    .with_output_node("out"),
                &point,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("PAC solves: {error}"));
        let gain = (pac.result.conversion_matrix.get(0, 0, 0))
            .expect("PAC reads V(out) from Vc")
            .norm();
        eprintln!("PAC reads {gain:.6}, the steady states {slope:.6}");
        assert!(
            (gain / slope - 1.0).abs() <= reltol,
            "PAC's gain is {gain} and the steady states' slope {slope}"
        );
    }
}
