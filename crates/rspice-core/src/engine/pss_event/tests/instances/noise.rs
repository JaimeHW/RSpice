//! PNOISE of runtime Verilog-A instances on event-shot orbits.

use super::small_signal::pump;
use super::*;
use crate::analysis::HbConfig;
use crate::analysis::pnoise::{PeriodicNoiseEdge, PeriodicNoiseEdgeDirection};
use crate::engine::{
    PeriodicNoiseRequest, PeriodicNoiseSampling, PeriodicNoiseSidebands, PnoiseAnalysisResult,
    PssOperatingPoint, SimulationError,
};
use std::f64::consts::PI;

/// PNOISE halves its steps until what is left of the error of the output's
/// noise, in volts per root hertz, is within this share of it. In V²/Hz that
/// is twice the share.
const RELTOL: Value = 1.0e-3;

/// What PNOISE reads: a node, an output sideband or a sampling, and offsets.
struct Read<'a> {
    node: &'a str,
    sideband: i32,
    sampling: Option<PeriodicNoiseSampling>,
    offsets: &'a [Value],
}

impl<'a> Read<'a> {
    fn of(node: &'a str, offsets: &'a [Value]) -> Self {
        Self {
            node,
            sideband: 0,
            sampling: None,
            offsets,
        }
    }

    fn request(&self) -> PeriodicNoiseRequest<'_> {
        PeriodicNoiseRequest {
            sampling: self.sampling.as_ref(),
            offsets: self.offsets,
            output_node: self.node,
            output_ref: None,
            input_source: None,
            max_sideband: 7,
            sidebands: PeriodicNoiseSidebands {
                input: 0,
                output: self.sideband,
            },
        }
    }
}

/// A deck and the periodic steady state its noise is read on.
struct Noisy {
    engine: Engine,
    netlist: Netlist,
    point: PssOperatingPoint,
}

impl Noisy {
    fn of(deck: &str, config: &PssConfig) -> Self {
        let engine = Engine::new(SimulationConfig::default());
        let netlist = Netlist::parse(deck).expect("the deck parses");
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
            .expect("the orbit certifies");
        assert!(point.is_event_orbit());
        Self {
            engine,
            netlist,
            point,
        }
    }

    fn read(&self, read: &Read<'_>) -> Result<PnoiseAnalysisResult, SimulationError> {
        self.engine.run_pnoise_from_pss_request_with_abort(
            &self.netlist,
            &read.request(),
            &self.point,
            &NoAbort,
        )
    }
}

/// What the sources of `instance` add to `result` at each offset.
fn share(result: &PnoiseAnalysisResult, instance: &str) -> Vec<Value> {
    let mut sum = vec![0.0; result.frequencies.len()];
    let mut found = false;
    for (label, values) in &result.contributors {
        let device = label.split(':').next().unwrap_or(label);
        if device.eq_ignore_ascii_case(instance) {
            found = true;
            for (sum, value) in sum.iter_mut().zip(values) {
                *sum += value;
            }
        }
    }
    assert!(found, "{instance} is not in {:?}", result.contributors);
    sum
}

/// `value` is `want` to what PNOISE is certified to of the whole output,
/// `total`, and a further share `moved` of `want`.
fn assert_noise(what: &str, value: Value, want: Value, total: Value, moved: Value) {
    let allowed = 2.0 * RELTOL * total + moved * want;
    let miss = (value - want).abs();
    eprintln!("{what}: {value:.6e} against {want:.6e}, {miss:.2e} off, of {allowed:.2e}");
    assert!(
        miss <= allowed,
        "{what}: {value:e} against {want:e}, {miss:e} off, beyond {allowed:e}"
    );
}

/// The density of a VCO's white frequency noise, in Hz²/Hz.
const FM: Value = 1.0;

/// An `idtmod` VCO, its sine the module's output, whose frequency `rate`, a
/// function of its control and its parameters, carries white noise of density
/// [`FM`].
fn noisy_vco(name: &str, rate: &str) -> String {
    module(
        name,
        &format!(
            "module idtmod_vco(ctl, out);\n\
             inout ctl, out;\n\
             electrical ctl, out;\n\
             parameter real f0 = 1.0e6;\n\
             parameter real kv = 0.0;\n\
             real phase;\n\
             analog begin\n\
             phase = idtmod({rate} + white_noise({FM:e}, \"fm\"), 0.0, 1.0, 0.0);\n\
             V(out) <+ sin(6.283185307179586 * phase);\n\
             end\n\
             endmodule\n"
        ),
    )
}

/// White frequency noise walks a VCO's phase: `δφ(f)` turns are `n(f)/(2πjf)`
/// and move everything the VCO drives by `δφ/f₀` together.
///
/// - Its sine, `sin 2πφ`, has at `f` the density
///   `S/4·(1/(f − f₀)² + 1/(f + f₀)²)`, on this orbit and, without the switch,
///   on harmonic balance's.
/// - The switch it closes with a hysteresis even about zero is closed for half
///   the period, and its two edges, `A` high, move together. The noise at `f`
///   comes from every odd harmonic, `(A/π)²/(f − m·f₀)²`, whose sum is
///   `S·A²/(4f₀²·cos²(πf/2f₀))`, and a filter after the switch takes it at `f`.
#[test]
fn noise_in_an_idtmods_input_walks_its_phase() {
    // Its frequency reads nothing of the circuit, so only the noise moves it.
    let model = noisy_vco("noisy_vco_open", "f0");
    let (frequency, tau) = (100.0e3, 10.0e-6);
    let vco = format!(
        "vc ctl 0 dc 0.5\n\
         xv ctl vco idtmod_vco f0=100k\n\
         rv vco 0 1k\n\
         .va \"{model}\" idtmod_vco\n"
    );
    let switched = Noisy::of(
        &format!(
            "open-loop vco\n\
             {vco}\
             vd d 0 dc 1\n\
             s1 d sw vco 0 swm\n\
             rs sw 0 1k\n\
             eb g 0 sw 0 1\n\
             rf g f 10k\n\
             cf f 0 1n\n\
             .model swm sw vt=0 vh=0.1 ron=1 roff=1meg\n.end\n"
        ),
        &PssConfig::new(frequency).with_tstab(100.0e-6),
    );
    assert!(switched.point.analysis().recurrence_confirmed);
    let netlist = Netlist::parse(&format!("vco alone\n{vco}.end\n")).expect("the deck parses");
    let hb = switched
        .engine
        .run_hb(&netlist, HbConfig::new(frequency).with_harmonics(16))
        .expect("harmonic balance runs");

    let offsets = [1.0e3, 20.0e3];
    for sideband in [0, 1] {
        let read = Read {
            sideband,
            ..Read::of("vco", &offsets)
        };
        let event = switched.read(&read).expect("PNOISE runs on the VCO");
        let balanced = switched
            .engine
            .run_pnoise_from_hb_request_with_abort(
                &netlist,
                &read.request(),
                &hb.operating_point,
                &NoAbort,
            )
            .expect("PNOISE runs on harmonic balance's orbit");
        for (index, offset) in offsets.into_iter().enumerate() {
            let f = offset + Value::from(sideband) * frequency;
            let want = 0.25 * FM * ((f - frequency).powi(-2) + (f + frequency).powi(-2));
            for (route, result) in [("event", &event), ("balance", &balanced)] {
                assert_noise(
                    &format!("V(vco) at {f} Hz, {route}"),
                    share(result, "xv")[index],
                    want,
                    result.output_noise[index],
                    0.0,
                );
            }
        }
    }
    let height = 1.0e3 / (1.0e3 + 1.0) - 1.0e3 / (1.0e3 + 1.0e6);
    let filtered = switched
        .read(&Read::of("f", &offsets))
        .expect("PNOISE runs behind the switch");
    for (index, offset) in offsets.into_iter().enumerate() {
        let edges = 0.5 * height / (frequency * (0.5 * PI * offset / frequency).cos());
        let want = FM * edges * edges / (1.0 + (2.0 * PI * offset * tau).powi(2));
        assert_noise(
            &format!("V(f) at {offset} Hz"),
            share(&filtered, "xv")[index],
            want,
            filtered.output_noise[index],
            0.0,
        );
    }
}

/// The charge-pump loop of [`pump`] with white noise in its VCO's frequency.
///
/// Sampled once a period, at the VCO's edges, the loop has a closed form. The
/// noise walks the VCO's phase by `n/s` turns, and each edge's phase `φ` moves
/// the end of the pump's pulse by `φ/f₀`, an impulse of `−I·φ/f₀` into the
/// filter. With `A(s) = I·Z(s)·kv/s`, `L` the sum of `A(s + jmω₀)` over every
/// `m` and `N` that of `n(s + jmω₀)/(s + jmω₀)`, the edges' phase is
/// `N/(1 + L)` and V(f) is `−I·Z·N/(1 + L)`. The parts of `n` are independent,
/// and the sum of `1/(ω + mω₀)²` is `T²/(4·sin²(ωT/2))`. So
///
/// - V(f) has the density `S·T²/(4·sin²(ωT/2))·|I·Z/(1 + L)|²`, and
/// - the edges' times, `φ/f₀`, sampled once a period, that with `T` for `I·Z`.
///
/// That is exact for a pulse of no width. Here the pump makes up for the leak
/// with a pulse of `w` = 0.5 V/(2.5 MOhm·100 uA·f₀) = 20 ns. It raises the
/// filter's 630 pF by at most `I·w/C2` by its end, where the edge is, and
/// between edges the filter only falls, so the VCO passes the edge above its
/// mean frequency, by a share `e` of at most `ε = kv·I·w/(C2·f₀)` = 3.2e-3.
/// Its edge moves by `φ/(f₀·(1 + e))`, and nothing else in the loop changes:
/// the closed form holds with `I/(1 + e)` for `I`, in `L` too, and with
/// `1/(f₀·(1 + e))` for the edges' times. The logarithm of `|I/(1 + L)|²` has
/// the slope `2·Re(1/(1 + L))` in that of `I`, and that of `|1/(1 + L)|²` the
/// slope `−2·Re(L/(1 + L))`; `|1 + L|` falls by at most `ε·|L|` on the way.
#[test]
fn a_charge_pump_loops_vco_noise_is_its_sampled_closed_form() {
    use pump::{C1, C2, F0, GAIN, LEAK, PUMP, R1};
    let model = noisy_vco("noisy_vco_pump", "f0 + kv * V(ctl)");
    let noisy = Noisy::of(&pump::deck(&model), &PssConfig::new(F0).with_tstab(1.0e-3));
    assert!(noisy.point.analysis().recurrence_confirmed);
    let offsets = [1.0e3, 10.0e3, 30.0e3];
    let voltage = noisy
        .read(&Read::of("f", &offsets))
        .expect("PNOISE runs on the loop");
    // Where the phase detector sees the VCO's edge.
    let edge = PeriodicNoiseEdge {
        threshold_volts: 0.5,
        direction: PeriodicNoiseEdgeDirection::Rising,
        ..PeriodicNoiseEdge::default()
    };
    let timing = noisy
        .read(&Read {
            sampling: Some(PeriodicNoiseSampling::Edge { edge }),
            ..Read::of("vco", &offsets)
        })
        .expect("PNOISE times the VCO's edges");

    let one = Complex64::new(1.0, 0.0);
    let pumped = |s: Complex64| {
        let admittance = one / (one / (s * C1) + R1) + s * C2 + one / LEAK;
        one * PUMP / admittance
    };
    let width = 0.5 / (LEAK * PUMP * F0);
    let early = GAIN * PUMP * width / (C2 * F0);
    for (index, offset) in offsets.into_iter().enumerate() {
        let s = Complex64::new(0.0, 2.0 * PI * offset);
        // The terms fall as 1/m², and those left out move 1 + L by 5e-6 of it.
        let gain: Complex64 = (-20_000..=20_000)
            .map(|m| s + Complex64::new(0.0, 2.0 * PI * F0 * f64::from(m)))
            .map(|s| pumped(s) * GAIN / s)
            .sum();
        let closed = one + gain;
        let least = closed.norm() - early * gain.norm();
        let edges = FM / (2.0 * F0 * (PI * offset / F0).sin()).powi(2) / closed.norm_sqr();
        assert_noise(
            &format!("V(f) at {offset} Hz"),
            share(&voltage, "xv")[index],
            edges * pumped(s).norm_sqr(),
            voltage.output_noise[index],
            (2.0 * early / least).exp_m1(),
        );
        assert_noise(
            &format!("the VCO's edges at {offset} Hz"),
            share(&timing, "xv")[index],
            edges / (F0 * F0),
            timing.output_noise[index],
            (2.0 * early * (1.0 + gain.norm() / least)).exp_m1(),
        );
    }
}

/// White noise that a module puts into its current, against it, and through a
/// low-pass of its own whose state is an `idt` that reads its own output.
fn filtered_noise(name: &str) -> String {
    module(
        name,
        "module va_filtered(a);\n\
         inout a;\n\
         electrical a, y;\n\
         real w;\n\
         analog begin\n\
         w = white_noise(1.0e-6, \"w\");\n\
         V(y) <+ idt(6.283185307179586e6 * (w - V(y)), 0.0);\n\
         I(a) <+ 1.0e-3 * (V(y) - 0.75 * w);\n\
         end\n\
         endmodule\n",
    )
}

/// One noise process that enters both a current and an `idt`'s input folds
/// through a switched load with the two parts in step: three modules in
/// parallel put `3·S` times `|H(f) − d|²` into the load, `H = 1/(1 + jf/f₀)`
/// and `d` = 0.75, whose square is `d² + (1 − 2d)/(1 + (f/f₀)²)`; were either
/// part's sign lost, `1 + 2d`.
///
/// A switch closed for half of each period takes the load from `r₁` to `r₂`.
/// Its harmonics are `(r₁ + r₂)/2` and `(r₁ − r₂)/(πm)` for odd `m`, and their
/// squares add up to `(r₁² + r₂²)/2`, so the output has
///
/// ```text
/// d²·(r₁² + r₂²)/2 + (1 − 2d)·Σ|l_m|²/(1 + (f/f₀ − m)²)
/// ```
///
/// times `3·S` and the module's millisiemens squared.
#[test]
fn one_process_in_a_current_and_an_idt_folds_in_step() {
    let model = filtered_noise("va_filtered_fold");
    let noisy = Noisy::of(
        &format!(
            "switched load\n\
             vin c 0 sin(0 1 1meg)\n\
             ra x 0 2k\n\
             s1 x b c 0 swm\n\
             rb b 0 1k\n\
             xn x va_filtered m=3\n\
             .model swm sw vt=0 vh=0.1 ron=1 roff=1e9\n\
             .va \"{model}\" va_filtered\n.end\n"
        ),
        &PssConfig::new(1.0e6).with_tstab(5.0e-6),
    );
    assert!(noisy.point.analysis().recurrence_confirmed);
    let offsets = [1.0e4, 0.37e6];
    let result = noisy
        .read(&Read::of("x", &offsets))
        .expect("PNOISE runs behind the switch");
    let across = |r: Value| 2.0e3 * r / (2.0e3 + r);
    let (open, closed) = (across(1.0e9 + 1.0e3), across(1.0e3 + 1.0));
    for (index, offset) in offsets.into_iter().enumerate() {
        let f = offset / 1.0e6;
        let low_pass = |m: i32| 1.0 / (1.0 + (f - f64::from(m)).powi(2));
        // What is left out falls as 1/m³.
        let folded: Value = (1..=2_001)
            .step_by(2)
            .map(|m| {
                let harmonic = (open - closed) / (PI * f64::from(m));
                harmonic * harmonic * (low_pass(m) + low_pass(-m))
            })
            .sum::<Value>()
            + (0.5 * (open + closed)).powi(2) * low_pass(0);
        let want = 3.0
            * 1.0e-12
            * (0.75 * 0.75 * 0.5 * (open * open + closed * closed) + (1.0 - 1.5) * folded);
        assert_noise(
            &format!("V(x) at {offset} Hz"),
            share(&result, "xn")[index],
            want,
            result.output_noise[index],
            0.0,
        );
    }
}

/// The steps that hold every switch to its instant read a module's noise as
/// the recurrence does, an operator's input included, where no noise reaches
/// the switch.
#[test]
fn steps_that_hold_their_switches_read_a_modules_noise_as_the_recurrence_does() {
    let filtered = filtered_noise("va_filtered_held");
    let quiet = module(
        "va_quiet_held",
        "module va_quiet(p, n);\ninout p, n;\nelectrical p, n;\n\
         analog I(p, n) <+ V(p, n) / 1.0e3;\nendmodule\n",
    );
    let deck = sampler(
        "c2 x 0 300p\nxn x va_filtered m=2",
        &format!(".va \"{filtered}\" va_filtered\n.va \"{quiet}\" va_quiet"),
    )
    .replace("r1 in c 1k", "xr in c va_quiet");
    let timed = Noisy::of(&deck, &sampler_config(None));
    assert!(timed.point.analysis().recurrence_confirmed);
    let offsets = [1.0e4, 0.37e6];
    let read = Read::of("x", &offsets);
    let answer = timed.read(&read).expect("PNOISE by the recurrence");
    let held = Noisy {
        point: timed.point.clone().with_rejected_recurrence(),
        ..timed
    };
    let held = held.read(&read).expect("PNOISE with switches held");
    for (index, offset) in offsets.into_iter().enumerate() {
        let total = answer.output_noise[index];
        assert_noise(
            &format!("V(x) at {offset} Hz"),
            share(&held, "xn")[index],
            share(&answer, "xn")[index],
            // Each is certified by itself.
            2.0 * total,
            0.0,
        );
        assert!(share(&answer, "xn")[index] > 0.99 * total);
    }
}

/// A module's resistor and capacitor, two of each in parallel, are the
/// circuit's own in every part of the noise: the resistor's reaches the
/// switch's control, so it moves the switch, and the output is read over the
/// period and sampled in it.
#[test]
fn a_modules_thermal_noise_is_a_resistors() {
    let capacitor = module("va_cap_noise", CAPACITOR);
    let resistor = module(
        "va_res_noise",
        "module va_res(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         parameter real r = 1k;\n\
         analog I(p, n) <+ V(p, n) / r\n\
         + white_noise(4.0 * 1.380649e-23 * $temperature / r, \"thermal\");\n\
         endmodule\n",
    );
    let native = sampler("c2 x 0 300p", "");
    let twin = sampler(
        "xc x 0 va_cap c=150p m=2",
        &format!(".va \"{capacitor}\" va_cap\n.va \"{resistor}\" va_res"),
    )
    .replace("r1 in c 1k", "xr in c va_res r=2k m=2");
    let [native, twin] = [native, twin].map(|deck| Noisy::of(&deck, &sampler_config(None)));
    let offsets = [1.0e4, 0.37e6];
    for phase in [None, Some(200.0)] {
        let read = Read {
            sampling: phase.map(|phase_degrees| PeriodicNoiseSampling::Phase { phase_degrees }),
            ..Read::of("x", &offsets)
        };
        let [native, twin] =
            [&native, &twin].map(|noisy| noisy.read(&read).expect("PNOISE runs on the sampler"));
        for (index, offset) in offsets.into_iter().enumerate() {
            let total = native.output_noise[index];
            let resistors = share(&native, "r1")[index];
            assert!(resistors > 1.0e-3 * total, "{resistors:e} of {total:e}");
            for (what, value, want) in [
                ("the output", twin.output_noise[index], total),
                ("the resistor", share(&twin, "xr")[index], resistors),
            ] {
                assert_noise(
                    &format!("{what} at {offset} Hz, sampled at {phase:?}"),
                    value,
                    want,
                    // Each is certified by itself.
                    2.0 * total,
                    0.0,
                );
            }
        }
    }
}

/// Noise whose power is the square of a `ddt` the module only contributes
/// follows its rate through the period: `C·ω·cos ωt` on a sine source, whose
/// square is `(C·ω)²/2` on average, all of which a resistor turns into the
/// output's noise. Under Gear's method, since a charge straight on a source
/// has its rate alternate where the switch changes under the trapezoid.
#[test]
fn noise_follows_the_rate_of_a_charge_the_module_contributes() {
    let model = module(
        "va_rate_noise",
        "module va_rate(p, a);\n\
         inout p, a;\n\
         electrical p, a;\n\
         real rate;\n\
         analog begin\n\
         rate = ddt(100p * V(p));\n\
         I(p) <+ rate;\n\
         I(a) <+ white_noise(1.0e-12 * rate * rate, \"rate\");\n\
         end\n\
         endmodule\n",
    );
    let noisy = Noisy::of(
        &sampler(
            "c2 x 0 300p\nxn in a va_rate\nra a 0 1k",
            &format!(".va \"{model}\" va_rate"),
        ),
        &sampler_config(Some(IntegrationMethod::Gear2)),
    );
    let offsets = [1.0e4];
    let result = noisy
        .read(&Read::of("a", &offsets))
        .expect("PNOISE runs beside the sampler");
    let rate = 100.0e-12 * 2.0 * PI * 1.0e6;
    assert_noise(
        "V(a)",
        share(&result, "xn")[0],
        1.0e-12 * 0.5 * rate * rate * 1.0e6,
        result.output_noise[0],
        0.0,
    );
}

/// What PNOISE cannot add up on a switched orbit it names, with the reason:
/// noise that changes with frequency, white noise inside a `ddt`, whose folded
/// sum has no bound, and noise that reads an operator no equation does. Noise
/// of either kind that is zero is left out.
#[test]
fn noise_an_event_orbit_cannot_add_up_is_refused_by_name() {
    let read = |name: &str, body: &str| {
        let model = module(
            name,
            &format!(
                "module {name}(p, n);\n\
                 inout p, n;\n\
                 electrical p, n;\n\
                 {body}\n\
                 endmodule\n"
            ),
        );
        let deck = sampler(
            &format!("c2 x 0 300p\nxn x 0 {name}"),
            &format!(".va \"{model}\" {name}"),
        );
        Noisy::of(&deck, &sampler_config(None)).read(&Read::of("x", &[1.0e4]))
    };
    for (name, body, words) in [
        (
            "va_flicker",
            "analog I(p, n) <+ V(p, n) / 1.0e4 + flicker_noise(1.0e-18, 1.0, \"slow\");",
            ["flicker noise of 'xn'", "adds only white noise"],
        ),
        (
            "va_flicker_inside",
            "analog I(p, n) <+ V(p, n) / 1.0e4 + idt(flicker_noise(1.0e-18, 1.0, \"slow\"), 0.0);",
            ["flicker noise of 'xn'", "adds only white noise"],
        ),
        (
            "va_differentiated",
            "analog I(p, n) <+ ddt(1.0e-10 * (V(p, n) + white_noise(1.0e-18, \"w\")));",
            ["'w' of 'xn'", "inside a ddt()"],
        ),
        (
            "va_differentiated_twice",
            "electrical q;\n\
             analog begin\n\
             V(q) <+ idt(ddt(V(p, n) + white_noise(1.0e-18, \"w\")) - 1.0e6 * V(q), 0.0);\n\
             I(p, n) <+ V(p, n) / 1.0e4 + 1.0e-4 * V(q);\n\
             end",
            ["'w' of 'xn'", "inside a ddt()"],
        ),
    ] {
        let refusal = read(name, body)
            .map(drop)
            .expect_err("the noise cannot be added up")
            .to_string();
        eprintln!("{name}: {refusal}");
        for word in words {
            assert!(refusal.contains(word), "{name}: {word:?} is in {refusal:?}");
        }
    }
    let silent = read(
        "va_silent",
        "analog I(p, n) <+ V(p, n) / 1.0e4 + flicker_noise(0.0, 1.0, \"slow\")\n\
         + ddt(1.0e-10 * white_noise(0.0, \"w\"));",
    )
    .expect("noise of no power is left out");
    let listed = |(label, _): &(String, Vec<Value>)| label.to_ascii_lowercase().starts_with("xn");
    assert!(!silent.contributors.iter().any(listed));
}

/// White noise that a module puts straight into a switch's control, at a node
/// that holds no charge, gives its timing jitter no finite value, and PNOISE
/// names the module, however small the gain that the noise's density makes up
/// for: here 0.1 nV/√Hz at the control.
#[test]
fn a_modules_noise_straight_into_a_threshold_is_refused_by_name() {
    let model = module(
        "va_direct",
        "module va_direct(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         analog I(p, n) <+ V(p, n) / 1.0e3 + 1.0e-16 * white_noise(1.0e6, \"w\");\n\
         endmodule\n",
    );
    let deck = format!(
        "a module drives the control\n\
         vin in 0 sin(0 1 1meg)\n\
         xn in ctl va_direct\n\
         vb b 0 dc 1\n\
         s1 b x ctl 0 swm\n\
         r2 x 0 2k\n\
         c2 x 0 300p\n\
         .model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9\n\
         .va \"{model}\" va_direct\n.end\n"
    );
    let refusal = Noisy::of(&deck, &sampler_config(None))
        .read(&Read::of("x", &[1.0e4]))
        .map(drop)
        .expect_err("the jitter has no bound")
        .to_string();
    eprintln!("{refusal}");
    for word in ["Noise from XN reaches the threshold of S1", "node CTL"] {
        let found = refusal.to_ascii_lowercase();
        assert!(
            found.contains(&word.to_ascii_lowercase()),
            "{word:?} is in {refusal:?}"
        );
    }
}

/// What a Verilog-A instance does that no period carries is what PNOISE says
/// of it, as PAC does.
#[test]
fn pnoise_refuses_an_unstated_instance_by_what_it_does() {
    for (name, source, instance, words) in UNSTATED {
        // The PSS finds no orbit for an `idt` that restarts.
        if name.starts_with("va_reset") {
            continue;
        }
        let deck = unstated_deck(name, source, instance);
        let refusal = Noisy::of(&deck, &sampler_config(None))
            .read(&Read::of("x", &[1.0e4]))
            .map(drop)
            .expect_err("the instance is not carried")
            .to_string();
        eprintln!("{name}: {refusal}");
        let says = "PNOISE cannot linearize this steady state: Verilog-A instance";
        for word in words.iter().chain([&says]) {
            assert!(refusal.contains(word), "{name}: {word:?} is in {refusal:?}");
        }
    }
}
