//! C2, the charge-pump PLL (`tests/mixed-corpus/c02-pll`, variant `mx`): the
//! VCO as a Verilog-A view, the divide-by-20 and phase-frequency detector as
//! a Verilog view, the divide-by-2 a T flip-flop placed from the shelf, the
//! pump and third-order loop filter as a schematic cell over the BSIM3 cards
//! of `pll-models.cir`, and the reference on the top sheet. The deck's A/D
//! bridges and plotting D/As are not drawn: the converters the Connect rules
//! page sets bring the reference and the flip-flop onto the detector's logic
//! inputs at the bridges' 0.5 V.

use super::*;
use crate::state::PortDirectionType;

/// The pump and loop filter of `net/loopf_mx.cir` as their own schematic
/// cell, behind the ports u1n, d1 and vout. The deck's `.ic` holds the
/// filter's three capacitors at 2.5 V from the start; drawn, each capacitor
/// states that initial voltage itself.
fn loop_filter(drawing: &mut Drawing) -> CellViewRef {
    use NetLabelSide::{Above, Right};
    let d = drawing;
    // The pump's two gates come in on the left; the filtered control
    // voltage leaves on the right.
    let u1n = d.port("u1n", PortDirectionType::InputAnalog, (-20, 200), HALF);
    let d1 = d.port("d1", PortDirectionType::InputAnalog, (-20, 320), HALF);
    let vout = d.port("vout", PortDirectionType::OutputAnalog, (760, 260), UPRIGHT);
    let (resistor, capacitor) = (ComponentType::Resistor, ComponentType::Capacitor);
    let source = ComponentType::VoltageSource;
    // The pump's rails.
    let vdd = d.part(source, "vdd", "{vcc}", "", (60, 100), UPRIGHT);
    d.earth(vdd[1]);
    d.wire(&[vdd[0], at(60, 60)]);
    d.name(at(60, 60), "dd", Right);
    let vss = d.part(source, "vss", "0", "", (60, 440), UPRIGHT);
    d.earth(vss[1]);
    // The pump: the PMOS sources charge from the upper rail, the NMOS sinks
    // it to the lower one, both onto dra.
    let n = "w=12u l=0.35u as=24p ad=24p ps=28u pd=28u";
    let mnd = d.part(ComponentType::Nmos, "mnd", "N1", n, (240, 320), UPRIGHT);
    let p = "w=24u l=0.35u as=48p ad=48p ps=52u pd=52u";
    let mpd = d.part(ComponentType::Pmos, "mpd", "P1", p, (240, 200), FLIPPED);
    d.wire(&[at(60, 60), at(260, 60)]);
    d.wire(&[at(260, 60), mpd[2]]);
    for (bulk, source) in [(mpd[3], mpd[2]), (mnd[3], mnd[2])] {
        d.wire(&[bulk, at(bulk.x + 20, bulk.y)]);
        d.wire(&[at(bulk.x + 20, bulk.y), at(source.x + 20, source.y)]);
        d.wire(&[at(source.x + 20, source.y), source]);
    }
    // The ports name the gates' nets.
    d.wire(&[u1n, mpd[1]]);
    d.wire(&[d1, mnd[1]]);
    d.wire(&[mpd[0], at(260, 260)]);
    d.wire(&[at(260, 260), mnd[0]]);
    d.wire(&[mnd[2], at(260, 400)]);
    d.wire(&[at(260, 400), at(60, 400)]);
    d.wire(&[at(60, 400), vss[0]]);
    d.name(at(60, 400), "ss", Right);
    // The third-order filter.
    let r1 = d.part(resistor, "r1", "{r1v}", "", (340, 260), UPRIGHT);
    d.wire(&[at(260, 260), at(290, 260)]);
    d.wire(&[at(290, 260), r1[0]]);
    d.name(at(290, 260), "dra", Above);
    let r2 = d.part(resistor, "r2", "200", "", (400, 340), TURNED);
    d.wire(&[r1[1], at(400, 260)]);
    d.wire(&[at(400, 260), r2[0]]);
    d.name(at(400, 260), "int1", Above);
    let c1 = d.part(capacitor, "c1", "{c1v}", "ic=2.5", (400, 420), TURNED);
    d.wire(&[r2[1], at(400, 380)]);
    d.wire(&[at(400, 380), c1[0]]);
    d.name(at(400, 380), "c1", Right);
    d.earth(c1[1]);
    let c2 = d.part(capacitor, "c2", "5n", "ic=2.5", (480, 340), TURNED);
    d.wire(&[at(400, 260), at(480, 260)]);
    d.wire(&[at(480, 260), c2[0]]);
    d.earth(c2[1]);
    let r3 = d.part(resistor, "r3", "50", "", (560, 260), UPRIGHT);
    d.wire(&[at(480, 260), r3[0]]);
    let c3 = d.part(capacitor, "c3", "0.5n", "ic=2.5", (660, 340), TURNED);
    d.wire(&[r3[1], at(660, 260)]);
    d.wire(&[at(660, 260), c3[0]]);
    d.wire(&[at(660, 260), vout]);
    d.earth(c3[1]);
    d.master("loopf_mx")
}

/// The project as an engineer draws it, its transient running to `stop`
/// from the initial conditions.
pub(super) fn project(stop: &str) -> RunTestHost {
    let mut drawing = Drawing::new("pll");
    drawing.model_library("c02-pll/net/pll-models.cir");
    let filter = loop_filter(&mut drawing);
    let vco = drawing.source_view("vco_pwl", ViewType::VerilogA, "c02-pll/net/vco_pwl.va");
    let pfd = drawing.source_view("div20_pfd", ViewType::Verilog, "c02-pll/net/div20_pfd.v");

    // The forward path left to right along the top: the 10 MHz reference
    // wired straight to the phase-frequency detector, the loop filter and
    // the VCO. The feedback path below: the divide-by-2, a T flip-flop
    // toggling on each rising edge of the VCO's 0-1 V output, T held high
    // and PRE and CLR low, back to the detector.
    use NetLabelSide::{Below, Right};
    let d = &mut drawing;
    let reference = "v1=0 v2=3.3 td=10n tr=1n tf=1n pw=50n per=100n";
    let vref = d.part(
        ComponentType::VoltageSourcePulse,
        "vref",
        "",
        reference,
        (40, 240),
        UPRIGHT,
    );
    d.earth(vref[1]);
    d.wire(&[vref[0], at(40, 200)]);
    d.name(at(40, 200), "ref", Right);

    let oscillator = d.instance(&vco, "xvco", (680, 180), &[("out", "vco_out")]);
    // The flip-flop switches between the VCO's own 0 and 1 V at its 0.5 V,
    // starting low as the divider counting from zero does; Q crosses 0.5 V
    // 100 ps after each clock edge, as the divider's output follows its
    // input 100 ps later.
    let flip_flop = "VHIGH=1 VLOW=0 VTH=0.5 TD=0 TRISE=200p TFALL=200p IC=0";
    let divider = d.functional(
        "rspice.functional.tff",
        "adiv2",
        flip_flop,
        (440, 360),
        &[("CLK", "vco_out"), ("Q", "div2")],
    );
    let toggle = d.part(
        ComponentType::VoltageSource,
        "vt",
        "1",
        "",
        (360, 440),
        UPRIGHT,
    );
    d.earth(toggle[1]);
    let t = Drawing::pin_of(&divider, "T");
    d.wire(&[toggle[0], at(toggle[0].x, t.y), t]);
    let preset = Drawing::pin_of(&divider, "PRE");
    d.wire(&[preset, at(preset.x, preset.y - 20)]);
    d.earth_left(at(preset.x, preset.y - 20));
    d.earth(Drawing::pin_of(&divider, "CLR"));
    let detector = d.instance(&pfd, "xpfd", (360, 190), &[("clkin", "div2")]);
    // The divided clock leaves downward, clear of the pump's two lines.
    let divided = Drawing::pin_of(&detector, "divo");
    let turn = at(divided.x + 20, divided.y);
    d.wire(&[divided, turn, at(turn.x, turn.y + 30)]);
    d.name(at(turn.x, turn.y + 30), "d_divout", Below);
    d.wire(&[at(40, 200), Drawing::pin_of(&detector, "ref")]);
    let filter = d.instance(&filter, "xlf", (520, 180), &[]);
    for (from, to, net) in [("up_n", "u1n", "up_n"), ("dn", "d1", "dn")] {
        let (from, to) = (
            Drawing::pin_of(&detector, from),
            Drawing::pin_of(&filter, to),
        );
        let middle = at(440, from.y);
        d.wire(&[from, middle]);
        d.wire(&[middle, to]);
        d.name(middle, net, NetLabelSide::Above);
    }
    let control = Drawing::pin_of(&filter, "vout");
    d.wire(&[control, at(600, control.y)]);
    d.wire(&[at(600, control.y), Drawing::pin_of(&oscillator, "cont")]);
    d.name(at(600, control.y), "cont", NetLabelSide::Above);

    drawing.variable("vcc", "3.3");
    drawing.variable("r1v", "300");
    drawing.variable("c1v", "10n");
    // The Connect rules page: the a2d converter switching at the bridges'
    // 0.5 V.
    drawing.run_connect_rules(&[
        ("a2d", ConnectRuleColumn::ThresholdLow, "0.5"),
        ("a2d", ConnectRuleColumn::ThresholdHigh, "0.5"),
    ]);
    drawing.transient_from("0.1n", stop, true);
    let tdiv = ".MEAS TRAN tdiv TRIG D(d_divout) VAL=0.5 RISE=1 TD=20u \
                TARG D(d_divout) VAL=0.5 RISE=50 TD=20u";
    drawing.measure("tdiv", tdiv);
    drawing.measure("fdiv", ".MEAS TRAN fdiv PARAM='tdiv/49'");
    drawing.finish()
}

/// The locked control voltage: where the VCO's PWL table gives 400 MHz
/// (the corpus's analytic oracle).
const VLOCK: f64 = 1.943932;

/// The delay of the deck's A/D bridges, which the Connect rules page's
/// converters do not have: the drawn reference and divider reach the
/// detector this much ahead of the deck's, so the deck is the drawing with
/// this much more delay in its loop.
const BRIDGE_DELAY: f64 = 1e-9;

/// The VCO's frequency at control voltage `v`: `net/vco_pwl.va`'s table.
fn vco_frequency(v: f64) -> f64 {
    let (from, to, start) = if v < 1.0 {
        (879.0820e6, 747.2197e6, 0.5)
    } else if v < 1.5 {
        (747.2197e6, 579.9500e6, 1.0)
    } else if v < 2.0 {
        (579.9500e6, 377.2727e6, 1.5)
    } else {
        (377.2727e6, 161.1650e6, 2.0)
    };
    from + (v - start) * (to - from) / 0.5
}

/// Draw C2, save it, reopen it, run both, and hold the runs to each other
/// and to the corpus deck route to `stop`: the control voltage and the
/// divider's edges always, and the lock and its measurement where the run
/// reaches them.
fn exit_run(stop: f64) {
    let stop_text = format!("{}u", stop * 1e6);
    let built = project(&stop_text);
    let reopened = save_and_reopen(&built, "c02");
    let designed = design_route(built);
    let rerun = design_route(reopened);
    assert_eq!(
        digest(&designed),
        digest(&rerun),
        "the reopened project runs to the same result"
    );
    let deck = deck_route(
        "c02-pll/deck/mx.tran.cir",
        ("0.1n", &format!("{stop_text} uic")),
    );

    // The control voltage as the loop pulls in, every half microsecond:
    // within the corpus's 10 mV between the two simulators' locked means,
    // and the ramp the deck's later pump pulses leave behind. Its pulses
    // come BRIDGE_DELAY after the drawing's, and in that time the pump can
    // move the 5 nF on int1 at most by its largest current, the filter's
    // 2.5 V start across R1's 300 ohm: 1.7 mV.
    let ramp = BRIDGE_DELAY * 2.5 / (300.0 * 5e-9);
    let mut time = 0.5e-6;
    while time <= stop {
        let (app, reference) = (
            held_at(&designed, "cont", time),
            held_at(&deck, "cont", time),
        );
        assert!(
            (app - reference).abs() <= 1e-2 + ramp,
            "V(cont) at {time:e}: {app} against {reference}"
        );
        time += 0.5e-6;
    }

    // The divider's edges: each change of D(d_divout) on the deck route
    // BRIDGE_DELAY after the drawing's, as both of the detector's inputs
    // are, give or take the deck's VCO lagging the drawing's. The deck's
    // control voltage runs BRIDGE_DELAY behind, so its VCO falls behind by
    // BRIDGE_DELAY * (f - f0) cycles at frequency f, from f0 at the
    // filter's 2.5 V start: in time, at most BRIDGE_DELAY * (1 - f0 / fmax),
    // with fmax where the deck's control voltage is lowest. The loop takes
    // that lag back by lock, and its overshoot is less than the lag it takes
    // back, so the edges sit within that either way, plus the corpus's 51 ps
    // between the two simulators (fdiv). The level at time zero is no edge.
    let lowest = deck
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| {
            wave.name.eq_ignore_ascii_case("cont") || wave.name.eq_ignore_ascii_case("V(cont)")
        })
        .expect("V(cont) on the deck route")
        .y
        .samples(..)
        .fold(f64::INFINITY, f64::min);
    let lag = BRIDGE_DELAY * (1.0 - vco_frequency(2.5) / vco_frequency(lowest));
    let (app, reference) = (events(&designed, "d_divout"), events(&deck, "d_divout"));
    assert_eq!(app.len(), reference.len(), "{app:?} against {reference:?}");
    for ((time, code), (deck_time, deck_code)) in app.iter().zip(&reference) {
        assert_eq!(code, deck_code, "{app:?} against {reference:?}");
        let expected = if *time == 0.0 {
            0.0
        } else {
            time + BRIDGE_DELAY
        };
        assert!(
            (expected - deck_time).abs() <= lag + 5.1e-11,
            "{app:?} against {reference:?}"
        );
    }

    // Locked, the bridges' delay changes neither the control voltage nor the
    // period: the loop has no phase error left for it to shift.
    if stop >= 25e-6 {
        // vlock (O6 15 mV, O2 10 mV): the locked control voltage's mean.
        let window = (20e-6, 25e-6);
        let mean = |run: &SimulationRun| {
            let samples = 500;
            (0..samples)
                .map(|k| {
                    let time = window.0 + (window.1 - window.0) * (k as f64 + 0.5) / samples as f64;
                    held_at(run, "cont", time)
                })
                .sum::<f64>()
                / samples as f64
        };
        let (app, reference) = (mean(&designed), mean(&deck));
        assert!((app - reference).abs() <= 1e-2, "{app} against {reference}");
        assert!((app - VLOCK).abs() <= 1.5e-2, "{app}");
        // fdiv.meas (O6, 51 ps): the plan's measurement of the locked period.
        let (app, reference) = (measured(&designed, "fdiv"), measured(&deck, "fdiv"));
        assert!(
            (app - reference).abs() <= 5.1e-11,
            "{app:e} against {reference:e}"
        );
        assert!((app - 1e-7).abs() <= 5.1e-11, "{app:e}");
    }
}

/// C2 drawn in the app pulls in as the corpus deck does: the control
/// voltage and every divider edge; and saved and reopened, it runs to the
/// same result. One microsecond keeps the unoptimized build quick and still
/// holds seven rises of the divide-by-40 after its first, each one the
/// detector compares with the reference, as the loop speeds the VCO from
/// its start; the lock is [`c2_locks_as_its_deck`]. No bound was fitted to
/// a window: the control voltage's holds at every instant, and the edges'
/// is read from the lowest control voltage the deck reaches in whatever
/// window runs.
#[test]
fn c2_drawn_saved_and_reopened_pulls_in_as_its_deck() {
    exit_run(1e-6);
}

/// The whole 25 us: the lock and the divider's measured period.
#[test]
#[ignore = "the corpus's whole 25 us run; run with --ignored for the exit evidence"]
fn c2_locks_as_its_deck() {
    exit_run(25e-6);
}
