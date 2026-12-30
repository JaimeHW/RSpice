//! Every curve is checked against a bench deck written out here by hand,
//! with its own analysis card, and run the way a deck the user writes is
//! run. Nothing here builds a deck through the code under test.

use std::collections::HashMap;
use std::f64::consts::PI;

use num_complex::Complex64;
use rspice_core::abort_signal::{ImmediateAbort, NoAbort};
use rspice_core::library::GenericDeviceFamily;
use rspice_model_library::{DatasheetAxis, DatasheetCondition, DatasheetCurve};

use super::*;
use crate::engine_bridge::EngineBridge;
use crate::results::SimulationResult as RunResult;
use rspice_results::waveform::SampledWaveform;

/// A small-signal diode as its vendor publishes it.
const DIODE: &str = ".model D1N4148 D(IS=4.352n N=1.906 BV=110 IBV=100u RS=0.6458 CJO=0.7048p VJ=0.869 M=0.03 FC=0.5 TT=3.48n)";
/// Small-signal bipolars as their vendor publishes them.
const NPN: &str = ".model Q2N3904 NPN(IS=6.734f XTI=3 EG=1.11 VAF=74.03 BF=416.4 NE=1.259 ISE=6.734f IKF=66.78m XTB=1.5 BR=0.7371 NC=2 ISC=0 IKR=0 RC=1 CJC=3.638p MJC=0.3085 VJC=0.75 FC=0.5 CJE=4.493p MJE=0.2593 VJE=0.75 TR=239.5n TF=301.2p ITF=0.4 VTF=4 XTF=2 RB=10)";
const PNP: &str = ".model Q2N3906 PNP(IS=1.41f XTI=3 EG=1.11 VAF=18.7 BF=180.7 NE=1.5 ISE=0 IKF=80m XTB=1.5 BR=4.977 NC=2 ISC=0 IKR=0 RC=2.5 CJC=9.728p MJC=0.5776 VJC=0.75 FC=0.5 CJE=8.063p MJE=0.3677 VJE=0.75 TR=33.42n TF=179.3p ITF=0.4 VTF=4 XTF=6 RB=10)";
/// A vertical power MOSFET card with its ratings stated.
const POWER_FET: &str = ".model XFET530 VDMOS(Rg=3 Vto=3.2 Rd=40m Rs=25m Rb=50m Kp=8 Lambda=0.01 Cgdmax=1.1n Cgdmin=50p Cgs=700p Cjo=450p Is=10p Vds=100 Qg=26n)";
/// A small-signal JFET card.
const JFET: &str =
    ".model J2N5457 NJF(VTO=-1.8 BETA=1.1m LAMBDA=2.3m RD=1 RS=1 CGS=2.25p CGD=2.25p PB=1 IS=10f)";
/// An op-amp macro-model: a transconductance input into a dominant pole
/// clamped short of the rails, a second pole, and a 50 Ω output.
const OP_AMP: &str = "\
.subckt OPAMP_TEST inp inm vcc vee out
Rin inp inm 10meg
G1 0 n1 inp inm 1m
R1 n1 0 100meg
C1 n1 0 159p
D1 n1 c1 DCLAMP
D2 c2 n1 DCLAMP
V1 vcc c1 1.5
V2 c2 vee 1.5
G2 0 n2 n1 0 1m
R2 n2 0 1k
C2 n2 0 31.8p
E1 n3 0 n2 0 1
Rout n3 out 50
.model DCLAMP D(IS=1e-15)
.ends OPAMP_TEST
";

fn op_amp_pins() -> Vec<Option<Terminal>> {
    vec![
        Some(Terminal::NonInverting),
        Some(Terminal::Inverting),
        Some(Terminal::PositiveSupply),
        Some(Terminal::NegativeSupply),
        Some(Terminal::Output),
    ]
}

fn op_amp() -> CurveModel {
    CurveModel::subcircuit("OPAMP_TEST", CurveDevice::OpAmp, OP_AMP, op_amp_pins())
}

fn solved(
    model: &CurveModel,
    fixture: Fixture,
    values: Vec<BiasValue>,
    temperatures: &[f64],
) -> CurveSet {
    run(
        &CurveRequest {
            model: model.clone(),
            fixture,
            biases: Some(Biases {
                temperatures: temperatures.to_vec(),
                values,
            }),
            datasheet: None,
        },
        &NoAbort,
    )
    .unwrap_or_else(|error| panic!("{} could not be measured: {error}", fixture.title()))
}

fn span(from: f64, to: f64) -> BiasValue {
    BiasValue::Range { from, to }
}

/// Run a bench deck as a deck the user writes is run: its analysis card read
/// into the run's analysis, then solved.
fn bench(deck: &str) -> RunResult {
    bench_outcome(deck).unwrap_or_else(|error| panic!("the bench deck fails: {error}\n{deck}"))
}

fn bench_outcome(deck: &str) -> Result<RunResult, crate::error::SimulationError> {
    let queue = crate::manual_deck::build_manual_deck_queue(deck)
        .unwrap_or_else(|errors| panic!("the bench deck is refused: {errors:?}\n{deck}"));
    let config = queue
        .into_iter()
        .find_map(|task| task.config)
        .expect("the bench deck states an analysis");
    EngineBridge::new().run(&config, deck)
}

fn waveforms(result: &RunResult) -> &HashMap<String, SampledWaveform> {
    match result {
        RunResult::DcSweep { waveforms, .. }
        | RunResult::Transient { waveforms, .. }
        | RunResult::Ac { waveforms, .. } => waveforms,
        other => panic!("the bench answered {other:?}"),
    }
}

fn waveform<'a>(result: &'a RunResult, name: &str) -> &'a SampledWaveform {
    // A stored transient names a node's voltage by the node alone.
    let node = name
        .strip_prefix("V(")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(name);
    waveforms(result)
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name) || key.eq_ignore_ascii_case(node))
        .map(|(_, waveform)| waveform)
        .unwrap_or_else(|| {
            panic!(
                "the bench has no {name}: {:?}",
                waveforms(result).keys().collect::<Vec<_>>()
            )
        })
}

/// A trace of the bench, its real part where it is complex.
fn trace(result: &RunResult, name: &str) -> Vec<f64> {
    waveform(result, name)
        .y_values
        .read_whole()
        .expect("the bench's trace reads back")
        .to_vec()
}

fn complex(result: &RunResult, name: &str) -> Vec<Complex64> {
    let waveform = waveform(result, name);
    let real = waveform
        .y_values
        .read_whole()
        .expect("the bench's trace reads back");
    let imaginary = waveform.y_imag.as_ref().expect("a small-signal trace");
    real.iter()
        .zip(imaginary)
        .map(|(re, im)| Complex64::new(*re, *im))
        .collect()
}

/// The bench's swept values: the source's, the times, or the frequencies.
fn sweep(result: &RunResult) -> Vec<f64> {
    match result {
        RunResult::DcSweep { sweep_values, .. } => sweep_values.clone(),
        RunResult::Transient { time, .. } => time
            .read_whole()
            .expect("the bench's times read back")
            .to_vec(),
        RunResult::Ac { frequencies, .. } => frequencies.clone(),
        other => panic!("the bench answered {other:?}"),
    }
}

fn negated(values: Vec<f64>) -> Vec<f64> {
    values.into_iter().map(|value| -value).collect()
}

fn list(values: &[f64]) -> String {
    values
        .iter()
        .map(|value| format!("{value:e}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() <= 1.0e-6 * left.abs().max(right.abs()) + 1.0e-18
}

fn data(curve: &Curve) -> &CurveData {
    curve
        .outcome
        .as_ref()
        .unwrap_or_else(|message| panic!("the curve failed: {message}"))
}

/// The curve passes through exactly the bench's points.
fn same_curve(curve: &Curve, x: &[f64], y: &[f64]) {
    let (x, y): (Vec<f64>, Vec<f64>) = x
        .iter()
        .zip(y)
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .map(|(x, y)| (*x, *y))
        .unzip();
    let data = data(curve);
    assert_eq!(
        data.x.len(),
        x.len(),
        "the curve and its bench differ in length"
    );
    for index in 0..x.len() {
        assert!(
            close(data.x[index], x[index]) && close(data.y[index], y[index]),
            "point {index}: the curve has ({}, {}), its bench ({}, {})",
            data.x[index],
            data.y[index],
            x[index],
            y[index]
        );
    }
}

/// The curve follows the bench's trace in time to within `tolerance` of the
/// trace's span: each point of the curve against the bench at that time.
fn same_in_time(curve: &Curve, x: &[f64], y: &[f64], tolerance: f64) {
    let data = data(curve);
    let span = y.iter().fold(0.0_f64, |most, value| most.max(value.abs()));
    assert!(data.x.len() > 10, "the curve has {} points", data.x.len());
    for (&at, &value) in data.x.iter().zip(&data.y) {
        let index = x.partition_point(|time| *time < at).clamp(1, x.len() - 1);
        let (left, right) = (x[index - 1], x[index]);
        let fraction = if right > left {
            ((at - left) / (right - left)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let expected = y[index - 1] + (y[index] - y[index - 1]) * fraction;
        assert!(
            (value - expected).abs() <= tolerance * span,
            "at {at}: the curve has {value}, its bench {expected}"
        );
    }
}

#[test]
fn a_diode_forward_curve_is_its_bench() {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let set = solved(
        &model,
        Fixture::DiodeForward,
        vec![span(1.0e-6, 0.1)],
        &[25.0],
    );
    let currents: Vec<f64> = (0..=100)
        .map(|k| 10f64.powf(-6.0 + f64::from(k) / 20.0))
        .collect();
    let result = bench(&format!(
        "Forward bench\n.options temp=25\n{DIODE}\nIF 0 a DC 0\nD1 a 0 D1N4148\n.dc IF list {}\n.end\n",
        list(&currents)
    ));
    same_curve(
        &set.panes[0].curves[0],
        &trace(&result, "V(a)"),
        &sweep(&result),
    );
    assert!(set.panes[0].y.log, "forward current is drawn on decades");
}

#[test]
fn a_diode_reverse_curve_at_85_degrees_is_its_bench() {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let set = solved(
        &model,
        Fixture::DiodeReverse,
        vec![span(0.0, 120.0)],
        &[85.0],
    );
    let result = bench(&format!(
        "Reverse bench\n{DIODE}\n.options temp=85\nVR k 0 DC 0\nD1 0 k D1N4148\n.dc VR 0 120 1.2\n.end\n"
    ));
    same_curve(
        &set.panes[0].curves[0],
        &sweep(&result),
        &negated(trace(&result, "I(VR)")),
    );
    assert_eq!(set.panes[0].curves[0].label.temperature, Some(85.0));
}

#[test]
fn a_diode_capacitance_curve_is_its_bench_at_every_tenth_point() {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let set = solved(
        &model,
        Fixture::DiodeCapacitance,
        vec![span(0.0, 20.0)],
        &[25.0],
    );
    let curve = data(&set.panes[0].curves[0]);
    assert_eq!(curve.x.len(), 41);
    for index in [0, 10, 20, 30, 40] {
        let reverse = curve.x[index];
        let result = bench(&format!(
            "Capacitance bench\n.options temp=25\n{DIODE}\nVR k 0 DC {reverse} AC 1\nD1 0 k D1N4148\n.ac lin 1 1meg 1meg\n.end\n"
        ));
        let current = complex(&result, "I(VR)")[0];
        let capacitance = current.im.abs() / (2.0 * PI * 1.0e6);
        assert!(
            close(curve.y[index], capacitance),
            "at {reverse} V the curve has {} F, its bench {capacitance} F",
            curve.y[index]
        );
    }
    assert!(
        curve.y[0] > curve.y[40],
        "a junction narrows as it is reversed"
    );
}

#[test]
fn a_diode_recovery_curve_is_its_bench() {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let set = solved(
        &model,
        Fixture::DiodeRecovery,
        vec![
            BiasValue::Value(10.0e-3),
            BiasValue::Value(10.0),
            BiasValue::Value(100.0e-9),
        ],
        &[25.0],
    );
    let result = bench(&format!(
        "Recovery bench\n.options temp=25\n{DIODE}\nVS in 0 PULSE(10.7 -10 25n 0.1n 0.1n 1.25u 2.5u)\nRS in a 1k\nD1 a 0 D1N4148\n.tran 0 125n 0 62.5p\n.end\n"
    ));
    same_in_time(
        &set.panes[0].curves[0],
        &sweep(&result),
        &negated(trace(&result, "I(VS)")),
        1.0e-6,
    );
}

#[test]
fn an_npn_output_family_is_its_benches() {
    let model = CurveModel::card("Q2N3904", CurveDevice::Bipolar(Polarity::N), NPN);
    let set = solved(
        &model,
        Fixture::BipolarOutput,
        vec![span(0.0, 10.0), BiasValue::Steps(vec![10.0e-6, 20.0e-6])],
        &[25.0],
    );
    assert_eq!(set.panes[0].curves.len(), 2);
    for (curve, base) in set.panes[0].curves.iter().zip(["10u", "20u"]) {
        let result = bench(&format!(
            "Output bench\n.options temp=25\n{NPN}\nIB 0 b DC {base}\nVC c 0 DC 0\nQ1 c b 0 Q2N3904\n.dc VC 0 10 0.1\n.end\n"
        ));
        same_curve(curve, &sweep(&result), &negated(trace(&result, "I(VC)")));
    }
    assert_eq!(set.panes[0].curves[1].label.step, Some(20.0e-6));
}

#[test]
fn a_pnp_output_family_reads_as_the_magnitudes_its_datasheet_plots() {
    let model = CurveModel::card("Q2N3906", CurveDevice::Bipolar(Polarity::P), PNP);
    let set = solved(
        &model,
        Fixture::BipolarOutput,
        vec![span(0.0, 10.0), BiasValue::Steps(vec![10.0e-6])],
        &[25.0],
    );
    // The base is drawn from, the collector pulled below the emitter.
    let result = bench(&format!(
        "PNP output bench\n.options temp=25\n{PNP}\nIB b 0 DC 10u\nVC c 0 DC 0\nQ1 c b 0 Q2N3906\n.dc VC 0 -10 -0.1\n.end\n"
    ));
    // The bench reads its sweep from its lowest value up; the curve, from
    // the emitter outwards.
    let mut points = negated(sweep(&result))
        .into_iter()
        .zip(trace(&result, "I(VC)"))
        .collect::<Vec<_>>();
    points.sort_by(|left, right| left.0.total_cmp(&right.0));
    let (x, y): (Vec<f64>, Vec<f64>) = points.into_iter().unzip();
    same_curve(&set.panes[0].curves[0], &x, &y);
    assert_eq!(set.panes[0].x.quantity, "\u{2212}VCE");
    assert!(data(&set.panes[0].curves[0]).y[100] > 1.0e-3);
}

#[test]
fn a_gummel_plot_is_its_bench() {
    let model = CurveModel::card("Q2N3904", CurveDevice::Bipolar(Polarity::N), NPN);
    let set = solved(
        &model,
        Fixture::BipolarGummel,
        vec![span(0.2, 1.0), BiasValue::Value(0.0)],
        &[25.0],
    );
    let result = bench(&format!(
        "Gummel bench\n.options temp=25\n{NPN}\nVB b 0 DC 0\nVC c b DC 0\nQ1 c b 0 Q2N3904\n.dc VB 0.2 1 0.008\n.end\n"
    ));
    let collector_branch = trace(&result, "I(VC)");
    let supply = trace(&result, "I(VB)");
    let base: Vec<f64> = collector_branch
        .iter()
        .zip(&supply)
        .map(|(collector, supply)| collector - supply)
        .collect();
    let curves = &set.panes[0].curves;
    assert_eq!(curves[0].label.series.as_deref(), Some("IC"));
    assert_eq!(curves[1].label.series.as_deref(), Some("IB"));
    same_curve(&curves[0], &sweep(&result), &negated(collector_branch));
    same_curve(&curves[1], &sweep(&result), &base);
}

#[test]
fn a_current_gain_curve_is_its_bench() {
    let model = CurveModel::card("Q2N3904", CurveDevice::Bipolar(Polarity::N), NPN);
    let set = solved(
        &model,
        Fixture::BipolarGain,
        vec![span(1.0e-6, 1.0e-3), BiasValue::Value(5.0)],
        &[25.0],
    );
    let base: Vec<f64> = (0..=60)
        .map(|k| 10f64.powf(-6.0 + f64::from(k) / 20.0))
        .collect();
    let result = bench(&format!(
        "Gain bench\n.options temp=25\n{NPN}\nIB 0 b DC 0\nVC c 0 DC 5\nQ1 c b 0 Q2N3904\n.dc IB list {}\n.end\n",
        list(&base)
    ));
    let collector = negated(trace(&result, "I(VC)"));
    let gain: Vec<f64> = collector
        .iter()
        .zip(sweep(&result))
        .map(|(collector, base)| collector / base)
        .collect();
    same_curve(&set.panes[0].curves[0], &collector, &gain);
}

fn power_fet() -> CurveModel {
    CurveModel::card("XFET530", CurveDevice::Mosfet(Polarity::N), POWER_FET)
}

#[test]
fn a_power_mosfet_transfer_curve_is_its_bench() {
    let set = solved(
        &power_fet(),
        Fixture::MosTransfer,
        vec![span(0.0, 10.0), BiasValue::Value(10.0)],
        &[25.0],
    );
    let result = bench(&format!(
        "Transfer bench\n.options temp=25\n{POWER_FET}\nVG g 0 DC 0\nVD d 0 DC 10\nM1 d g 0 0 XFET530\n.dc VG 0 10 0.1\n.end\n"
    ));
    same_curve(
        &set.panes[0].curves[0],
        &sweep(&result),
        &negated(trace(&result, "I(VD)")),
    );
}

#[test]
fn a_mosfet_output_family_at_three_temperatures_is_its_benches() {
    let set = solved(
        &power_fet(),
        Fixture::MosOutput,
        vec![span(0.0, 10.0), BiasValue::Steps(vec![4.0, 6.0])],
        &[-40.0, 25.0, 125.0],
    );
    let curves = &set.panes[0].curves;
    assert_eq!(curves.len(), 6, "two steps at each of three temperatures");
    for (temperature, gate) in [(-40.0, 4.0), (125.0, 6.0)] {
        let curve = curves
            .iter()
            .find(|curve| {
                curve.label.temperature == Some(temperature) && curve.label.step == Some(gate)
            })
            .expect("one curve a step and temperature");
        let result = bench(&format!(
            "Output bench\n{POWER_FET}\n.options temp={temperature}\nVG g 0 DC {gate}\nVD d 0 DC 0\nM1 d g 0 0 XFET530\n.dc VD 0 10 0.1\n.end\n"
        ));
        same_curve(curve, &sweep(&result), &negated(trace(&result, "I(VD)")));
    }
}

#[test]
fn an_on_resistance_curve_is_its_bench() {
    let set = solved(
        &power_fet(),
        Fixture::MosOnResistance,
        vec![span(0.0, 10.0), BiasValue::Value(0.1)],
        &[25.0],
    );
    let result = bench(&format!(
        "On-resistance bench\n.options temp=25\n{POWER_FET}\nVG g 0 DC 0\nVD d 0 DC 0.1\nM1 d g 0 0 XFET530\n.dc VG 0 10 0.1\n.end\n"
    ));
    let resistance: Vec<f64> = negated(trace(&result, "I(VD)"))
        .into_iter()
        .map(|current| {
            if current > 0.0 {
                0.1 / current
            } else {
                f64::NAN
            }
        })
        .collect();
    same_curve(&set.panes[0].curves[0], &sweep(&result), &resistance);
    assert!(set.panes[0].y.log);
}

#[test]
fn an_on_resistance_against_temperature_is_its_bench() {
    let set = solved(
        &power_fet(),
        Fixture::MosOnResistanceTemperature,
        vec![
            span(-55.0, 150.0),
            BiasValue::Value(10.0),
            BiasValue::Value(0.1),
        ],
        &[25.0],
    );
    let result = bench(&format!(
        "Temperature bench\n.options temp=25\n{POWER_FET}\nVG g 0 DC 10\nVD d 0 DC 0.1\nM1 d g 0 0 XFET530\n.dc TEMP -55 150 2.05\n.end\n"
    ));
    let resistance: Vec<f64> = negated(trace(&result, "I(VD)"))
        .into_iter()
        .map(|current| 0.1 / current)
        .collect();
    let curve = &set.panes[0].curves[0];
    same_curve(curve, &sweep(&result), &resistance);
    assert_eq!(curve.label.temperature, None);
    let values = &data(curve).y;
    assert!(values[100] > values[0], "a hot channel conducts worse");
}

#[test]
fn mosfet_capacitances_are_their_benches() {
    let set = solved(
        &power_fet(),
        Fixture::MosCapacitance,
        vec![span(0.0, 50.0), BiasValue::Value(0.0)],
        &[25.0],
    );
    let curves = &set.panes[0].curves;
    let named = |series: &str| {
        data(
            curves
                .iter()
                .find(|curve| curve.label.series.as_deref() == Some(series))
                .unwrap_or_else(|| panic!("no {series}")),
        )
    };
    let omega = 2.0 * PI * 1.0e6;
    for index in [0, 20, 40] {
        let drain = named("Ciss").x[index];
        let gate_driven = bench(&format!(
            "Input bench\n.options temp=25\n{POWER_FET}\nVG g 0 DC 0 AC 1\nVD d 0 DC {drain}\nM1 d g 0 0 XFET530\n.ac lin 1 1meg 1meg\n.end\n"
        ));
        let drain_driven = bench(&format!(
            "Output bench\n.options temp=25\n{POWER_FET}\nVG g 0 DC 0\nVD d 0 DC {drain} AC 1\nM1 d g 0 0 XFET530\n.ac lin 1 1meg 1meg\n.end\n"
        ));
        for (series, expected) in [
            ("Ciss", complex(&gate_driven, "I(VG)")[0].im.abs() / omega),
            ("Coss", complex(&drain_driven, "I(VD)")[0].im.abs() / omega),
            ("Crss", complex(&drain_driven, "I(VG)")[0].im.abs() / omega),
        ] {
            let value = named(series).y[index];
            assert!(
                close(value, expected),
                "{series} at {drain} V: the curve has {value}, its bench {expected}"
            );
        }
    }
}

#[test]
fn a_gate_charge_curve_is_its_bench() {
    let set = solved(
        &power_fet(),
        Fixture::MosGateCharge,
        vec![
            BiasValue::Value(60.0e-9),
            BiasValue::Value(10.0),
            BiasValue::Value(50.0),
            BiasValue::Value(1.0),
            BiasValue::Value(1.0e-3),
        ],
        &[25.0],
    );
    // 60 nC at 1 mA is 60 µs; the gate current and the drive's compliance
    // rise over a thousandth of it.
    let result = bench(&format!(
        "Gate charge bench\n.options temp=25\n{POWER_FET}\nIG 0 g PULSE(0 1m 0 60n 60n 600u 1.2m)\nVDD vdd 0 DC 50\nRL vdd d 50\nDCL g gcl DCLAMP\nVCL gcl 0 PULSE(0 10 0 60n 60n 600u 1.2m)\n.model DCLAMP D(IS=1e-10)\nM1 d g 0 0 XFET530\n.tran 0 60u 0 30n\n.end\n"
    ));
    let charge: Vec<f64> = sweep(&result)
        .into_iter()
        .map(|time| {
            if time < 60.0e-9 {
                1.0e-3 * time * time / 120.0e-9
            } else {
                1.0e-3 * (time - 30.0e-9)
            }
        })
        .collect();
    let gate = trace(&result, "V(g)");
    let curve = data(&set.panes[0].curves[0]);
    assert!(
        (curve.y[curve.y.len() - 1] - 10.0).abs() < 1.0e-9,
        "the curve ends where the gate reaches its drive"
    );
    same_in_time(&set.panes[0].curves[0], &charge, &gate, 1.0e-6);
}

fn jfet() -> CurveModel {
    CurveModel::card("J2N5457", CurveDevice::Jfet(Polarity::N), JFET)
}

#[test]
fn a_jfet_transfer_curve_is_its_bench() {
    let set = solved(
        &jfet(),
        Fixture::FetTransfer,
        vec![span(-1.8, 0.0), BiasValue::Value(5.0)],
        &[25.0],
    );
    let result = bench(&format!(
        "JFET transfer bench\n.options temp=25\n{JFET}\nVG g 0 DC 0\nVD d 0 DC 5\nJ1 d g 0 J2N5457\n.dc VG -1.8 0 0.018\n.end\n"
    ));
    same_curve(
        &set.panes[0].curves[0],
        &sweep(&result),
        &negated(trace(&result, "I(VD)")),
    );
}

#[test]
fn a_jfet_output_family_is_its_benches() {
    let set = solved(
        &jfet(),
        Fixture::FetOutput,
        vec![span(0.0, 10.0), BiasValue::Steps(vec![0.0, -0.5, -1.0])],
        &[25.0],
    );
    for (curve, gate) in set.panes[0].curves.iter().zip(["0", "-0.5", "-1"]) {
        let result = bench(&format!(
            "JFET output bench\n.options temp=25\n{JFET}\nVG g 0 DC {gate}\nVD d 0 DC 0\nJ1 d g 0 J2N5457\n.dc VD 0 10 0.1\n.end\n"
        ));
        same_curve(curve, &sweep(&result), &negated(trace(&result, "I(VD)")));
    }
}

/// The phase in degrees, continuous across the seam.
fn unwrapped(values: &[Complex64]) -> Vec<f64> {
    let mut phases: Vec<f64> = Vec::with_capacity(values.len());
    for value in values {
        let mut phase = value.arg().to_degrees();
        if let Some(last) = phases.last() {
            phase += 360.0 * ((last - phase) / 360.0).round();
        }
        phases.push(phase);
    }
    phases
}

#[test]
fn an_op_amp_gain_and_phase_are_its_bench() {
    let set = solved(
        &op_amp(),
        Fixture::OpAmpOpenLoop,
        vec![
            span(1.0, 100.0e6),
            BiasValue::Value(15.0),
            BiasValue::Value(10.0e3),
        ],
        &[25.0],
    );
    let result = bench(&format!(
        "Open-loop bench\n.options temp=25\n{OP_AMP}\nVCC vcc 0 DC 15\nVEE vee 0 DC -15\nVIN inp 0 DC 0 AC 1\nLF out inm 1e9\nCF inm 0 1\nRL out 0 10k\nX1 inp inm vcc vee out OPAMP_TEST\n.ac dec 20 1 100meg\n.end\n"
    ));
    let output = complex(&result, "V(out)");
    let plus = complex(&result, "V(inp)");
    let minus = complex(&result, "V(inm)");
    let gain: Vec<Complex64> = output
        .iter()
        .zip(plus.iter().zip(&minus))
        .map(|(output, (plus, minus))| output / (plus - minus))
        .collect();
    let decibels: Vec<f64> = gain.iter().map(|gain| 20.0 * gain.norm().log10()).collect();
    same_curve(&set.panes[0].curves[0], &sweep(&result), &decibels);
    same_curve(&set.panes[1].curves[0], &sweep(&result), &unwrapped(&gain));
    assert!(
        (decibels[0] - 100.0).abs() < 0.5,
        "the macro-model's DC gain is 100 dB"
    );
}

#[test]
fn an_op_amp_step_response_is_its_bench() {
    let set = solved(
        &op_amp(),
        Fixture::OpAmpStep,
        vec![
            BiasValue::Value(1.0),
            BiasValue::Value(10.0e-6),
            BiasValue::Value(15.0),
            BiasValue::Value(10.0e3),
        ],
        &[25.0],
    );
    let result = bench(&format!(
        "Step bench\n.options temp=25\n{OP_AMP}\nVCC vcc 0 DC 15\nVEE vee 0 DC -15\nVIN inp 0 PULSE(0 1 1u 1n 1n 100u 200u)\nRL out 0 10k\nX1 inp out vcc vee out OPAMP_TEST\n.tran 0 10u 0 5n\n.end\n"
    ));
    same_in_time(
        &set.panes[0].curves[0],
        &sweep(&result),
        &trace(&result, "V(out)"),
        1.0e-6,
    );
}

#[test]
fn an_op_amp_output_swing_is_its_benches() {
    let set = solved(
        &op_amp(),
        Fixture::OpAmpSwing,
        vec![span(0.0, 20.0e-3), BiasValue::Value(15.0)],
        &[25.0],
    );
    let curves = &set.panes[0].curves;
    for (series, overdrive, load) in [
        ("Output high", "0.1", "IL out 0 DC 0"),
        ("Output low", "-0.1", "IL 0 out DC 0"),
    ] {
        let curve = curves
            .iter()
            .find(|curve| curve.label.series.as_deref() == Some(series))
            .expect("both rails");
        let result = bench(&format!(
            "Swing bench\n.options temp=25\n{OP_AMP}\nVCC vcc 0 DC 15\nVEE vee 0 DC -15\nVIP inp 0 DC {overdrive}\nVIM inm 0 DC 0\n{load}\nX1 inp inm vcc vee out OPAMP_TEST\n.dc IL 0 20m 0.2m\n.end\n"
        ));
        same_curve(curve, &sweep(&result), &trace(&result, "V(out)"));
    }
}

/// The device a generic card measures as.
fn generic_device(family: GenericDeviceFamily) -> CurveDevice {
    use GenericDeviceFamily as Family;
    match family {
        Family::Diode => CurveDevice::Diode,
        Family::NpnBjt => CurveDevice::Bipolar(Polarity::N),
        Family::PnpBjt => CurveDevice::Bipolar(Polarity::P),
        Family::Njfet => CurveDevice::Jfet(Polarity::N),
        Family::Pjfet => CurveDevice::Jfet(Polarity::P),
        Family::Nmesfet => CurveDevice::Mesfet(Polarity::N),
        Family::Pmesfet => CurveDevice::Mesfet(Polarity::P),
        Family::Nmos | Family::NVdmos => CurveDevice::Mosfet(Polarity::N),
        Family::Pmos | Family::PVdmos => CurveDevice::Mosfet(Polarity::P),
        Family::NmosSoi => CurveDevice::SoiMosfet(Polarity::N),
        Family::PmosSoi => CurveDevice::SoiMosfet(Polarity::P),
    }
}

/// A datasheet's curve of `quantity` as `fixture` plots it.
fn plotted_by(fixture: Fixture, quantity: PlottedQuantity) -> DatasheetCurve {
    let axis = |quantity: PlottedQuantity| DatasheetAxis {
        quantity: quantity.name.to_owned(),
        unit: quantity.unit.to_owned(),
    };
    DatasheetCurve {
        x: axis(fixture.plots().x),
        y: axis(quantity),
        conditions: Vec::new(),
        points: vec![(1.0, 1.0)],
    }
}

/// Every curve of each family's device, drawn from its generic card at the
/// bench's defaults; the failures, said.
fn every_curve_of(families: &[GenericDeviceFamily]) {
    let mut failures = Vec::new();
    for &family in families {
        let device = generic_device(family);
        let model = CurveModel::card(family.model_name(), device, family.card_source());
        for &fixture in device.fixtures() {
            let request = CurveRequest {
                model: model.clone(),
                fixture,
                biases: None,
                datasheet: None,
            };
            match run(&request, &NoAbort) {
                Ok(set) => {
                    for plotted in fixture.plots().curves {
                        let points = DatasheetPoints::of(device, &plotted_by(fixture, plotted))
                            .expect("a bench of the device plots its own quantities");
                        assert_eq!(points.fixture, fixture, "{plotted:?}");
                        let drawn = set.panes[points.pane]
                            .curves
                            .iter()
                            .any(|curve| points.are_of(&set, curve));
                        if !drawn {
                            failures.push(format!(
                                "{} {} draws no {}",
                                family.model_name(),
                                fixture.title(),
                                plotted.name
                            ));
                        }
                    }
                    for pane in &set.panes {
                        for curve in &pane.curves {
                            match &curve.outcome {
                                Ok(data) if data.x.len() >= 2 => {}
                                // The generic bulk card states no oxide, so
                                // its gate holds no charge: said, not drawn.
                                Err(message)
                                    if fixture == Fixture::MosGateCharge
                                        && matches!(
                                            family,
                                            GenericDeviceFamily::Nmos | GenericDeviceFamily::Pmos
                                        )
                                        && message == super::fixtures::NO_GATE_CHARGE => {}
                                Ok(data) => failures.push(format!(
                                    "{} {}: {} points",
                                    family.model_name(),
                                    fixture.title(),
                                    data.x.len()
                                )),
                                Err(message) => failures.push(format!(
                                    "{} {}: {message}",
                                    family.model_name(),
                                    fixture.title()
                                )),
                            }
                        }
                    }
                }
                Err(error) => failures.push(format!(
                    "{} {}: {error}",
                    family.model_name(),
                    fixture.title()
                )),
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn every_generic_family_is_measured_by_one_of_these_tests() {
    use GenericDeviceFamily as Family;
    let measured = [
        DIODES_AND_BIPOLARS,
        JUNCTION_AND_MES_FETS,
        BULK_MOSFETS,
        VERTICAL_MOSFETS,
        SOI_MOSFETS,
    ]
    .concat();
    for family in Family::ALL {
        assert!(
            measured.contains(family),
            "{} is not measured",
            family.model_name()
        );
    }
}

const DIODES_AND_BIPOLARS: &[GenericDeviceFamily] = &[
    GenericDeviceFamily::Diode,
    GenericDeviceFamily::NpnBjt,
    GenericDeviceFamily::PnpBjt,
];
const JUNCTION_AND_MES_FETS: &[GenericDeviceFamily] = &[
    GenericDeviceFamily::Njfet,
    GenericDeviceFamily::Pjfet,
    GenericDeviceFamily::Nmesfet,
    GenericDeviceFamily::Pmesfet,
];
const BULK_MOSFETS: &[GenericDeviceFamily] =
    &[GenericDeviceFamily::Nmos, GenericDeviceFamily::Pmos];
const VERTICAL_MOSFETS: &[GenericDeviceFamily] =
    &[GenericDeviceFamily::NVdmos, GenericDeviceFamily::PVdmos];
const SOI_MOSFETS: &[GenericDeviceFamily] =
    &[GenericDeviceFamily::NmosSoi, GenericDeviceFamily::PmosSoi];

#[test]
fn generic_diodes_and_bipolars_draw_every_curve() {
    every_curve_of(DIODES_AND_BIPOLARS);
}

#[test]
fn generic_junction_and_mes_fets_draw_every_curve() {
    every_curve_of(JUNCTION_AND_MES_FETS);
}

#[test]
fn generic_bulk_mosfets_draw_every_curve() {
    every_curve_of(BULK_MOSFETS);
}

#[test]
fn generic_vertical_mosfets_draw_every_curve() {
    every_curve_of(VERTICAL_MOSFETS);
}

#[test]
fn generic_soi_mosfets_draw_every_curve() {
    every_curve_of(SOI_MOSFETS);
}

#[test]
fn defaults_come_from_the_cards_ratings() {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let reverse = default_biases(&model, Fixture::DiodeReverse, &NoAbort).unwrap();
    assert_eq!(reverse.values, vec![span(0.0, 110.0 * 1.05)]);
    assert_eq!(reverse.temperatures, vec![25.0]);
    let gate = default_biases(&power_fet(), Fixture::MosGateCharge, &NoAbort).unwrap();
    assert_eq!(
        gate.values[0],
        BiasValue::Value(52.0e-9),
        "twice the card's QG"
    );
    assert_eq!(
        gate.values[2],
        BiasValue::Value(50.0),
        "half the card's VDS"
    );
    // An answer at its defaults says which it used.
    let set = run(
        &CurveRequest {
            model,
            fixture: Fixture::DiodeReverse,
            biases: None,
            datasheet: None,
        },
        &NoAbort,
    )
    .unwrap();
    assert_eq!(set.biases, reverse);
}

#[test]
fn a_model_read_from_a_section_of_its_file_is_the_same_card() {
    let inline = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let filed = CurveModel {
        libraries: vec![CurveLibrary {
            name: "vendor".to_owned(),
            sources: vec![
                ModelSourceFile {
                    name: "vendor.lib".to_owned(),
                    text: ".lib typical\n.include \"cards/typical.mod\"\n.endl typical\n.lib fast\n.model D1N4148 D(IS=10n N=1.9)\n.endl fast\n".to_owned(),
                },
                ModelSourceFile {
                    name: "cards/typical.mod".to_owned(),
                    text: format!("{DIODE}\n.end\n"),
                },
            ],
            includes: Vec::new(),
            sections: vec!["typical".to_owned()],
            project_owned: false,
        }],
        ..inline.clone()
    };
    let biases = vec![span(1.0e-6, 1.0e-2)];
    let from_inline = solved(&inline, Fixture::DiodeForward, biases.clone(), &[25.0]);
    let from_file = solved(&filed, Fixture::DiodeForward, biases, &[25.0]);
    assert_eq!(from_inline.panes, from_file.panes);
    assert_ne!(inline.digest(), filed.digest());
}

/// A foundry's diode: its corner reads the section of the same file that
/// holds the card, and the card reads a switch another of the project's
/// files sets, as the GF180MCU kit's cards read `design.ngspice`.
fn kit_diode(switches: &str) -> CurveModel {
    let card = DIODE
        .replace("D1N4148", "DKIT")
        .replace("IS=4.352n", "IS={is_kit*dscale}");
    CurveModel {
        libraries: vec![
            CurveLibrary {
                name: "kit".to_owned(),
                sources: vec![ModelSourceFile {
                    name: "kit.lib".to_owned(),
                    text: format!(
                        ".lib typical\n.lib 'kit.lib' diode_t\n.param dscale=1\n.endl typical\n.lib ss\n.lib 'kit.lib' diode_t\n.param dscale=0.5\n.endl ss\n.lib diode_t\n{card}\n.endl diode_t\n"
                    ),
                }],
                includes: Vec::new(),
                sections: vec!["typical".to_owned()],
                project_owned: false,
            },
            CurveLibrary::file("switches.lib", switches),
        ],
        own: 0,
        ..CurveModel::card("DKIT", CurveDevice::Diode, "")
    }
}

/// A part reads the parameters another file of the project sets, as a run
/// of the project reads them: the kit's card alone names a switch nothing
/// it holds defines.
#[test]
fn a_kit_card_reads_the_switches_another_file_of_the_project_sets() {
    let kit = kit_diode(".param is_kit=4.352n\n");
    let biases = vec![span(1.0e-6, 1.0e-2)];
    let inline = CurveModel::card("DKIT", CurveDevice::Diode, DIODE.replace("D1N4148", "DKIT"));
    assert_eq!(
        solved(&kit, Fixture::DiodeForward, biases.clone(), &[25.0]).panes,
        solved(&inline, Fixture::DiodeForward, biases.clone(), &[25.0]).panes,
        "the kit's card at its typical corner, with the switch the other file sets"
    );
    let alone = CurveModel {
        libraries: kit.libraries[..1].to_vec(),
        ..kit.clone()
    };
    let set = solved(&alone, Fixture::DiodeForward, biases, &[25.0]);
    let Err(message) = &set.panes[0].curves[0].outcome else {
        panic!("a card naming a switch nothing sets draws nothing");
    };
    assert!(message.to_ascii_lowercase().contains("is_kit"), "{message}");
}

/// Of a name two libraries define, the model keeps its own library's
/// definition, which the deck reads first; the other library's is left out,
/// as a run leaves it out for a part naming its library.
#[test]
fn a_name_another_library_defines_too_is_read_from_the_models_own() {
    let mut kit = kit_diode(".param is_kit=4.352n\n.model DKIT D(IS=1e-6 N=3)\n");
    kit.libraries.swap(0, 1);
    kit.own = 1;
    let text = model_text(&kit, &NoAbort).expect("the files read together");
    assert!(
        text.trim_start()
            .starts_with(".model DKIT D(IS={is_kit*dscale}"),
        "the model's own library comes first: {text}"
    );
    assert!(!text.contains("IS=1e-6"), "{text}");
    assert!(text.contains(".param is_kit=4.352n"), "{text}");
    let biases = vec![span(1.0e-6, 1.0e-2)];
    let inline = CurveModel::card("DKIT", CurveDevice::Diode, DIODE.replace("D1N4148", "DKIT"));
    assert_eq!(
        solved(&kit, Fixture::DiodeForward, biases.clone(), &[25.0]).panes,
        solved(&inline, Fixture::DiodeForward, biases, &[25.0]).panes
    );
}

/// A file handed over by its name alone is kept where the include of it
/// names it, and a copy kept before that is not: the include reads the file
/// the project recorded for it, as a run reads it. Another library a run
/// of the test reads, with an include the project kept no file for, stops
/// every part's curves, as it refuses every run of the test, and says so in
/// the words of the Models page.
#[test]
fn an_include_reads_the_file_the_project_recorded_for_it() {
    let mut kit = kit_diode("");
    kit.libraries[1] = CurveLibrary {
        name: "switches".to_owned(),
        sources: vec![
            ModelSourceFile {
                name: "switches.lib".to_owned(),
                text: ".include 'parts/set.inc'\n".to_owned(),
            },
            ModelSourceFile {
                name: "set.inc".to_owned(),
                text: ".param is_kit=4.352n\n".to_owned(),
            },
        ],
        includes: vec![ModelSourceInclude {
            file: "switches.lib".to_owned(),
            requested: "parts/set.inc".to_owned(),
            reads: "set.inc".to_owned(),
        }],
        sections: Vec::new(),
        project_owned: false,
    };
    let text = model_text(&kit, &NoAbort).expect("the include reads the file recorded for it");
    assert!(text.contains(".param is_kit=4.352n"), "{text}");

    kit.libraries[1].includes.clear();
    let Err(CurveRunError::Request(refused)) = model_text(&kit, &NoAbort) else {
        panic!("an include with no file is refused");
    };
    assert_eq!(
        refused,
        "Every run of this test reads switches.lib too, and it could not be read: \
         switches.lib:1 includes parts/set.inc, which the project did not keep with it. Add \
         switches.lib again together with the files it includes."
    );
}

#[test]
fn a_curve_the_engine_cannot_solve_carries_the_engines_message() {
    // The card's saturation current names a parameter nothing defines.
    let card = ".model DBROKEN D(IS={undefined_saturation} N=1.9)";
    let model = CurveModel::card("DBROKEN", CurveDevice::Diode, card);
    let set = solved(
        &model,
        Fixture::DiodeForward,
        vec![span(1.0e-6, 1.0e-2)],
        &[25.0],
    );
    let curve = &set.panes[0].curves[0];
    let Err(message) = &curve.outcome else {
        panic!("a missing card draws nothing");
    };
    let bench_error = bench_outcome(&format!(
        "Forward bench\n.options temp=25\n{card}\nIF 0 a DC 0\nD1 a 0 DBROKEN\n.dc IF 1u 10m 1u\n.end\n"
    ))
    .expect_err("the bench fails too");
    assert_eq!(message, &bench_error.to_string());
}

#[test]
fn a_subcircuit_must_name_every_terminal_its_bench_drives() {
    let mut pins = op_amp_pins();
    pins[4] = None;
    let model = CurveModel::subcircuit("OPAMP_TEST", CurveDevice::OpAmp, OP_AMP, pins);
    let error = run(
        &CurveRequest {
            model,
            fixture: Fixture::OpAmpOpenLoop,
            biases: None,
            datasheet: None,
        },
        &NoAbort,
    )
    .unwrap_err();
    assert_eq!(
        error,
        CurveRunError::Request(
            "None of the subcircuit's pins is its output. Name the pin that is.".to_owned()
        )
    );
}

#[test]
fn a_raised_abort_cancels_the_curves() {
    let request = CurveRequest {
        model: power_fet(),
        fixture: Fixture::MosOutput,
        biases: None,
        datasheet: None,
    };
    assert_eq!(
        run(&request, &ImmediateAbort),
        Err(CurveRunError::Cancelled)
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_curve_job_on_the_shared_pool_answers_what_the_service_answers() {
    let request = CurveRequest {
        model: CurveModel::card("D1N4148", CurveDevice::Diode, DIODE),
        fixture: Fixture::DiodeForward,
        biases: None,
        datasheet: None,
    };
    let (woken, wake) = std::sync::mpsc::channel();
    let job = CurveJob::start(request.clone(), move || {
        let _ = woken.send(());
    });
    wake.recv_timeout(std::time::Duration::from_secs(600))
        .expect("the job wakes its caller when the answer is in");
    assert_eq!(job.take(), Some(run(&request, &NoAbort)));
    assert_eq!(job.take(), None, "the answer is handed over once");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_cancelled_curve_job_answers_that_it_was_cancelled() {
    let request = CurveRequest {
        model: power_fet(),
        fixture: Fixture::MosOutput,
        biases: None,
        datasheet: None,
    };
    let (woken, wake) = std::sync::mpsc::channel();
    let job = CurveJob::start(request, move || {
        let _ = woken.send(());
    });
    job.cancel();
    wake.recv_timeout(std::time::Duration::from_secs(600))
        .expect("a cancelled job still wakes its caller");
    assert_eq!(job.take(), Some(Err(CurveRunError::Cancelled)));
}

#[test]
fn biases_that_do_not_fit_the_fixture_are_refused_before_any_solve() {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let refused = |values: Vec<BiasValue>, temperatures: Vec<f64>| {
        run(
            &CurveRequest {
                model: model.clone(),
                fixture: Fixture::DiodeForward,
                biases: Some(Biases {
                    temperatures,
                    values,
                }),
                datasheet: None,
            },
            &NoAbort,
        )
        .unwrap_err()
        .to_string()
    };
    assert_eq!(
        refused(vec![span(0.0, 1.0)], vec![25.0]),
        "IF is drawn on decades, so both its ends must be above zero."
    );
    assert_eq!(
        refused(vec![span(1.0e-6, 1.0)], vec![-300.0]),
        "-300 °C is below absolute zero."
    );
    assert_eq!(
        refused(vec![], vec![25.0]),
        "Forward I-V takes 1 biases; 0 were given."
    );
}

#[test]
fn a_request_is_known_by_its_models_text_its_fixture_and_its_biases() {
    let request = CurveRequest {
        model: CurveModel::card("D1N4148", CurveDevice::Diode, DIODE),
        fixture: Fixture::DiodeForward,
        biases: None,
        datasheet: None,
    };
    let mut edited = request.clone();
    let card = &mut edited.model.libraries[0].sources[0];
    *card = ModelSourceFile::new(card.name.clone(), format!("{DIODE} RS=1"));
    let mut other_fixture = request.clone();
    other_fixture.fixture = Fixture::DiodeReverse;
    let mut biased = request.clone();
    biased.biases = Some(Biases {
        temperatures: vec![25.0],
        values: vec![span(1.0e-6, 1.0)],
    });
    let mut warmer = biased.clone();
    warmer.biases.as_mut().unwrap().temperatures = vec![25.000_000_000_1];
    assert_eq!(request.key(), request.clone().key());
    for different in [&edited, &other_fixture, &biased] {
        assert_ne!(request.key(), different.key());
    }
    assert_ne!(biased.key(), warmer.key());
}

#[test]
fn a_request_and_its_answer_survive_the_trip_to_the_browser_worker() {
    let request = CurveRequest {
        model: op_amp(),
        fixture: Fixture::OpAmpSwing,
        biases: None,
        datasheet: None,
    };
    let text = encode_request(&request).unwrap();
    assert_eq!(decode_request(&text).unwrap(), request);
    let answer = run(&request, &NoAbort);
    let bytes = encode_answer(&answer).unwrap();
    assert_eq!(decode_answer(&bytes).unwrap(), answer);
    let cancelled = Err(CurveRunError::Cancelled);
    assert_eq!(
        decode_answer(&encode_answer(&cancelled).unwrap()).unwrap(),
        cancelled
    );
}

/// Datasheet points of a 2N3904's gain at two temperatures, in the units its
/// datasheet prints.
fn gain_points() -> Vec<DatasheetPoints> {
    let gain = |temperature: f64, points: &[(f64, f64)]| DatasheetCurve {
        x: DatasheetAxis {
            quantity: "IC".to_owned(),
            unit: "mA".to_owned(),
        },
        y: DatasheetAxis {
            quantity: "hFE".to_owned(),
            unit: String::new(),
        },
        conditions: vec![
            DatasheetCondition {
                quantity: "VCE".to_owned(),
                unit: "V".to_owned(),
                value: 1.0,
            },
            DatasheetCondition {
                quantity: "T".to_owned(),
                unit: "°C".to_owned(),
                value: temperature,
            },
        ],
        points: points.to_vec(),
    };
    [
        gain(
            25.0,
            &[(0.1, 40.0), (1.0, 70.0), (10.0, 100.0), (100.0, 30.0)],
        ),
        gain(125.0, &[(0.1, 90.0), (10.0, 170.0)]),
    ]
    .iter()
    .map(|curve| {
        DatasheetPoints::of(CurveDevice::Bipolar(Polarity::N), curve)
            .expect("the gain bench plots hFE against IC")
    })
    .collect()
}

#[test]
fn a_bench_is_drawn_where_its_datasheet_points_were_taken() {
    let points = gain_points();
    assert_eq!(points[0].fixture, Fixture::BipolarGain);
    assert!((points[0].x[2] - 10.0e-3).abs() < 1.0e-15);
    let mut request = CurveRequest {
        model: CurveModel::card("Q2N3904", CurveDevice::Bipolar(Polarity::N), NPN),
        fixture: Fixture::BipolarGain,
        biases: None,
        datasheet: DatasheetBiases::of(Fixture::BipolarGain, &points),
    };
    let set = run(&request, &NoAbort).unwrap();
    assert_eq!(set.biases.temperatures, [25.0, 125.0]);
    assert_eq!(set.biases.values[1], BiasValue::Value(1.0));
    for points in &points {
        let curves = set.panes[0]
            .curves
            .iter()
            .filter(|curve| points.are_of(&set, curve))
            .collect::<Vec<_>>();
        let [curve] = curves[..] else {
            panic!("one curve is the datasheet's, not {}", curves.len());
        };
        let drawn = curve.outcome.as_ref().unwrap();
        assert!(drawn.x[0] < points.x[0]);
        assert!(drawn.x.last() > points.x.last());
    }
    // Biases of the reader's own are the ones drawn, and the points taken
    // at others are of none of the curves.
    let key = request.key();
    request.biases = Some(Biases {
        temperatures: vec![25.0],
        values: vec![set.biases.values[0].clone(), BiasValue::Value(5.0)],
    });
    assert_ne!(request.key(), key);
    let own = run(&request, &NoAbort).unwrap();
    assert_eq!(Some(&own.biases), request.biases.as_ref());
    assert!(!points[0].are_of(&own, &own.panes[0].curves[0]));
}

#[test]
fn a_family_is_drawn_at_the_steps_its_datasheet_gives() {
    let at_base = |current: f64| DatasheetCurve {
        conditions: vec![DatasheetCondition {
            quantity: "IB".to_owned(),
            unit: "A".to_owned(),
            value: current,
        }],
        points: vec![(0.5, 8.0), (12.0, 11.0)],
        x: DatasheetAxis {
            quantity: "VCE".to_owned(),
            unit: "V".to_owned(),
        },
        y: DatasheetAxis {
            quantity: "IC".to_owned(),
            unit: "mA".to_owned(),
        },
    };
    let device = CurveDevice::Bipolar(Polarity::P);
    let points = [at_base(50.0e-6), at_base(100.0e-6)]
        .iter()
        .filter_map(|curve| DatasheetPoints::of(device, curve))
        .collect::<Vec<_>>();
    let set = run(
        &CurveRequest {
            model: CurveModel::card("Q2N3906", device, PNP),
            fixture: Fixture::BipolarOutput,
            biases: None,
            datasheet: DatasheetBiases::of(Fixture::BipolarOutput, &points),
        },
        &NoAbort,
    )
    .unwrap();
    let pane = &set.panes[0];
    assert_eq!(pane.step, Some(("−IB".to_owned(), "A".to_owned())));
    assert_eq!(
        pane.curves
            .iter()
            .map(|curve| curve.label.step)
            .collect::<Vec<_>>(),
        [Some(50.0e-6), Some(100.0e-6)]
    );
    let drawn = pane.curves[1].outcome.as_ref().unwrap();
    assert!(drawn.x.last().is_some_and(|end| *end >= 12.0));
    let of = |curve: usize| points[1].are_of(&set, &pane.curves[curve]);
    assert_eq!([of(0), of(1)], [false, true]);
}

#[test]
fn the_fit_error_is_the_curves_distance_from_the_datasheet() {
    let curve = CurveData {
        x: vec![1.0, 10.0, 100.0],
        y: vec![1.0, 2.0, 3.0],
    };
    let fit = |x: &[f64], y: &[f64], log_x| fit_error_percent([(&curve, x, y)], log_x);
    assert_eq!(fit(&[2.0], &[0.0], false), None);
    let on = fit(&[5.5, 55.0], &[1.5, 2.5], false).unwrap();
    assert!(on.abs() < 1.0e-9);
    // Along decades the midpoint of the first decade is √10.
    let along = fit(&[10f64.sqrt()], &[1.5 / 1.1], true).unwrap();
    assert!((along - 10.0).abs() < 1.0e-9, "{along}");
    assert_eq!(fit(&[1000.0], &[1.0], true), None);
    // A family's fit is over the points of all its curves.
    let on: (&CurveData, &[f64], &[f64]) = (&curve, &[10.0], &[2.0]);
    let off: (&CurveData, &[f64], &[f64]) = (&curve, &[10.0], &[2.5]);
    let both = fit_error_percent([on, off], false).unwrap();
    assert!((both - 20.0 / 2f64.sqrt()).abs() < 1.0e-9, "{both}");
}

/// A P-channel power MOSFET card.
const P_POWER_FET: &str = ".model XFP9540 VDMOS(PCHAN Rg=3 Vto=-3.5 Rd=0.1 Rs=40m Rb=60m Kp=6 Lambda=0.01 Cgdmax=1.3n Cgdmin=80p Cgs=900p Cjo=600p Is=10p Vds=-100 Qg=44n)";

/// The widest stretch of a gate-charge curve over which the gate rises less
/// than `rise`: the charge it spans and the gate voltage at its middle.
fn plateau_of(charge: &[f64], gate: &[f64], rise: f64) -> (f64, f64) {
    let mut widest = (0.0, 0.0);
    let mut from = 0;
    for to in 0..gate.len() {
        while gate[to] - gate[from] > rise {
            from += 1;
        }
        if charge[to] - charge[from] > widest.0 {
            widest = (charge[to] - charge[from], (gate[to] + gate[from]) / 2.0);
        }
    }
    widest
}

#[test]
fn a_gate_charge_curve_rises_from_a_discharged_gate_over_its_plateau() {
    // QSPICE and ngspice, given the same bench with its gate started at 0 V
    // by .ic, hold the plateau at 3.63 V and 4.02 V and reach the 10 V
    // drive at 22.08 nC and 25.47 nC.
    let p_channel = CurveModel::card("XFP9540", CurveDevice::Mosfet(Polarity::P), P_POWER_FET);
    for (model, supply, plateau, charge) in [
        (power_fet(), 50.0, 3.625, 22.08e-9),
        (p_channel, 25.0, 4.017, 25.47e-9),
    ] {
        let biases = [2.0 * charge, 10.0, supply, 1.0, 1.0e-3]
            .into_iter()
            .map(BiasValue::Value)
            .collect();
        let set = solved(&model, Fixture::MosGateCharge, biases, &[25.0]);
        let data = set.panes[0].curves[0]
            .outcome
            .as_ref()
            .expect("the gate-charge curve is drawn");
        let (charges, gate) = (&data.x, &data.y);
        let name = &model.name;
        assert!(
            gate[0].abs() < 0.01,
            "{name} starts discharged, not at {} V",
            gate[0]
        );
        let total = charges[charges.len() - 1];
        assert!(
            (total / charge - 1.0).abs() < 0.02,
            "{name} reaches its drive at {total:e} C"
        );
        let (span, level) = plateau_of(charges, gate, 0.2);
        assert!(
            span > 0.2 * total,
            "{name} holds a plateau over {span:e} C of {total:e} C"
        );
        assert!(
            (level - plateau).abs() < 0.03,
            "{name} holds its plateau at {level} V"
        );
    }
}
