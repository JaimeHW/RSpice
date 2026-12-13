//! Points read off a model's own curves, with its parameters then moved
//! far off: each fit comes back to the model's values.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rspice_core::abort_signal::NoAbort;
use rspice_model_library::{DatasheetAxis, DatasheetCondition, DatasheetCurve};

use super::super::{
    BiasValue, Biases, CurveDevice, CurveModel, CurveRequest, CurveRunError, Fixture, Polarity,
    curve_at, run,
};
use super::{FitAnswer, FitOutcome, FitParameter, FitRequest, FitTask, fit};

/// A small-signal diode and bipolar as their vendor publishes them.
const DIODE: &str = ".model D1N4148 D(IS=4.352n N=1.906 BV=110 IBV=100u RS=0.6458 CJO=0.7048p VJ=0.869 M=0.03 FC=0.5 TT=3.48n)";
const NPN: &str = ".model Q2N3904 NPN(IS=6.734f XTI=3 EG=1.11 VAF=74.03 BF=416.4 NE=1.259 ISE=6.734f IKF=66.78m XTB=1.5 BR=0.7371 NC=2 ISC=0 IKR=0 RC=1 CJC=3.638p MJC=0.3085 VJC=0.75 FC=0.5 CJE=4.493p MJE=0.2593 VJE=0.75 TR=239.5n TF=301.2p ITF=0.4 VTF=4 XTF=2 RB=10)";
/// A vertical power MOSFET card.
const POWER_FET: &str = ".model XFET530 VDMOS(Rg=3 Vto=3.2 Rd=40m Rs=25m Rb=50m Kp=8 Lambda=0.01 Cgdmax=1.1n Cgdmin=50p Cgs=700p Cjo=450p Is=10p Vds=100 Qg=26n)";

const NPN_DEVICE: CurveDevice = CurveDevice::Bipolar(Polarity::N);
const NMOS_DEVICE: CurveDevice = CurveDevice::Mosfet(Polarity::N);

/// A parameter to fit: its name, where the fit starts, and its range.
type Moved = (&'static str, f64, f64, f64);

fn marker(at: usize) -> String {
    format!("\u{1}{at}\u{1}")
}

/// `card` with each of `names`' values written as its marker.
fn with_markers(card: &str, names: &[&str]) -> String {
    let mut text = card.to_owned();
    for (at, name) in names.iter().enumerate() {
        let key = format!("{name}=");
        let found = [' ', '(']
            .iter()
            .find_map(|before| text.find(&format!("{before}{key}")))
            .unwrap_or_else(|| panic!("the card writes {name}"));
        let start = found + 1 + key.len();
        let end = text[start..]
            .find([' ', ')'])
            .map_or(text.len(), |length| start + length);
        text.replace_range(start..end, &marker(at));
    }
    text
}

/// The values of `model`'s curve `curve` of `fixture` at each of `x`.
fn read_off(
    model: &CurveModel,
    fixture: Fixture,
    values: Vec<BiasValue>,
    temperature: f64,
    curve: usize,
    x: &[f64],
) -> Vec<(f64, f64)> {
    let set = run(
        &CurveRequest {
            model: model.clone(),
            fixture,
            biases: Some(Biases {
                temperatures: vec![temperature],
                values,
            }),
            datasheet: None,
        },
        &NoAbort,
    )
    .expect("the model's bench solves");
    let pane = &set.panes[0];
    let data = pane.curves[curve]
        .outcome
        .as_ref()
        .expect("the model's curve solves");
    curve_at(data, x, pane.x.log)
        .into_iter()
        .zip(x)
        .map(|(y, x)| (*x, y.expect("the curve passes every x read off it")))
        .collect()
}

fn axis(quantity: &str, unit: &str) -> DatasheetAxis {
    DatasheetAxis {
        quantity: quantity.to_owned(),
        unit: unit.to_owned(),
    }
}

/// A curve of a datasheet: its axes, what it was taken at, its points.
fn sheet(
    x: (&str, &str),
    y: (&str, &str),
    conditions: &[(&str, &str, f64)],
    points: Vec<(f64, f64)>,
) -> DatasheetCurve {
    DatasheetCurve {
        x: axis(x.0, x.1),
        y: axis(y.0, y.1),
        conditions: conditions
            .iter()
            .map(|(quantity, unit, value)| DatasheetCondition {
                quantity: (*quantity).to_owned(),
                unit: (*unit).to_owned(),
                value: *value,
            })
            .collect(),
        points,
    }
}

fn request(
    task: FitTask,
    card: &str,
    name: &str,
    device: CurveDevice,
    moved: &[Moved],
    points: Vec<DatasheetCurve>,
) -> FitRequest {
    let names = moved.iter().map(|(name, ..)| *name).collect::<Vec<_>>();
    FitRequest {
        task,
        model: CurveModel::card(name, device, with_markers(card, &names)),
        parameters: moved
            .iter()
            .enumerate()
            .map(|(at, (name, value, low, high))| FitParameter {
                name: (*name).to_owned(),
                marker: marker(at),
                value: *value,
                low: *low,
                high: *high,
            })
            .collect(),
        points,
    }
}

fn fitted(
    card: &str,
    name: &str,
    device: CurveDevice,
    moved: &[Moved],
    points: Vec<DatasheetCurve>,
) -> FitAnswer {
    let asked = request(FitTask::Fit, card, name, device, moved, points);
    match fit(&asked, &NoAbort, &mut |_| {}) {
        Ok(FitOutcome::Fitted(answer)) => answer,
        other => panic!("the fit answers its values, not {other:?}"),
    }
}

/// Each of `answer`'s values within `within`, relative, of `truth`.
fn came_back(answer: &FitAnswer, moved: &[Moved], truth: &[f64], within: f64) {
    assert!(answer.improved, "the fit improves the model: {answer:?}");
    for ((name, ..), (value, truth)) in moved.iter().zip(answer.values.iter().zip(truth)) {
        assert!(
            ((value - truth) / truth).abs() < within,
            "{name} came back as {value}, not {truth}: {answer:?}"
        );
    }
}

fn npn() -> CurveModel {
    CurveModel::card("Q2N3904", NPN_DEVICE, NPN)
}

/// The 2N3904's gain read off at 5 V, from 10 µA to 100 mA.
fn gain_points() -> DatasheetCurve {
    let currents = [
        10.0e-6, 30.0e-6, 0.1e-3, 0.3e-3, 1.0e-3, 3.0e-3, 10.0e-3, 30.0e-3, 60.0e-3, 100.0e-3,
    ];
    let points = read_off(
        &npn(),
        Fixture::BipolarGain,
        vec![
            BiasValue::Range {
                from: 1.0e-9,
                to: 10.0e-3,
            },
            BiasValue::Value(5.0),
        ],
        25.0,
        0,
        &currents,
    );
    sheet(
        ("IC", "A"),
        ("hFE", ""),
        &[("VCE", "V", 5.0), ("T", "°C", 25.0)],
        points,
    )
}

/// The 2N3904's output curves at 10, 20 and 30 µA of base current.
fn output_points() -> Vec<DatasheetCurve> {
    let steps = [10.0e-6, 20.0e-6, 30.0e-6];
    let voltages = [1.0, 2.0, 4.0, 6.0, 8.0, 10.0];
    (0..steps.len())
        .map(|step| {
            let points = read_off(
                &npn(),
                Fixture::BipolarOutput,
                vec![
                    BiasValue::Range {
                        from: 0.0,
                        to: 10.0,
                    },
                    BiasValue::Steps(steps.to_vec()),
                ],
                25.0,
                step,
                &voltages,
            );
            sheet(
                ("VCE", "V"),
                ("IC", "A"),
                &[("IB", "A", steps[step]), ("T", "°C", 25.0)],
                points,
            )
        })
        .collect()
}

/// The 1N4148's forward curve read off at `voltages`.
fn forward_points(voltages: &[f64]) -> DatasheetCurve {
    let model = CurveModel::card("D1N4148", CurveDevice::Diode, DIODE);
    let points = read_off(
        &model,
        Fixture::DiodeForward,
        vec![BiasValue::Range {
            from: 1.0e-9,
            to: 1.0,
        }],
        25.0,
        0,
        voltages,
    );
    sheet(("VF", "V"), ("IF", "A"), &[("T", "°C", 25.0)], points)
}

const GAIN: [Moved; 4] = [
    ("BF", 100.0, 1.0, 1.0e5),
    ("IKF", 1.0, 1.0e-9, 1.0e4),
    ("ISE", 1.0e-12, 1.0e-30, 1.0),
    ("NE", 2.0, 0.5, 10.0),
];

#[test]
fn a_bipolar_gain_fitted_from_far_off_comes_back_to_the_model() {
    let answer = fitted(NPN, "Q2N3904", NPN_DEVICE, &GAIN, vec![gain_points()]);
    came_back(&answer, &GAIN, &[416.4, 66.78e-3, 6.734e-15, 1.259], 0.01);
    // The gain comes of a junction solved to SPICE's usual tolerances,
    // which hold it to a tenth of a percent or so, as sharp as a fit of it
    // can be.
    assert!(answer.after.is_some_and(|after| after < 0.5), "{answer:?}");
}

#[test]
fn a_bipolar_output_family_fitted_from_far_off_comes_back_to_the_model() {
    let moved = [("BF", 100.0, 1.0, 1.0e5), ("VAF", 10.0, 0.1, 1.0e4)];
    let answer = fitted(NPN, "Q2N3904", NPN_DEVICE, &moved, output_points());
    came_back(&answer, &moved, &[416.4, 74.03], 0.01);
}

#[test]
fn a_diode_forward_curve_fitted_from_far_off_comes_back_to_the_model() {
    let moved = [
        ("IS", 1.0e-12, 1.0e-30, 1.0),
        ("N", 1.2, 0.5, 10.0),
        ("RS", 10.0e-3, 1.0e-6, 1.0e6),
    ];
    let points = forward_points(&[0.35, 0.45, 0.55, 0.65, 0.75, 0.85, 0.95, 1.05]);
    let answer = fitted(DIODE, "D1N4148", CurveDevice::Diode, &moved, vec![points]);
    came_back(&answer, &moved, &[4.352e-9, 1.906, 0.6458], 0.01);
}

#[test]
fn a_mosfet_transfer_curve_fitted_from_far_off_comes_back_to_the_model() {
    let model = CurveModel::card("XFET530", NMOS_DEVICE, POWER_FET);
    let points = read_off(
        &model,
        Fixture::MosTransfer,
        vec![
            BiasValue::Range {
                from: 0.0,
                to: 10.0,
            },
            BiasValue::Value(10.0),
        ],
        25.0,
        0,
        &[4.0, 4.5, 5.0, 6.0, 7.0, 8.0, 9.0],
    );
    let points = sheet(
        ("VGS", "V"),
        ("ID", "A"),
        &[("VDS", "V", 10.0), ("T", "°C", 25.0)],
        points,
    );
    let moved = [("Vto", 2.0, -20.0, 20.0), ("Kp", 1.0, 1.0e-9, 1.0e4)];
    let answer = fitted(POWER_FET, "XFET530", NMOS_DEVICE, &moved, vec![points]);
    came_back(&answer, &moved, &[3.2, 8.0], 0.01);
}

#[test]
fn the_points_of_two_benches_are_fitted_together() {
    let moved = [
        ("BF", 100.0, 1.0, 1.0e5),
        ("VAF", 10.0, 0.1, 1.0e4),
        ("IKF", 1.0, 1.0e-9, 1.0e4),
        ("ISE", 1.0e-12, 1.0e-30, 1.0),
        ("NE", 2.0, 0.5, 10.0),
    ];
    let mut points = output_points();
    points.push(gain_points());
    let answer = fitted(NPN, "Q2N3904", NPN_DEVICE, &moved, points);
    came_back(
        &answer,
        &moved,
        &[416.4, 74.03, 66.78e-3, 6.734e-15, 1.259],
        0.01,
    );
}

#[test]
fn a_parameter_the_points_cannot_decide_is_left_alone_and_named() {
    // Up to 0.45 V the diode carries some tens of microamperes, through
    // which its series resistance drops nothing the points could show.
    let moved = [
        ("IS", 1.0e-12, 1.0e-30, 1.0),
        ("N", 1.2, 0.5, 10.0),
        ("RS", 1.0, 1.0e-6, 1.0e6),
    ];
    let points = forward_points(&[0.3, 0.35, 0.4, 0.45]);
    let answer = fitted(DIODE, "D1N4148", CurveDevice::Diode, &moved, vec![points]);
    assert_eq!(answer.undecided, [2], "{answer:?}");
    assert!(answer.values[2] == 1.0, "RS is left as it was: {answer:?}");
    came_back(&answer, &moved[..2], &[4.352e-9, 1.906], 0.01);
}

#[test]
fn the_points_measured_say_which_parameters_they_decide() {
    let moved = [
        ("IS", 4.0e-9, 1.0e-30, 1.0),
        ("N", 1.9, 0.5, 10.0),
        ("BV", 110.0, 0.1, 1.0e5),
    ];
    let points = forward_points(&[0.45, 0.55, 0.65, 0.75]);
    let asked = request(
        FitTask::Measure,
        DIODE,
        "D1N4148",
        CurveDevice::Diode,
        &moved,
        vec![points],
    );
    assert_eq!(
        fit(&asked, &NoAbort, &mut |_| {}),
        Ok(FitOutcome::Measured(vec![true, true, false]))
    );
}

#[test]
fn a_fit_stopped_while_it_runs_answers_that_it_was_stopped() {
    let asked = request(
        FitTask::Fit,
        NPN,
        "Q2N3904",
        NPN_DEVICE,
        &GAIN,
        vec![gain_points()],
    );
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    let mut steps = 0;
    let answer = fit(&asked, &stop, &mut |_| {
        steps += 1;
        stopping.store(true, Ordering::Relaxed);
    });
    assert_eq!(answer, Err(CurveRunError::Cancelled));
    assert_eq!(steps, 1, "the fit stops at the step it was stopped at");
}
