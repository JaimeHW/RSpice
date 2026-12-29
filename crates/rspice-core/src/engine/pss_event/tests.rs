use crate::abort_signal::NoAbort;
use crate::analysis::PssConfig;
use crate::analysis::pss::PssResult;
use crate::identity::AnalysisKind;
use crate::{Complex64, Engine, Netlist, SimulationConfig, Value};

#[cfg(feature = "veriloga")]
mod instances;

fn waveform<'a>(result: &'a PssResult, node: &str) -> &'a [Value] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} in {:?}", result.node_names));
    &result.waveforms[index].values
}

/// The value at `time`, linearly interpolated on the orbit's own mesh.
fn sample(result: &PssResult, node: &str, time: Value) -> Value {
    let values = waveform(result, node);
    let index = result
        .time
        .partition_point(|t| *t <= time)
        .clamp(1, result.time.len() - 1);
    let (t0, t1) = (result.time[index - 1], result.time[index]);
    let (v0, v1) = (values[index - 1], values[index]);
    if t1 == t0 {
        v0
    } else {
        v0 + (v1 - v0) * (time - t0) / (t1 - t0)
    }
}

/// The trapezoidal mean of a node's waveform over the period.
fn mean(result: &PssResult, node: &str) -> Value {
    let values = waveform(result, node);
    let area: Value = result
        .time
        .windows(2)
        .zip(values.windows(2))
        .map(|(t, v)| 0.5 * (v[0] + v[1]) * (t[1] - t[0]))
        .sum();
    area / result.period
}

/// The switched-capacitor filter of the C11 analog-clock twin: two PULSE
/// clocks with nonoverlapping phases drive ideal hysteretic switches.
const SC_PULSE: &str = "sc pulse
.param vcc=1.8
vph1 ph1 0 pulse(0 {vcc} 20n 1n 1n 459n 1u)
vph2 ph2 0 pulse(0 {vcc} 520n 1n 1n 459n 1u)
s1 in a ph1 0 swc
c1 a 0 1p
s2 a out ph2 0 swc
c2 out 0 9p
.model swc sw vt=0.9 vh=0.1 ron=1k roff=1e12
vin in 0 dc 0.5 sin(0.5 0.2 1meg 0 0 -83)
.end
";

#[test]
fn event_shooting_admits_the_timing_it_will_integrate() {
    let input =
        |source| Netlist::parse(&SC_PULSE.replace("sin(0.5 0.2 1meg 0 0 -83)", source)).unwrap();
    let engine = Engine::default();
    let config = PssConfig::new(1e6).with_tstab(10e-6);
    let validate = |netlist: &Netlist| {
        engine.validate_pss_source_contract_with_abort(
            netlist,
            &["vin".into(), "vph1".into(), "vph2".into()],
            &config,
            &NoAbort,
        )
    };
    // Missing PER takes TSTOP, one PSS period, even when stabilization
    // takes ten. The two 10 ns ramps add one 10 ns rectangle to PW.
    let pulse = input("PULSE(0.5 1 0 10n 10n 480n)");
    validate(&pulse).unwrap();
    let solved = engine.run_pss(&pulse, config.clone()).unwrap();
    assert!((mean(&solved.result, "in") - 0.745).abs() < 1e-5);

    // ngspice reads the SFFM delay. A quiet startup is not an orbit.
    let delayed = input("SFFM(0.5 0.1 1meg 0.04 1meg 100u)\n.options rspice_dialect=ngspice");
    for error in [
        validate(&delayed).unwrap_err(),
        engine.run_pss(&delayed, config.clone()).unwrap_err(),
    ] {
        let detail = error.to_string();
        assert!(
            detail.contains("VIN") && detail.contains("tstab"),
            "{detail}"
        );
    }
}

/// The filter's orbit holds the sample its carrier peaks at: the fixed
/// point of y = 0.1·x_s + 0.9·y is x_s = 0.5 + 0.2/(1 + (ω₀·Ron·C1)²)
/// = 0.6999921 V, and v(a) tracks the carrier through Ron·C1 = 1 ns while
/// S1 is closed. Ten periods of transient from the 0.5 V operating point
/// leave v(out) 0.07 V short; the shooting closes it.
#[test]
fn event_shooting_holds_the_switched_capacitor_sample_on_its_orbit() {
    let netlist = Netlist::parse(SC_PULSE).expect("the filter parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(1.0e6).with_tstab(10.0e-6);
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .expect("event shooting solves the switched-capacitor orbit");
    assert!(point.is_event_orbit(), "a switched circuit is event-shot");
    let result = &point.analysis().result;
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("the same orbit");
    eprintln!("certified: {:?}", event.certification);
    let held = mean(result, "out");
    let x_s = 0.5 + 0.2 / (1.0 + (2.0 * std::f64::consts::PI * 1.0e6 * 1.0e-9).powi(2));
    eprintln!(
        "held {held} against {x_s}: Newton {} corrections, {} samples",
        result.iterations,
        result.time.len()
    );
    assert!((held - x_s).abs() <= 5.0e-5, "held {held}, x_s {x_s}");
    let omega = 2.0 * std::f64::consts::PI * 1.0e6;
    let tau = 1.0e-9;
    let gain = 1.0 / (1.0 + (omega * tau).powi(2)).sqrt();
    let tracked =
        0.5 + 0.2 * gain * (omega * 3.0e-7 - 83.0_f64.to_radians() - (omega * tau).atan()).sin();
    for (time, expected) in [(3.0e-7, tracked), (7.0e-7, x_s)] {
        let got = sample(result, "a", time);
        assert!(
            (got - expected).abs() <= 5.0e-5,
            "v(a) at {time:e} s is {got}, the closed form {expected}"
        );
    }
}

/// A half-wave peak detector, a diode into an RC with RC equal to the
/// period, is a circuit both engines admit. Event shooting's orbit meets
/// the fixed-grid shooting orbit at every native mesh point to the two
/// discretizations' difference: T/1024 trapezoidal steps against the
/// transient's own mesh, bisected until it stops moving (1.05e-6 V measured
/// on the 1.33 V peak).
#[test]
fn event_shooting_meets_native_shooting_on_a_diode_rc() {
    let netlist = Netlist::parse(
        "diode rc
vin in 0 sin(0 2 1meg)
d1 in out dmod
r1 out 0 1k
c1 out 0 1n
.model dmod d is=1e-14
.end
",
    )
    .expect("the diode RC parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(1.0e6)
        .with_tstab(5.0e-6)
        .with_points_per_period(1024);
    let native = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .expect("native PSS");
    assert!(!native.is_event_orbit());
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event PSS");
    let (native, event) = (&native.analysis().result, &event.analysis.result);
    let peak = waveform(native, "out")
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    let worst = native
        .time
        .iter()
        .zip(waveform(native, "out"))
        .map(|(time, value)| (sample(event, "out", *time) - value).abs())
        .fold(0.0_f64, Value::max);
    eprintln!("diode RC: worst |event - native| = {worst:e} on a {peak} V peak");
    assert!(
        worst <= 1.0e-5,
        "worst |event - native| = {worst:e} against a {peak} V peak"
    );
}

/// An oscillator whose switch state native shooting cannot carry is refused
/// by name: event shooting solves driven orbits only.
#[test]
fn an_autonomous_switched_orbit_is_refused_by_name() {
    let netlist = Netlist::parse(SC_PULSE).expect("the filter parses");
    let engine = Engine::new(SimulationConfig::default());
    let error = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::autonomous().with_period_guess(1.0e-6),
            &NoAbort,
        )
        .expect_err("an autonomous event orbit is refused");
    assert!(
        error.to_string().contains("analysis.pss.event_autonomous"),
        "{error}"
    );
}

/// A Verilog-A module written where a deck can include it.
#[cfg(feature = "veriloga")]
fn write_module(name: &str, source: &str) -> String {
    let dir = std::env::temp_dir().join(format!("rspice-event-pss-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a module directory");
    let path = dir.join(format!("{name}.va"));
    std::fs::write(&path, source).expect("the module is written");
    path.to_string_lossy().replace('\\', "/")
}

/// A runtime Verilog-A RC whose charge native shooting integrates is a
/// circuit both engines admit; event shooting carries the module's `ddt`
/// state as a coordinate of its own and meets the native orbit to the two
/// discretizations' difference (6.2e-6 V measured on a 1 V drive).
#[cfg(feature = "veriloga")]
#[test]
fn event_shooting_meets_native_shooting_on_a_veriloga_rc() {
    let model = write_module(
        "va_rc",
        "`include \"disciplines.vams\"\n\
         module va_rc(p, n);\n\
         inout p, n;\n\
         electrical p, n, x;\n\
         analog begin\n\
         I(p, x) <+ V(p, x) / 500.0;\n\
         I(x, n) <+ ddt(100.0e-12 * V(x, n));\n\
         end\n\
         endmodule\n",
    );
    let deck = format!(
        "va rc\n\
         V1 in 0 DC 0 SIN(0.5 1 1meg)\n\
         R1 in a 1k\n\
         XVA a 0 va_rc\n\
         .va \"{model}\" va_rc\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(1.0e6).with_points_per_period(1024);
    let native = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .expect("native shooting takes the charge-form module");
    assert!(!native.is_event_orbit());
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event shooting takes it too");
    assert!(
        event.basis.iter().any(|name| name.contains("XVA")),
        "the module's state is a coordinate: {:?}",
        event.basis
    );
    let (native, event) = (&native.analysis().result, &event.analysis.result);
    let worst = native
        .time
        .iter()
        .zip(waveform(native, "a"))
        .map(|(time, value)| (sample(event, "a", *time) - value).abs())
        .fold(0.0_f64, Value::max);
    eprintln!("Verilog-A RC: worst |event - native| = {worst:e}");
    assert!(worst <= 1.0e-5, "worst |event - native| = {worst:e}");
}

/// A Verilog-A sampler holds its input where its clock rises through
/// 0.9 V: `@(cross(V(clk) - 0.9, +1)) held = V(in)` and `V(out) <+ held`.
/// Native shooting refuses it three times over (the crossing, the retained
/// `held` and the voltage contribution); event shooting holds the sample
/// over the whole period: 0.5 + 0.2·sin(ω₀·100.5 ns), where the 1 ns ramp
/// from 100 ns crosses 0.9 V.
#[cfg(feature = "veriloga")]
#[test]
fn event_shooting_holds_a_veriloga_samplers_crossing() {
    let model = write_module(
        "va_sampler",
        "`include \"disciplines.vams\"\n\
         module va_sampler(in, clk, out);\n\
         input in, clk;\n\
         output out;\n\
         electrical in, clk, out;\n\
         real held;\n\
         analog begin\n\
         @(cross(V(clk) - 0.9, +1)) held = V(in);\n\
         V(out) <+ held;\n\
         end\n\
         endmodule\n",
    );
    let deck = format!(
        "va sampler\n\
         vclk clk 0 pulse(0 1.8 100n 1n 1n 498n 1u)\n\
         vin in 0 sin(0.5 0.2 1meg)\n\
         XS in clk out va_sampler\n\
         rl out 0 1k\n\
         .va \"{model}\" va_sampler\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .expect("event shooting solves the sampler");
    assert!(point.is_event_orbit());
    let expected = 0.5 + 0.2 * (2.0 * std::f64::consts::PI * 1.0e6 * 100.5e-9).sin();
    let result = &point.analysis().result;
    let worst = waveform(result, "out")
        .iter()
        .map(|value| (value - expected).abs())
        .fold(0.0_f64, Value::max);
    eprintln!("sampler: worst |out - {expected}| = {worst:e}");
    assert!(worst <= 1.0e-4, "worst |out - held| = {worst:e}");
}

/// A divider whose output toggles at every clock edge comes back only every
/// second period: PSS hands it to event shooting, which refuses it by name
/// with the fundamental that would close it.
#[cfg(feature = "veriloga")]
#[test]
fn a_discrete_state_that_repeats_every_second_period_is_refused_by_name() {
    let model = write_module(
        "va_divider",
        "`include \"disciplines.vams\"\n\
         module va_divider(clk, out);\n\
         input clk;\n\
         output out;\n\
         electrical clk, out;\n\
         integer state;\n\
         analog begin\n\
         @(cross(V(clk) - 0.9, +1)) state = 1 - state;\n\
         V(out) <+ state;\n\
         end\n\
         endmodule\n",
    );
    let deck = format!(
        "va divider\n\
         vclk clk 0 pulse(0 1.8 100n 1n 1n 498n 1u)\n\
         XD clk out va_divider\n\
         rl out 0 1k\n\
         .va \"{model}\" va_divider\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .expect_err("a divide-by-two orbit is not periodic at the clock");
    let text = error.to_string();
    assert!(
        text.contains("analysis.pss.discrete_state_not_periodic")
            && text.contains("every 2 periods"),
        "{text}"
    );
}

/// A module whose `absdelay` history no coordinate carries keeps native
/// shooting's refusal, which names the operator where the module wrote it.
#[cfg(feature = "veriloga")]
#[test]
fn a_delay_history_is_refused_as_opaque_state() {
    let model = write_module(
        "va_delay",
        "`include \"disciplines.vams\"\n\
         module va_delay(in, out);\n\
         input in;\n\
         output out;\n\
         electrical in, out;\n\
         analog V(out) <+ absdelay(V(in), 10n);\n\
         endmodule\n",
    );
    let deck = format!(
        "va delay\n\
         vin in 0 sin(0 1 1meg)\n\
         XD in out va_delay\n\
         rl out 0 1k\n\
         .va \"{model}\" va_delay\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .expect_err("a delay history is refused");
    let text = error.to_string();
    assert!(
        text.contains("analysis.pss.veriloga_operator") && text.contains("`absdelay` at"),
        "{text}"
    );
}
/// PAC around the switched-capacitor twin's event orbit, against the
/// sampled-data transfer: with the sample at t_s = 480.556 ns, the update
/// at t_u = 520.556 ns, a = C1/(C1 + C2) and H_d(ω) = a/(1 − (1 − a)e^{−jωT}),
/// Y_m = H_d·e^{jω(t_s − t_u)}·e^{−jmω₀t_u}·(1 − e^{−jωT})/(j(ω + mω₀)T).
/// The Ron·C time constants (about 1 ns) the closed form neglects move the
/// phase by at most 0.04° at 100 kHz; the allowance is 0.5 % and 0.5°.
#[test]
fn event_pac_meets_the_sampled_data_transfer_of_the_switched_capacitor_twin() {
    use crate::analysis::{PacConfig, PacSweepType};
    use num_complex::Complex64;
    let deck = SC_PULSE.replace(
        "sin(0.5 0.2 1meg 0 0 -83)",
        "sin(0.5 0.2 1meg 0 0 -83) ac 1",
    );
    let netlist = Netlist::parse(&deck).expect("the filter parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e6).with_tstab(10.0e-6),
            &NoAbort,
        )
        .expect("event shooting solves the switched-capacitor orbit");
    let config = PacConfig::new()
        .with_sweep(1.0e3, 1.0e5, 1)
        .with_sweep_type(PacSweepType::Decade)
        .with_sidebands(-1, 1)
        .with_input_source("vin")
        .with_output_node("out");
    let pac = engine
        .run_pac_from_pss_with_abort(&netlist, config, &point, &NoAbort)
        .expect("PAC runs on the event orbit");
    let result = &pac.result;
    let out = result.node_index("out").expect("v(out) is solved");
    let period = 1.0e-6;
    let omega_0 = std::f64::consts::TAU / period;
    let (sample, update) = (480.0e-9 + 1.0e-9 / 1.8, 520.0e-9 + 1.0e-9 / 1.8);
    let share = 0.1;
    assert_eq!(result.frequencies.len(), 3, "{:?}", result.frequencies);
    for (index, &frequency) in result.frequencies.iter().enumerate() {
        let omega = std::f64::consts::TAU * frequency;
        let z_inverse = Complex64::from_polar(1.0, -omega * period);
        for m in [-1, 0, 1] {
            let shifted = omega + f64::from(m) * omega_0;
            let expected = share / (1.0 - (1.0 - share) * z_inverse)
                * Complex64::from_polar(1.0, omega * (sample - update))
                * Complex64::from_polar(1.0, -f64::from(m) * omega_0 * update)
                * (1.0 - z_inverse)
                / (Complex64::i() * shifted * period);
            let got = result
                .get_sideband_data(index, m)
                .expect("the sideband is published")
                .node_voltages[out];
            let magnitude = got.norm() / expected.norm() - 1.0;
            let phase = (got / expected).arg().to_degrees();
            println!(
                "pac {frequency:e} Hz sb {m:+}: {got:.6e} against {expected:.6e} \
                 ({magnitude:+.3e}, {phase:+.3}°)"
            );
            assert!(
                magnitude.abs() < 5.0e-3 && phase.abs() < 0.5,
                "sideband {m} at {frequency:e} Hz: {got} against {expected}"
            );
            let converted = result
                .conversion_matrix
                .get(index, m, 0)
                .expect("the conversion matrix holds the input at sideband 0");
            assert!((converted - got).norm() <= 1.0e-12 * got.norm().max(1.0e-30));
        }
    }
}

/// A gain an `@(initial_step)` block sets is state neither native shooting
/// nor harmonic balance carries: both evaluated the module with the gain at
/// its declared zero and returned a flat orbit, 0 V where the transient
/// swings 1.69 V. Both now refuse the module by name, and PSS hands it to
/// event shooting, whose orbit meets the closed form
/// 2 mA/V · 1 V · |1 kΩ ∥ 100 pF| at 1 MHz = 1.69347 V.
#[cfg(feature = "veriloga")]
#[test]
fn a_gain_an_initial_step_sets_is_carried_by_event_shooting_alone() {
    let model = write_module(
        "va_initial_gain",
        "`include \"disciplines.vams\"\n\
         module va_initial_gain(inp, out);\n\
         input inp;\n\
         output out;\n\
         electrical inp, out;\n\
         real gain;\n\
         analog begin\n\
         @(initial_step) gain = 2.0;\n\
         I(out) <+ -gain * V(inp) * 1m;\n\
         end\n\
         endmodule\n",
    );
    let deck = format!(
        "va initial gain\n\
         vin inp 0 sin(0 1 1meg)\n\
         XG inp out va_initial_gain\n\
         rl out 0 1k\n\
         cl out 0 100p\n\
         .va \"{model}\" va_initial_gain\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    for (analysis, error) in [
        (
            "native shooting",
            engine
                .run_pss_with_continuation_state_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
                .map(|_| ())
                .expect_err("native shooting does not carry the gain"),
        ),
        (
            "harmonic balance",
            engine
                .run_hb(
                    &netlist,
                    crate::analysis::HbConfig::new(1.0e6).with_harmonics(4),
                )
                .map(|_| ())
                .expect_err("harmonic balance does not carry the gain"),
        ),
    ] {
        let text = error.to_string();
        assert!(
            text.contains("analysis.periodic.veriloga")
                && text.contains("'XG'")
                && text.contains("`gain` is written by an event"),
            "{analysis}: {text}"
        );
    }
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .expect("event shooting carries the gain");
    assert!(point.is_event_orbit(), "the gain is event-shot");
    let peak = waveform(&point.analysis().result, "out")
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    let omega_rc = 2.0 * std::f64::consts::PI * 1.0e6 * 1.0e3 * 100.0e-12;
    let expected = 2.0e-3 * 1.0e3 / (1.0 + omega_rc * omega_rc).sqrt();
    eprintln!("initial-step gain: peak {peak} against {expected}");
    assert!(
        (peak - expected).abs() <= 1.0e-3 * expected,
        "peak {peak} against {expected}"
    );
}

/// One-sided PNOISE of `point` at v(out): sampled at `phase` degrees, or the
/// time-averaged sideband zero.
fn event_pnoise(
    netlist: &Netlist,
    point: &crate::engine::PssOperatingPoint,
    offsets: &[Value],
    phase: Option<Value>,
) -> crate::engine::PnoiseAnalysisResult {
    let sampling =
        phase.map(|phase_degrees| crate::engine::PeriodicNoiseSampling::Phase { phase_degrees });
    let request = crate::engine::PeriodicNoiseRequest {
        sampling: sampling.as_ref(),
        offsets,
        output_node: "out",
        output_ref: None,
        input_source: None,
        max_sideband: 7,
        sidebands: crate::engine::PeriodicNoiseSidebands::default(),
    };
    Engine::new(SimulationConfig::default())
        .run_pnoise_from_pss_request_with_abort(netlist, &request, point, &NoAbort)
        .expect("PNOISE runs on the event orbit")
}

const BOLTZMANN_KELVIN: Value = 1.380_649e-23 * 300.15;

/// An RC whose resistor is a switch held closed is a time-invariant filter
/// the event carrier takes: its output is an Ornstein-Uhlenbeck process of
/// variance kT/C. Time-averaged, its noise is 4kT·R/(1 + (ωτ)²); sampled
/// once a period, the samples are AR(1) with pole e^{−T/τ}, whose one-sided
/// spectrum on [0, f₀/2] is 2T·(kT/C)·(1 − a²)/|1 − a·e^{−jωT}|². Every
/// sideband folds into the sampled spectrum; a window of them would not.
#[test]
fn event_pnoise_of_a_held_switch_rc_is_the_ornstein_uhlenbeck_closed_form() {
    let netlist = Netlist::parse(
        "held switch rc\n\
         vdrv in 0 dc 0 sin(0 0.1 1meg)\n\
         vctl ctl 0 dc 1.8\n\
         s1 in out ctl 0 swc\n\
         c1 out 0 1n\n\
         .model swc sw vt=0.9 vh=0.1 ron=1k roff=1e12\n\
         .end\n",
    )
    .expect("the deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .expect("event shooting solves the held RC");
    assert!(point.is_event_orbit(), "a switch circuit is event-shot");
    let (period, tau): (Value, Value) = (1.0e-6, 1.0e3 * 1.0e-9);
    let offsets = [1.0e3, 1.0e5, 4.0e5];
    let averaged = event_pnoise(&netlist, &point, &offsets, None);
    let sampled = event_pnoise(&netlist, &point, &offsets, Some(90.0));
    let pole = (-period / tau).exp();
    for (index, &frequency) in offsets.iter().enumerate() {
        let omega = 2.0 * std::f64::consts::PI * frequency;
        let expected_averaged = 4.0 * BOLTZMANN_KELVIN * 1.0e3 / (1.0 + (omega * tau).powi(2));
        let expected_sampled = 2.0 * period * BOLTZMANN_KELVIN / 1.0e-9 * (1.0 - pole * pole)
            / (Complex64::new(1.0, 0.0) - Complex64::from_polar(pole, -omega * period)).norm_sqr();
        let (a, s) = (averaged.output_noise[index], sampled.output_noise[index]);
        eprintln!(
            "held RC at {frequency:e} Hz: averaged {a:e} against {expected_averaged:e}, \
             sampled {s:e} against {expected_sampled:e}"
        );
        assert!(
            (a / expected_averaged - 1.0).abs() <= 1.0e-2,
            "averaged {a:e}"
        );
        assert!(
            (s / expected_sampled - 1.0).abs() <= 1.0e-2,
            "sampled {s:e}"
        );
    }
    assert_eq!(
        averaged.contributors.len(),
        1,
        "{:?}",
        averaged.contributors
    );
}

/// The C11 analog-clock twin's sampled output noise is the kT/C of its
/// charge sharing: the samples C2 holds after S2 opens are AR(1),
/// y_k = 0.9·y_{k−1} + e_k, with innovation variance 0.19·kT/C2, so the
/// one-sided spectrum of the sample sequence is
/// S_y(f) = 2T·0.19·(kT/C2)/|1 − 0.9·e^{−j2πfT}|². The
/// sample is read at 990 ns, in the hold; 0.556 ns before S2 opens the output
/// still carries the C1–C2 differential noise of the closed switch, which
/// adds a nearly white part the AR(1) form leaves out.
#[test]
fn event_pnoise_samples_the_switched_capacitor_kt_over_c() {
    let netlist = Netlist::parse(SC_PULSE).expect("the filter parses");
    let point = Engine::new(SimulationConfig::default())
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e6).with_tstab(10.0e-6),
            &NoAbort,
        )
        .expect("event shooting solves the switched-capacitor orbit");
    let offsets = [100.0, 1.0e4, 1.0e5, 4.99e5];
    let noise = event_pnoise(&netlist, &point, &offsets, Some(356.4));
    let period = 1.0e-6;
    for (index, &frequency) in offsets.iter().enumerate() {
        let omega = 2.0 * std::f64::consts::PI * frequency;
        let expected = 2.0 * period * 0.19 * BOLTZMANN_KELVIN
            / 9.0e-12
            / (Complex64::new(1.0, 0.0) - Complex64::from_polar(0.9, -omega * period)).norm_sqr();
        let actual = noise.output_noise[index];
        eprintln!("C11 sampled at {frequency:e} Hz: {actual:e} against {expected:e}");
        // The analytic form omits off-switch leakage (about one ppm). The
        // noise response must keep its thermal variance through the drive
        // corner 0.556 ns before each switch opens.
        assert!(
            (actual / expected - 1.0).abs() <= 1.0e-5,
            "{actual:e} against {expected:e}"
        );
    }
    let evidence = noise.sampling.as_ref().expect("sampling evidence");
    assert!((evidence.output.phase_degrees - 356.4).abs() < 1.0e-9);
}

/// `Φ` by the variational recurrence and by forward differences at the
/// stabilized boundary of `deck`.
struct Monodromies {
    exact: Vec<Vec<Value>>,
    differenced: Vec<Vec<Value>>,
    /// `Φ` by central differences of the map, when asked for: their error is
    /// second order in the step where the forward differences' is first.
    central: Option<Vec<Vec<Value>>>,
    /// The seconds the recurrence and the differences took.
    seconds: (f64, f64),
    /// Where the period starts.
    start: Value,
    names: Vec<String>,
}

impl Monodromies {
    fn coordinate(&self, name: &str) -> usize {
        self.names
            .iter()
            .position(|candidate| {
                candidate
                    .trim_start_matches(super::EVENT_BASIS_PREFIX)
                    .eq_ignore_ascii_case(name)
            })
            .unwrap_or_else(|| panic!("{name} is a coordinate of {:?}", self.names))
    }
}

fn both_monodromies(deck: &str, config: &PssConfig) -> Monodromies {
    monodromies(deck, config, None)
}

/// [`both_monodromies`], with central differences of relative step
/// `central` beside them when given.
fn monodromies(deck: &str, config: &PssConfig, central: Option<Value>) -> Monodromies {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let z = prepared
        .basis
        .read(image)
        .expect("the boundary's coordinates");
    let base = orbit.traverse(image, &z, mesh).expect("one period");
    eprintln!("{} events over the period", base.events.len());
    let clock = std::time::Instant::now();
    let exact = orbit
        .variational_jacobian(image, &z, mesh)
        .expect("the recurrence runs")
        .expect("the recurrence is exact here");
    let exact_seconds = clock.elapsed().as_secs_f64();
    let clock = std::time::Instant::now();
    let differenced = orbit
        .finite_difference_jacobian(image, &z, &base, mesh)
        .expect("the differences run");
    let central =
        central.map(|relative| central_monodromy(&orbit, image, (&z, mesh), &base, relative));
    Monodromies {
        exact,
        differenced,
        central,
        seconds: (exact_seconds, clock.elapsed().as_secs_f64()),
        start: image.time,
        names: prepared.basis.names().to_vec(),
    }
}

/// The largest entry difference of two square matrices, relative to the
/// largest entry of the second.
fn worst_relative(exact: &[Vec<Value>], differenced: &[Vec<Value>]) -> (Value, (usize, usize)) {
    let scale = differenced
        .iter()
        .flatten()
        .fold(0.0_f64, |m, v| m.max(v.abs()));
    let mut worst = (0.0, (0, 0));
    for (row, (a, b)) in exact.iter().zip(differenced).enumerate() {
        for (col, (x, y)) in a.iter().zip(b).enumerate() {
            let miss = (x - y).abs() / scale;
            if miss > worst.0 {
                worst = (miss, (row, col));
            }
        }
    }
    worst
}

/// The dominant multiplier of a monodromy.
fn dominant_multiplier(phi: &[Vec<Value>]) -> Complex64 {
    let (multipliers, _) = crate::analysis::pss::ShootingNewtonSolver::new(1.0e-9)
        .compute_floquet_spectrum_with_abort(phi, &NoAbort)
        .expect("the spectrum qualifies");
    multipliers
        .into_iter()
        .max_by(|a, b| a.norm().total_cmp(&b.norm()))
        .expect("a multiplier")
}

/// The C11 analog-clock twin's period map is affine with the switches held
/// to their clocks, so its forward differences are exact up to the
/// traversals' Newton tolerance, and the recurrence meets them there. Both
/// carry the charge-sharing multiplier C2/(C1 + C2) = 0.9 of the held
/// sample; C1's own memory decays through Ron·C1 = 1 ns over the 459 ns S1
/// is closed.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_the_switched_capacitor_twin() {
    let config = PssConfig::new(1.0e6).with_tstab(10.0e-6);
    let Monodromies {
        exact,
        differenced,
        seconds: (fast, slow),
        ..
    } = both_monodromies(SC_PULSE, &config);
    let (worst, at) = worst_relative(&exact, &differenced);
    let (exact_mu, differenced_mu) = (
        dominant_multiplier(&exact),
        dominant_multiplier(&differenced),
    );
    eprintln!(
        "C11 pulse: worst |exact - FD| = {worst:e} of the largest entry at {at:?}; \
         multipliers {exact_mu} and {differenced_mu}; {fast:.3} s against {slow:.3} s"
    );
    assert!(worst <= 1.0e-6, "worst relative miss {worst:e} at {at:?}");
    assert!(
        (exact_mu - Complex64::new(0.9, 0.0)).norm() <= 1.0e-6,
        "{exact_mu}"
    );
}

/// A smooth orbit: a diode with junction charge (CJO = 2 pF) charging an
/// RC through 2 kΩ, whose junction conductance changes over the period by
/// eleven decades. A segment evaluates the junction's charge at the iterate
/// it starts from, as it does a capacitor's, so the recurrence is the
/// derivative of the map. Forward differences carry the map's curvature over
/// their 1e-4 step, 4.2e-6 of the largest entry; central differences, whose
/// error is second order in their 1e-5 step, meet the recurrence to 1e-10.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_diode_with_junction_charge() {
    let deck = "diode rc
vin in 0 sin(0 2 1meg)
r0 in d 2k
d1 d out dmod
r1 out 0 10k
c1 out 0 1n
.model dmod d is=1e-14 cjo=2p
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    assert!(
        prepared
            .orbit(&netlist, &config, &NoAbort)
            .admits_variational(&prepared.image)
            .is_ok(),
        "a junction charge is taken from the segment's start"
    );
    let monodromies = monodromies(deck, &config, Some(1.0e-5));
    let central = monodromies.central.as_deref().expect("central differences");
    let (forward, at) = worst_relative(&monodromies.exact, &monodromies.differenced);
    let (second_order, central_at) = worst_relative(&monodromies.exact, central);
    let (exact_mu, differenced_mu) = (
        dominant_multiplier(&monodromies.exact),
        dominant_multiplier(&monodromies.differenced),
    );
    eprintln!(
        "diode RC with junction charge: |exact - forward| = {forward:e} at {at:?}, \
         |exact - central| = {second_order:e} at {central_at:?}; multipliers {exact_mu} and \
         {differenced_mu}"
    );
    assert!(
        forward <= 1.0e-5,
        "worst relative miss {forward:e} at {at:?}"
    );
    assert!(
        second_order <= 1.0e-8,
        "worst relative miss {second_order:e} at {central_at:?}"
    );
    assert!((exact_mu - differenced_mu).norm() <= 1.0e-5 * differenced_mu.norm());
}

/// A BSIM4 common-source stage with the model's default gate and junction
/// charges, its sine on the gate and 100 pF on the drain: the segment
/// re-takes every one of the model's charges from the iterate it starts
/// from, so the recurrence covers it. The forward differences miss by 1.1e-4
/// of the largest entry, their own error; central differences meet the
/// recurrence to 1.5e-9.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_bsim4_stage_with_gate_charge() {
    let deck = "bsim4 stage
vdd vdd 0 dc 1.2
vin g 0 sin(0.7 0.3 1meg)
m1 d g 0 0 nmod w=1u l=0.1u
rd vdd d 5k
cl d 0 100p
.model nmod nmos level=54
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let monodromies = monodromies(deck, &config, Some(1.0e-5));
    let central = monodromies.central.as_deref().expect("central differences");
    let (forward, at) = worst_relative(&monodromies.exact, &monodromies.differenced);
    let (second_order, central_at) = worst_relative(&monodromies.exact, central);
    eprintln!(
        "BSIM4 stage: |exact - forward| = {forward:e} at {at:?}, |exact - central| = \
         {second_order:e} at {central_at:?}"
    );
    assert!(
        forward <= 1.0e-3,
        "worst relative miss {forward:e} at {at:?}"
    );
    assert!(
        second_order <= 1.0e-7,
        "worst relative miss {second_order:e} at {central_at:?}"
    );
}

/// A switch a state controls: the RC at `c` (R1·C1 = 300 ns) sets when S1
/// connects the RC at `x` to its 1 V supply through Ron, so both instants
/// move with v(c), and each saltation carries its move into x's charge.
///
/// The closed form, on the sine's steady state `v(c) = A·sin(ωt − φ)` with
/// `A = 1/√(1 + (ωR1C1)²)` and `φ = atan(ωR1C1)`: S1 closes where v(c) rises
/// through vt + vh = 0.25 and opens where it falls through vt − vh = 0.15.
/// Closed, x relaxes to `V∞ = R2/(Ron + R2)` through `τ_on = (Ron‖R2)·C2`;
/// open, to `R2/(Roff + R2)` through `τ_off = (Roff‖R2)·C2`. Then
///
/// - `Φ_cc = exp(−T/R1C1)`,
/// - `Φ_xx = exp(−T_on/τ_on − T_off/τ_off)`,
/// - `Φ_xc = Σ (ẋ_old − ẋ_new)(τ_i)·δτ_i/δc₀·exp(−∫ after τ_i)`, with
///   `δτ_i = −exp(−(τ_i − t₀)/R1C1)/v̇(c)(τ_i)` per unit of v(c) at `t₀`.
///
/// The recurrence is the discrete map's derivative: it meets the map's
/// central differences to 1e-5, and both meet the closed form to the
/// trapezoidal steps' error. The map's differences once carried half of each
/// jump (0.050359 against 0.068703): the step that dated a crossing ended
/// just past it, and its trapezoid averaged the open and closed slopes over
/// it. It now ends short of the crossing, and the step after it restarts at
/// order one over a tenth of the mesh's step. An order-one step run on to the
/// mesh's target instead moved its error with the crossing, and `Φ_cc`, which
/// no switch touches, fell 0.4% short (3.553614e-2).
#[test]
fn the_recurrence_carries_a_state_controlled_switchs_saltation() {
    let deck = "sampler
vin in 0 sin(0 1 1meg)
r1 in c 1k
c1 c 0 300p
vb b 0 dc 1
s1 b x c 0 swm
r2 x 0 2k
c2 x 0 300p
.model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let monodromies = monodromies(deck, &config, Some(1.0e-6));
    let (c, x) = (
        monodromies.coordinate("V(c)"),
        monodromies.coordinate("V(x)"),
    );
    let (period, omega) = (1.0e-6, 2.0 * std::f64::consts::PI * 1.0e6);
    let (r1c1, ron, r2, roff, c2) = (300.0e-9, 1.0e3, 2.0e3, 1.0e9, 300.0e-12);
    let amplitude = 1.0 / (1.0 + (omega * r1c1).powi(2)).sqrt();
    let lag = (omega * r1c1).atan();
    let start = monodromies.start;
    let after_start = |phase: Value| {
        let mut instant = (phase + lag) / omega;
        while instant < start {
            instant += period;
        }
        instant
    };
    let closes = after_start((0.25 / amplitude).asin());
    let opens = after_start(std::f64::consts::PI - (0.15 / amplitude).asin());
    assert!(closes < opens && opens < start + period);
    let rate = |instant: Value| amplitude * omega * (omega * instant - lag).cos();
    let (tau_on, settle_on) = (ron * r2 / (ron + r2) * c2, r2 / (ron + r2));
    let (tau_off, settle_off) = (roff * r2 / (roff + r2) * c2, r2 / (roff + r2));
    let (decay_on, decay_off) = (
        (-(opens - closes) / tau_on).exp(),
        (-(start + period - opens) / tau_off).exp(),
    );
    let wrapped_off = (-(period - (opens - closes)) / tau_off).exp();
    // v(x) where S1 closes, from v(x) = settle + (v - settle)·decay around
    // the period.
    let at_close = (settle_off + (settle_on - settle_on * decay_on - settle_off) * wrapped_off)
        / (1.0 - decay_on * wrapped_off);
    let at_open = settle_on + (at_close - settle_on) * decay_on;
    let delay = |instant: Value| -(-(instant - start) / r1c1).exp() / rate(instant);
    let closing = ((settle_off - at_close) / tau_off - (settle_on - at_close) / tau_on)
        * delay(closes)
        * decay_on
        * decay_off;
    let opening = ((settle_on - at_open) / tau_on - (settle_off - at_open) / tau_off)
        * delay(opens)
        * decay_off;
    let expected = [
        ((c, c), (-period / r1c1).exp()),
        ((x, x), decay_on * wrapped_off),
        ((x, c), closing + opening),
    ];
    let central = monodromies.central.as_ref().expect("central differences");
    for ((row, col), closed_form) in expected {
        let (exact, differenced) = (monodromies.exact[row][col], central[row][col]);
        eprintln!(
            "sampler Φ[{}][{}]: recurrence {exact:.6e}, central differences {differenced:.6e}, \
             forward differences {:.6e}, closed form {closed_form:.6e}",
            monodromies.names[row], monodromies.names[col], monodromies.differenced[row][col]
        );
        assert!(
            (exact - differenced).abs() <= 1.0e-5 * differenced.abs(),
            "Φ[{row}][{col}] = {exact:e} against the map's {differenced:e}"
        );
        for value in [exact, differenced] {
            assert!(
                (value - closed_form).abs() <= 1.0e-2 * closed_form.abs(),
                "Φ[{row}][{col}] = {value:e} against {closed_form:e}"
            );
        }
    }
}

/// The sampler's period map is smooth through its switch's crossings, and
/// its orbit certifies. The cut that dates a crossing inside a locked step
/// once accepted every candidate short of it, each a solver floor closer:
/// trapezoid steps that long turned roundoff into the derivative history, the
/// map moved by 5e-8 V between starts 1e-5 V apart, and the orbit's
/// linearization missed its directions by 1.76e-4. A bracketed search now
/// accepts only the end that dates the change, so the map's second
/// difference over those starts is the roundoff of its first.
#[test]
fn the_samplers_period_map_is_smooth_through_its_crossings() {
    let deck = "sampler
vin in 0 sin(0 1 1meg)
r1 in c 1k
c1 c 0 300p
vb b 0 dc 1
s1 b x c 0 swm
r2 x 0 2k
c2 x 0 300p
.model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .expect("the sampler's orbit certifies");
    assert!(point.is_event_orbit());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let z = prepared.basis.read(image).expect("coordinates");
    let names = prepared.basis.names();
    let coordinate = |name: &str| {
        names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} in {names:?}"))
    };
    let (c, x) = (coordinate("event:V(C)"), coordinate("event:V(X)"));
    let end = |offset: Value| {
        let mut trial = z.clone();
        trial[c] += offset;
        orbit
            .traverse(image, &trial, mesh)
            .expect("one period of the map")
            .z_end[x]
    };
    let base = end(0.0);
    let (first, second) = (end(1.0e-5) - base, end(2.0e-5) - base);
    assert!(
        (second - 2.0 * first).abs() <= 1.0e-4 * first.abs(),
        "the map's response to 1e-5 V and 2e-5 V at V(c): {first:e}, {second:e}"
    );
}

/// The check of the orbit's response keeps its least miss over several
/// lengths of the change it makes, so a wrong response has to miss at every
/// one of them. The sampler's V(x) answers V(c) through the instants its
/// switch moves to and nothing else. The recurrence's own response passes;
/// with that one entry 1% off either way, as where a step that a moving
/// instant shortens is taken 1% too long, it is refused.
#[test]
fn a_wrong_response_is_refused_at_every_length_it_is_checked_at() {
    let deck = "sampler
vin in 0 sin(0 1 1meg)
r1 in c 1k
c1 c 0 300p
vb b 0 dc 1
s1 b x c 0 swm
r2 x 0 2k
c2 x 0 300p
.model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let z = prepared.basis.read(image).expect("coordinates");
    let names = prepared.basis.names();
    let coordinate = |name: &str| {
        names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} in {names:?}"))
    };
    let (c, x) = (coordinate("event:V(C)"), coordinate("event:V(X)"));
    let traversal = orbit.traverse(image, &z, mesh).expect("one period");
    let response = orbit
        .variational_jacobian(image, &z, mesh)
        .expect("the recurrence runs")
        .expect("the recurrence is exact here");
    let check = |response: &[Vec<Value>]| {
        orbit.certify_linearization(image, &z, &traversal, mesh, response)
    };
    let miss = check(&response).expect("the recurrence's own response passes");
    assert!(miss <= 1.0e-5, "the right response misses by {miss:e}");
    for share in [0.99, 1.01] {
        let mut wrong = response.clone();
        wrong[x][c] *= share;
        let refusal = check(&wrong).expect_err("a response 1% off is refused");
        let refusal = refusal.to_string();
        assert!(
            refusal.contains("analysis.pss.linearization_uncertified"),
            "{refusal}"
        );
        eprintln!("{share}: {refusal}");
    }
}

/// The map answers its start alone where its edges are set by an input, so
/// each input is checked too. V(out) answers the input at `vc` through the
/// instant the switch opens and nothing else. The recurrence's own response
/// to it passes; with V(out)'s 1% off either way it does not, and nor does
/// the response of an edge counted twice or not at all. An input that moves
/// no edge, and a current, pass on the same terms.
#[test]
fn a_wrong_response_to_an_input_is_not_confirmed() {
    let deck = "pwm switched rc
vin in 0 dc 1
vramp ramp 0 pulse(0 1 0 999n 1n 0 1u)
vc vc 0 dc 0.4
rc vc ctl 1k
cc ctl 0 10p
iadd 0 ctl dc 0
s1 in out ctl ramp swm
c1 out 0 1n
rl out 0 1k
.model swm sw vt=0 vh=1m ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let z = prepared.basis.read(image).expect("coordinates");
    let period = orbit
        .forced_period(AnalysisKind::Pac, image, &z, mesh, None)
        .expect("the recurrence runs")
        .expect("the recurrence is exact here");
    let out = image.circuit.get_node_by_name("out").expect("V(out)") - 1;
    for input in ["vc", "iadd", "vin"] {
        let excitation = super::pac::input_excitation(&image.circuit, input, "PAC").expect(input);
        let response = period.driven_end(&excitation).expect("a sweep");
        let confirmed = |factor: Value| {
            let mut response = response.clone();
            response[out] *= factor;
            orbit
                .confirms_response(image, &z, mesh, &excitation, &response)
                .expect("the nudged periods are solved")
        };
        assert!(confirmed(1.0), "{input}: the right response");
        for factor in [0.99, 1.01, 2.0, 0.0] {
            assert!(!confirmed(factor), "{input}: V(out)'s times {factor}");
        }
    }
}

/// Where the period map did not confirm the recurrence, nothing that moves a
/// switch's change is read from it. PAC refuses an input that reaches the
/// switch's control, PNOISE refuses noise that does, and the loop gain, which
/// has no other way to follow an edge, refuses. An input that moves no change
/// is answered as before: the steps that hold every change to its instant
/// meet the recurrence there.
#[test]
fn a_rejected_recurrence_answers_nothing_that_moves_a_switch() {
    let deck = "pwm switched rc
vin in 0 dc 1
vramp ramp 0 pulse(0 1 0 999n 1n 0 1u)
vc vc 0 dc 0.4
rc vc ctl 1k
cc ctl 0 10p
s1 in a ctl ramp swm
vprobe a out 0
c1 out 0 1n
rl out 0 1k
.model swm sw vt=0 vh=1m ron=1k roff=1e9
.end
";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e6).with_tstab(5.0e-6),
            &NoAbort,
        )
        .expect("the orbit certifies");
    assert!(point.analysis().recurrence_confirmed);
    let rejected = point.clone().with_rejected_recurrence();
    let pac = |point: &crate::engine::PssOperatingPoint, input: &str| {
        let config = crate::analysis::PacConfig::new()
            .with_sweep(1.0e4, 2.0e4, 2)
            .with_sweep_type(crate::analysis::PacSweepType::Linear)
            .with_sidebands(0, 0)
            .with_input_source(input)
            .with_output_node("out");
        engine
            .run_pac_from_pss_with_abort(&netlist, config, point, &NoAbort)
            .map(|pac| {
                let out = pac.result.node_index("out").expect("v(out)");
                pac.result
                    .get_sideband_data(0, 0)
                    .expect("the base band")
                    .node_voltages[out]
            })
    };
    let refused = |refusal: crate::engine::SimulationError, says: &str| {
        let refusal = refusal.to_string();
        assert!(refusal.contains(says), "{refusal}");
        assert!(!refusal.contains("dialect"), "{refusal}");
    };
    let unconfirmed = "could not confirm how far it moves";
    pac(&point, "vc").expect("the recurrence moves the change with the input");
    refused(
        pac(&rejected, "vc").expect_err("the input moves the change"),
        unconfirmed,
    );
    let (moved, held) = (pac(&point, "vin"), pac(&rejected, "vin"));
    let (moved, held) = (moved.expect("vin"), held.expect("vin moves no change"));
    assert!(
        (moved - held).norm() <= 2.0e-3 * moved.norm(),
        "{moved} with the recurrence, {held} without"
    );
    let noise = engine.run_pnoise_from_pss_with_abort(
        &netlist,
        &[1.0e4],
        "out",
        None,
        None,
        5,
        &rejected,
        &NoAbort,
    );
    refused(noise.expect_err("rc's noise moves the change"), unconfirmed);
    let mut config = crate::analysis::stb::StbConfig::new()
        .with_sweep(1.0e4, 2.0e4, 2)
        .with_sweep_type(crate::analysis::stb::StbSweepType::Linear)
        .with_probe("vprobe");
    config.carrier = crate::netlist::StbCarrier::Shooting;
    let gain = engine.run_stb_from_pss_with_abort(&netlist, config, &rejected, &NoAbort);
    refused(
        gain.expect_err("the loop gain has no other way"),
        "could not be followed",
    );
}

/// A switch across its own control node: `s1 a 0 a 0` closes where the RC
/// at `a` rises through VT + VH = 1.2 V and, closed, holds `a` inside its band
/// until it falls below VT − VH = 0.8 V. Its iterates once alternated between
/// the two states at the closing and no step converged, so no period of the
/// map traversed; one period now closes and opens the switch once each.
#[test]
fn a_switch_that_drives_its_own_control_traverses_its_period() {
    let deck = "switch across its own control
vin in 0 sin(0 2 1meg)
r1 in a 1k
c1 a 0 100p
s1 a 0 a 0 swm
.model swm sw vt=1 vh=0.2 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let z = prepared.basis.read(&prepared.image).expect("coordinates");
    let traversal = orbit
        .traverse(&prepared.image, &z, &prepared.mesh)
        .expect("one period of the map");
    let changes: Vec<u64> = traversal.events.iter().map(|event| event.value).collect();
    assert_eq!(changes.len(), 2, "{:?}", traversal.events);
    assert_ne!(changes[0], changes[1]);
}

/// The self-controlled switch's orbit in closed form. Open, `C·v' = (vin −
/// v)/R1 − v/ROFF`; closed, `ROFF` is `RON`. Each state is linear, so from
/// `(t0, v0)` the node is the sine's particular response plus the decay of
/// its difference; the switch closes where `v` rises through 1.2 V and opens
/// where it falls through 0.8 V.
mod self_controlled_closed_form {
    use crate::Value;
    const R1: Value = 1.0e3;
    const C: Value = 100.0e-12;
    const OMEGA: Value = std::f64::consts::TAU * 1.0e6;
    const PERIOD: Value = 1.0e-6;

    fn decay_and_drive(closed: bool) -> (Value, Value) {
        let conductance = 1.0 / R1 + 1.0 / if closed { 1.0e3 } else { 1.0e9 };
        (conductance / C, 2.0 / (R1 * C))
    }

    fn particular(t: Value, closed: bool) -> Value {
        let (a, b) = decay_and_drive(closed);
        b / (a * a + OMEGA * OMEGA) * (a * (OMEGA * t).sin() - OMEGA * (OMEGA * t).cos())
    }

    fn at(t: Value, (t0, v0, closed): (Value, Value, bool)) -> Value {
        let (a, _) = decay_and_drive(closed);
        particular(t, closed) + (v0 - particular(t0, closed)) * (-a * (t - t0)).exp()
    }

    fn changes(v: Value, closed: bool) -> bool {
        if closed { v < 0.8 } else { v > 1.2 }
    }

    /// The segment `start` is in, carried to its first change before `until`.
    fn change_before(start: (Value, Value, bool), until: Value) -> Option<Value> {
        let step = PERIOD / 2000.0;
        let mut t = start.0;
        while t < until {
            let next = (t + step).min(until);
            if changes(at(next, start), start.2) {
                let (mut lo, mut hi) = (t, next);
                while lo < hi && (lo + hi) / 2.0 > lo && (lo + hi) / 2.0 < hi {
                    let mid = (lo + hi) / 2.0;
                    if changes(at(mid, start), start.2) {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                return Some(hi);
            }
            t = next;
        }
        None
    }

    /// The settled orbit: its segments' starts over one period from `from`.
    pub(super) struct Orbit {
        segments: Vec<(Value, Value, bool)>,
    }

    impl Orbit {
        pub(super) fn settled(from: Value) -> Self {
            let mut segment = (0.0, 0.0, false);
            let mut segments = Vec::new();
            let end = from + PERIOD;
            loop {
                match change_before(segment, end) {
                    Some(t) => {
                        segment = (t, if segment.2 { 0.8 } else { 1.2 }, !segment.2);
                        if t >= from - PERIOD {
                            segments.push(segment);
                        }
                    }
                    None => return Self { segments },
                }
            }
        }

        pub(super) fn voltage(&self, t: Value) -> Value {
            let segment = self
                .segments
                .iter()
                .rev()
                .find(|segment| segment.0 <= t)
                .expect("a segment starts before every time of the period");
            at(t, *segment)
        }

        /// The period map's multiplier: each state's decay over its stay,
        /// times each change's saltation, the ratio of the slopes after and
        /// before it.
        pub(super) fn multiplier(&self) -> Value {
            let (closes, opens) = self.change_phases();
            let closed_for = (opens - closes).rem_euclid(PERIOD);
            let (open_decay, _) = decay_and_drive(false);
            let (closed_decay, _) = decay_and_drive(true);
            let slope = |t: Value, v: Value, closed: bool| {
                let (a, b) = decay_and_drive(closed);
                -a * v + b * (OMEGA * t).sin()
            };
            let saltation = |t: Value, v: Value, from_closed: bool| {
                slope(t, v, !from_closed) / slope(t, v, from_closed)
            };
            (-closed_decay * closed_for - open_decay * (PERIOD - closed_for)).exp()
                * saltation(closes, 1.2, false)
                * saltation(opens, 0.8, true)
        }

        /// The changes' phases in the period, closing first.
        pub(super) fn change_phases(&self) -> (Value, Value) {
            let phase = |closed: bool| {
                self.segments
                    .iter()
                    .rev()
                    .find(|segment| segment.2 == closed)
                    .map(|segment| segment.0.rem_euclid(PERIOD))
                    .expect("both changes")
            };
            (phase(true), phase(false))
        }
    }
}

/// A switch across its own control node certifies its orbit. The node falls
/// through 0 V at 577.6 ns of the period, where the mesh certificate once
/// held it to VNTOL alone: the bisections' differences fell 4x each (5.2e-5,
/// 1.3e-5, 3.3e-6 V, the trapezoid's own error) and missed by 1.085x after
/// three. Each node is now held to RELTOL of its swing, as native shooting's
/// certificate holds it; the orbit meets the closed form at every point by
/// 1.7e-5 V against that 1.70e-3 V, its changes fall within 0.11 ns of the
/// closed form's 214.6497 and 393.3229 ns, and its multiplier is 5.6240e-6
/// against the closed form's 5.6274e-6 (the decays, and saltations -0.59815
/// and -1.23712).
#[test]
fn a_switch_that_drives_its_own_control_certifies_its_orbit() {
    let deck = "switch across its own control
vin in 0 sin(0 2 1meg)
r1 in a 1k
c1 a 0 100p
s1 a 0 a 0 swm
.model swm sw vt=1 vh=0.2 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit certifies");
    let result = &event.analysis.result;
    // The published orbit's time is absolute time modulo the period.
    let exact = self_controlled_closed_form::Orbit::settled(20.0e-6);
    let swing = waveform(result, "a")
        .iter()
        .fold(0.0, |peak: Value, value| peak.max(value.abs()));
    let tolerance = 1.0e-3 * swing + 1.0e-6;
    let worst = result
        .time
        .iter()
        .zip(waveform(result, "a"))
        .map(|(&t, &v)| (v - exact.voltage(20.0e-6 + t)).abs())
        .fold(0.0, Value::max);
    assert!(worst <= tolerance, "|V(a) - closed form| = {worst:e} V");
    let (closes, opens) = exact.change_phases();
    for phase in [closes, opens] {
        assert!(
            event
                .certification
                .events
                .iter()
                .any(|(_, published)| (published - phase).abs() <= 1.0e-9),
            "a change at {phase:e} s in {:?}",
            event.certification.events
        );
    }
    let multiplier = exact.multiplier();
    let dominant = result
        .floquet_multipliers
        .iter()
        .map(|value| value.norm())
        .fold(0.0, Value::max);
    assert!(
        (dominant / multiplier - 1.0).abs() < 1.0e-2,
        "multiplier {dominant:e} against {multiplier:e}"
    );
}

/// A deck that states LTE tolerances tighter than its Newton ones holds its
/// event orbit's mesh to them, as native shooting holds its own: both read
/// [`Engine::periodic_refinement_tolerances`]. The switch across its own
/// control, at TIMEINT RELTOL=5e-6 ABSTOL=1e-8, is 4.35e-6 V from the closed
/// form, inside the 8.5e-6 V that tolerance allows on its 1.7 V; held to the
/// Newton tolerances alone it is 1.74e-5 V from it.
#[test]
fn event_shooting_holds_its_mesh_to_the_lte_tolerances_a_deck_states() {
    let deck = |options: &str| {
        format!(
            "switch across its own control
vin in 0 sin(0 2 1meg)
r1 in a 1k
c1 a 0 100p
s1 a 0 a 0 swm
.model swm sw vt=1 vh=0.2 ron=1k roff=1e9
{options}
.end
"
        )
    };
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let engine = Engine::new(SimulationConfig::default());
    let exact = self_controlled_closed_form::Orbit::settled(20.0e-6);
    let worst = |event: &super::EventPss| {
        let result = &event.analysis.result;
        let worst = result
            .time
            .iter()
            .zip(waveform(result, "a"))
            .map(|(&t, &v)| (v - exact.voltage(20.0e-6 + t)).abs())
            .fold(0.0, Value::max);
        eprintln!(
            "certified {:?}; |V(a) - closed form| = {worst:e} V",
            event.certification
        );
        worst
    };
    let solve = |netlist: &Netlist| {
        engine
            .run_event_pss(netlist, None, &config, None, &NoAbort)
            .expect("the orbit certifies")
    };
    let netlist = Netlist::parse(&deck(".options timeint reltol=5e-6 abstol=1e-8")).unwrap();
    let resolved = engine.resolved_for_netlist(&netlist);
    let tolerances = resolved.periodic_refinement_tolerances();
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    eprintln!(
        "event mesh tolerance {:?}, shared rule ({:e}, {:e})",
        prepared.mesh_tolerance,
        tolerances.reltol,
        tolerances.abstol(resolved.voltage_abstol())
    );
    let asked = 5.0e-6 * 1.7;
    let held = worst(&solve(&netlist));
    assert!(held <= asked, "|V(a) - closed form| = {held:e} V");
    let default = worst(&solve(&Netlist::parse(&deck("")).unwrap()));
    assert!(
        default > asked,
        "the default mesh meets {asked:e} V too: {default:e} V"
    );
    assert_eq!(tolerances.reltol, 5.0e-6);
    assert!((tolerances.abstol(resolved.voltage_abstol()) / 1.0e-8 - 1.0).abs() < 1.0e-12);
    assert_eq!(
        prepared.mesh_tolerance,
        (
            tolerances.reltol,
            tolerances.abstol(resolved.voltage_abstol()),
            tolerances.abstol(resolved.current_abstol())
        )
    );
}

/// A 100 kHz trailing-edge PWM converter: S1 is closed while the control
/// `vc` exceeds a 0..1 V sawtooth, so a small signal on `vc` moves the
/// switch's turn-off, the diode carries the rest of the period, and an RC
/// snubber (100 Ω, 1 nF) damps the switch node. `topology` sits between the
/// sources and the models.
fn pwm_converter(vin: Value, vc: Value, topology: &str) -> String {
    format!(
        "pwm converter\nVin in 0 {vin}\nVc vc 0 {vc}\n\
         Vramp ramp 0 PULSE(0 1 0 9.99u 10n 0 10u)\n{topology}\n\
         Rsn sw z 100\nCsn z 0 1n\n\
         .model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)\n\
         .model dfw D(Is=1e-6 N=1.05 Rs=10m)\n.end\n"
    )
}

fn buck(load: Value) -> String {
    pwm_converter(
        12.0,
        0.45,
        &format!(
            "S1 in sw vc ramp swm\nD1 0 sw dfw\nL1 sw x 22u\nRL x out 20m\n\
             C1 out y 22u\nRC y 0 20m\nRload out 0 {load}"
        ),
    )
}

/// The buck into 2 Ω with a second switch in the diode's place, which closes
/// on the control that opens the first.
fn synchronous_buck() -> String {
    buck(2.0)
        .replace("D1 0 sw dfw", "S2 sw 0 ramp vc swm")
        .replace("Vh=1m", "Vh=0")
        .replace("Rsn sw z 100\nCsn z 0 1n\n", "")
}

/// [`CLOSED_LOOP_BUCK`] with that second switch, and no snubber.
fn closed_loop_synchronous_buck() -> String {
    CLOSED_LOOP_BUCK
        .replace("D1 0 sw dfw", "S2 sw 0 ramp comp swm")
        .replace("Rsn sw z 100\nCsn z 0 1n\n", "")
}

fn boost(load: Value) -> String {
    pwm_converter(
        5.0,
        0.55,
        &format!(
            "L1 in x 47u\nRL x sw 20m\nS1 sw 0 vc ramp swm\nD1 sw out dfw\n\
             C1 out y 22u\nRC y 0 20m\nRload out 0 {load}"
        ),
    )
}

/// The orbit of `deck` at 100 kHz, stabilized for `tstab`. The tests take a
/// short stabilization: the shooting lands on the orbit the 2-10 ms one
/// does, within 0.002 dB of its PAC.
fn converter_orbit(
    engine: &Engine,
    netlist: &Netlist,
    tstab: Value,
) -> crate::engine::PssOperatingPoint {
    let point = engine
        .run_pss_operating_point_with_abort(
            netlist,
            PssConfig::new(100.0e3).with_tstab(tstab),
            &NoAbort,
        )
        .expect("the converter's orbit certifies");
    assert!(point.is_event_orbit());
    point
}

/// PAC of V(out) from `input` at 1 kHz and 40 kHz around `point`.
fn converter_pac(
    engine: &Engine,
    netlist: &Netlist,
    point: &crate::engine::PssOperatingPoint,
    input: &str,
) -> [Complex64; 2] {
    use crate::analysis::{PacConfig, PacSweepType};
    let config = PacConfig::new()
        .with_sweep(1.0e3, 40.0e3, 2)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(0, 0)
        .with_input_source(input)
        .with_output_node("out");
    let pac = engine
        .run_pac_from_pss_with_abort(netlist, config, point, &NoAbort)
        .expect("PAC runs on the converter's orbit");
    let out = pac.result.node_index("out").expect("v(out) is solved");
    [0, 1].map(|index| {
        pac.result
            .get_sideband_data(index, 0)
            .expect("sideband 0 is published")
            .node_voltages[out]
    })
}

/// `got` at 1 kHz and 40 kHz against QSPICE's `(dB, degrees)` there, within
/// `(decibels, degrees)`.
fn assert_transfers(
    label: &str,
    got: [Complex64; 2],
    qspice: [(Value, Value); 2],
    (decibels, degrees): (Value, Value),
) {
    for ((frequency, got), (gain, phase)) in [1.0e3, 40.0e3].into_iter().zip(got).zip(qspice) {
        let (got_gain, got_phase) = (20.0 * got.norm().log10(), got.arg().to_degrees());
        let off_gain = got_gain - gain;
        let off_phase = (got_phase - phase + 540.0).rem_euclid(360.0) - 180.0;
        eprintln!(
            "{label} {frequency} Hz: {got_gain:.3} dB {got_phase:.2}° against QSPICE \
             {gain:.3} dB {phase:.2}° ({off_gain:+.4} dB, {off_phase:+.3}°)"
        );
        assert!(
            off_gain.abs() <= decibels && off_phase.abs() <= degrees,
            "{label} at {frequency} Hz: {off_gain:+.4} dB, {off_phase:+.3}° from QSPICE"
        );
    }
}

/// QSPICE's control-to-V(out) transfers at 1 kHz and 40 kHz: a 5 mV sine on
/// Vc, both signs, 1 ns maximum step, read by in-circuit Fourier integrators
/// over whole periods after the orbit settles (2 ms buck CCM, 6 ms boost CCM,
/// 30 ms at 0.25 ns for boost DCM).
const BUCK_CCM_CONTROL: [(Value, Value); 2] = [(21.851, -4.26), (-7.622, -167.55)];
const BOOST_CCM_CONTROL: [(Value, Value); 2] = [(29.235, -17.61), (-8.961, 108.97)];
const BOOST_DCM_CONTROL: [(Value, Value); 2] = [(6.245, -83.00), (-20.551, -130.71)];
/// The synchronous buck's into 2 Ω, with a second switch in the diode's place,
/// after 4 ms.
const SYNCHRONOUS_BUCK_CONTROL: [(Value, Value); 2] = [(21.562, -4.33), (-7.914, -167.82)];
/// QSPICE's line-to-V(out) transfers, the same way with a 50 mV sine on Vin
/// (10 mV, 30 ms settle for boost DCM).
const BUCK_CCM_LINE: [(Value, Value); 2] = [(-6.956, -4.29), (-36.399, -167.50)];
const BOOST_CCM_LINE: [(Value, Value); 2] = [(8.553, -10.73), (-43.195, -172.60)];
const BOOST_DCM_LINE: [(Value, Value); 2] = [(-9.259, -83.01), (-40.801, -130.75)];

/// A buck converter in continuous conduction (12 V to 5.4 V into 2 Ω): the
/// control moves the switch's turn-off and PAC carries that edge into the
/// output, to QSPICE's control-to-output transfer. The line reaches no
/// switch control, so its transfer is what the held-switch period gave.
#[test]
fn event_pac_meets_qspice_through_a_buck_converters_moving_edge() {
    let netlist = Netlist::parse(&buck(2.0)).expect("the buck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = converter_orbit(&engine, &netlist, 100.0e-6);
    let control = converter_pac(&engine, &netlist, &point, "Vc");
    assert_transfers("buck CCM control", control, BUCK_CCM_CONTROL, (0.05, 0.25));
    let line = converter_pac(&engine, &netlist, &point, "Vin");
    assert_transfers("buck CCM line", line, BUCK_CCM_LINE, (0.02, 0.3));
}

/// A boost converter in continuous conduction (5 V to 11 V into 12 Ω), whose
/// control-to-output transfer has the right-half-plane zero's phase.
#[test]
fn event_pac_meets_qspice_through_a_boost_converters_moving_edge() {
    let netlist = Netlist::parse(&boost(12.0)).expect("the boost parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = converter_orbit(&engine, &netlist, 100.0e-6);
    let control = converter_pac(&engine, &netlist, &point, "Vc");
    assert_transfers(
        "boost CCM control",
        control,
        BOOST_CCM_CONTROL,
        (0.02, 0.15),
    );
    let line = converter_pac(&engine, &netlist, &point, "Vin");
    assert_transfers("boost CCM line", line, BOOST_CCM_LINE, (0.01, 0.05));
}

/// The boost into 120 Ω, in discontinuous conduction: the inductor's current
/// returns to zero inside the period, so the diode's turn-off is a second
/// change, which the control does not move.
#[test]
fn event_pac_meets_qspice_through_a_discontinuous_boosts_moving_edge() {
    let netlist = Netlist::parse(&boost(120.0)).expect("the boost parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = converter_orbit(&engine, &netlist, 100.0e-6);
    // Every PSS result carries its multipliers, the retained monodromy's own
    // eigenvalues: the slowest mode decays by 0.9914 per period.
    let analysis = point.analysis();
    let slowest = analysis
        .result
        .floquet_multipliers
        .iter()
        .map(|multiplier| multiplier.norm())
        .fold(0.0, Value::max);
    eprintln!("discontinuous boost's slowest multiplier {slowest:.6}");
    assert_eq!(slowest, dominant_multiplier(&analysis.monodromy).norm());
    assert!(
        (slowest - 0.9914).abs() <= 5.0e-4,
        "slowest multiplier {slowest}"
    );
    let control = converter_pac(&engine, &netlist, &point, "Vc");
    assert_transfers("boost DCM control", control, BOOST_DCM_CONTROL, (0.08, 0.2));
    let line = converter_pac(&engine, &netlist, &point, "Vin");
    assert_transfers("boost DCM line", line, BOOST_DCM_LINE, (0.01, 0.05));
}

/// QSPICE's steady states: the mean of V(out) over the last period of a
/// long transient at 1 ns maximum step, with the deck's own options. The
/// buck into 50 Ω (discontinuous) after 60 ms; 9.0224964 V after 30 ms.
const BUCK_DCM_MEAN_OUT: Value = 9.0223817;
/// The boost into 120 Ω (discontinuous) with reltol=1e-5, vntol=1e-8 and
/// abstol=1e-14, after 50 ms; 12.5427524 V after 30 ms.
const TIGHT_BOOST_DCM_MEAN_OUT: Value = 12.5427788;

/// `deck`'s orbit at 100 kHz after `tstab`, whose mean V(out) meets QSPICE's
/// `reference` within 0.05%.
fn assert_mean_out(label: &str, deck: &str, tstab: Value, reference: Value) {
    let netlist = Netlist::parse(deck).expect("the converter parses");
    let event = Engine::new(SimulationConfig::default())
        .run_event_pss(
            &netlist,
            None,
            &PssConfig::new(100.0e3).with_tstab(tstab),
            None,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("{label}: the orbit certifies: {error}"));
    let got = mean(&event.analysis.result, "out");
    let off = got / reference - 1.0;
    eprintln!(
        "{label}: mean V(out) {got:.7} V against QSPICE {reference:.7} V ({:+.4}%), {} \
         corrections, certified {:?}",
        100.0 * off,
        event.analysis.iterations,
        event.certification
    );
    assert!(
        off.abs() <= 5.0e-4,
        "{label}: {:+.4}% from QSPICE",
        100.0 * off
    );
}

/// The buck into 50 Ω, in discontinuous conduction with its RC snubber
/// ringing the switch node after the diode stops. Its period map is curved
/// over a finite difference's step: one forward difference missed the exact
/// recurrence by 2.3e-3 and refused the orbit, where a central one, with the
/// curvature extrapolated away, meets it.
#[test]
fn event_shooting_meets_qspice_on_a_discontinuous_buck_with_a_snubber() {
    assert_mean_out("snubbed DCM buck", &buck(50.0), 200.0e-6, BUCK_DCM_MEAN_OUT);
}

/// The same buck with its sawtooth delayed by 1 µs: the orbit is the same,
/// shifted, and its mean the same.
#[test]
fn event_shooting_meets_qspice_on_a_discontinuous_buck_whose_ramp_is_delayed() {
    let deck = buck(50.0).replace("PULSE(0 1 0 9.99u", "PULSE(0 1 1u 9.99u");
    assert_mean_out(
        "snubbed DCM buck, ramp 1 µs late",
        &deck,
        200.0e-6,
        BUCK_DCM_MEAN_OUT,
    );
}

/// The boost into 120 Ω under tight tolerances. Its orbit's deviation from
/// each bisection falls from 161 tolerances to 5.5 and 1.03, the first two on
/// the snubber's capacitor and the last at the diode's turn-off.
#[test]
fn event_shooting_meets_qspice_on_a_tight_tolerance_discontinuous_boost() {
    let deck = boost(120.0).replace(
        ".end\n",
        ".options reltol=1e-5 vntol=1e-8 abstol=1e-14\n.end\n",
    );
    assert_mean_out("tight DCM boost", &deck, 200.0e-6, TIGHT_BOOST_DCM_MEAN_OUT);
}

/// A 1 MHz discontinuous buck with nothing but its diode's 300 pF at the
/// switch node, which rings at 6 MHz with the inductor from the diode's
/// turn-off to the next period.
const RINGING_BUCK: &str = "ringing buck
Vin in 0 12
Vramp ramp 0 PULSE(0 1 0 0.999u 1n 0 1u)
Vc vc 0 0.45
S1 in sw vc ramp swm
D1 0 sw dfw
L1 sw x 2.2u
RL x out 20m
C1 out y 220n
RC y 0 20m
Rload out 0 50
.model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)
.model dfw D(Is=1e-6 N=1.05 Rs=10m Cjo=300p)
.end
";

/// The ringing buck's orbit and its control-to-output transfer at 33.3 kHz,
/// with the time steps its ring asks for. On a fixed grid of 256 points the
/// orbit was 0.017% off. QSPICE settles 300 us at 0.0125 ns; its transfer is
/// the mean of both signs of a 1 mV sine on Vc over 300 us after that.
#[test]
fn a_buck_that_rings_meets_qspice() {
    use crate::analysis::PacConfig;
    const MEAN_OUT: Value = 8.744276;
    const CONTROL: (Value, Value) = (24.259, -7.94);
    let netlist = Netlist::parse(RINGING_BUCK).expect("the buck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e6).with_tstab(20.0e-6),
            &NoAbort,
        )
        .expect("the ringing buck's orbit certifies");
    let got = mean(&point.analysis().result, "out");
    let off = got / MEAN_OUT - 1.0;
    eprintln!("ringing buck: mean V(out) {got:.6} V, {:+.4}%", 100.0 * off);
    assert!(off.abs() <= 1.0e-4, "{:+.4}% from QSPICE", 100.0 * off);

    let config = PacConfig::new()
        .with_sweep(1.0e6 / 30.0, 1.0e6 / 30.0, 1)
        .with_sidebands(0, 0)
        .with_input_source("Vc")
        .with_output_node("out");
    let pac = engine
        .run_pac_from_pss_with_abort(&netlist, config, &point, &NoAbort)
        .expect("PAC runs on the ringing buck's orbit");
    let out = pac.result.node_index("out").expect("v(out) is solved");
    let gain = pac
        .result
        .get_sideband_data(0, 0)
        .expect("sideband 0 is published")
        .node_voltages[out];
    let (decibels, degrees) = (20.0 * gain.norm().log10(), gain.arg().to_degrees());
    eprintln!("ringing buck: {decibels:.3} dB, {degrees:.2} degrees at 33.3 kHz");
    assert!(
        (decibels - CONTROL.0).abs() <= 0.1 && (degrees - CONTROL.1).abs() <= 0.5,
        "{decibels:.3} dB, {degrees:.2} degrees against QSPICE's {CONTROL:?}"
    );
}

/// A 1 MHz buck in continuous conduction under a slow voltage loop, its
/// diode's 300 pF at the switch node. The switch opens where the ramp meets
/// the loop's own voltage, among time steps the edge after it makes
/// picoseconds long, so a change of the start moves the opening past several
/// of them. The check of the orbit's response took what that changes in the
/// mesh's error for a response the search had missed, and refused this orbit
/// at every number of points. V(comp), which sets the duty cycle, is what the
/// loop does not hold to its reference: QSPICE's mean over the last 10 us of
/// 400 us is 0.44107, 0.44111 and 0.44109 V at 0.1, 0.05 and 0.025 ns.
#[test]
fn a_ringing_buck_under_its_own_loop_meets_qspice() {
    const MEAN_COMP: Value = 0.44109;
    let deck = "ringing buck under a voltage loop
Vin in 0 12
Vramp ramp 0 PULSE(0 1 0 0.999u 1n 0 1u)
Vref ref 0 PWL(0 0 20u 2.5)
Rf1 out fb 10k
Rf2 fb 0 10k
G1 0 comp ref fb 0.1m
Ccomp comp 0 10n
Ro comp 0 10Meg
S1 in sw comp ramp swm
D1 0 sw dfw
L1 sw x 2.2u
RL x out 20m
C1 out y 2.2u
RC y 0 20m
Rload out 0 2
.model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)
.model dfw D(Is=1e-6 N=1.05 Rs=10m Cjo=300p)
.end
";
    let netlist = Netlist::parse(deck).expect("the buck parses");
    let config = PssConfig::new(1.0e6)
        .with_tstab(30.0e-6)
        .with_points_per_period(64);
    let event = Engine::new(SimulationConfig::default())
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("the closed loop's orbit certifies");
    let got = mean(&event.analysis.result, "comp");
    let off = got / MEAN_COMP - 1.0;
    eprintln!(
        "closed-loop ringing buck: {} steps, mean V(comp) {got:.6} V, {:+.4}%, the response \
         within {:.1e}",
        event.analysis.result.time.len(),
        100.0 * off,
        event.certification.linearization_miss
    );
    assert!(off.abs() <= 5.0e-4, "{:+.4}% from QSPICE", 100.0 * off);
}

/// The points a deck asks for bound the longest step from above, whatever
/// the orbit's own error would allow.
#[test]
fn an_orbits_longest_step_is_no_longer_than_the_points_asked_for() {
    let netlist = Netlist::parse(&buck(2.0)).expect("the buck parses");
    let longest = |points: usize| {
        let config = PssConfig::new(100.0e3)
            .with_tstab(100.0e-6)
            .with_points_per_period(points);
        let event = Engine::new(SimulationConfig::default())
            .run_event_pss(&netlist, None, &config, None, &NoAbort)
            .expect("the buck's orbit certifies");
        let time = &event.analysis.result.time;
        let longest = time
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .fold(0.0, Value::max);
        eprintln!(
            "{points} points asked for: {} taken, the longest step {longest:e} s",
            time.len()
        );
        longest * 100.0e3
    };
    let asked = 600;
    let bound = (1.0 + 1.0e-9) / asked as Value;
    assert!(
        longest(256) > bound,
        "the buck's own error asks for as short a step"
    );
    assert!(longest(asked) <= bound);
}

/// A voltage-mode buck under its own loop: a transconductance error amplifier
/// drives the switch's control from the output, so the line moves the switch
/// edge through the loop. `Vprobe` breaks the loop between the output and the
/// divider, a 0 V source a loop-gain measurement takes as its probe.
const CLOSED_LOOP_BUCK: &str = "closed-loop buck
Vin in 0 12
Vramp ramp 0 PULSE(0 1 0 9.99u 10n 0 10u)
Vref ref 0 PWL(0 0 200u 2.5)
Vprobe out outp 0
Rf1 outp fb 10k
Rf2 fb 0 10k
G1 0 comp ref fb 0.1m
Ccomp comp 0 100n
Ro comp 0 10Meg
S1 in sw comp ramp swm
D1 0 sw dfw
L1 sw x 22u
RL x out 20m
C1 out y 22u
RESR y 0 20m
Rload out 0 2
Rsn sw z 100
Csn z 0 1n
.model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)
.model dfw D(Is=1e-6 N=1.05 Rs=10m)
.end
";

/// The closed-loop buck's orbit. The reference ramps for 200 µs, so the
/// orbit is stabilized past that.
fn closed_loop_buck(engine: &Engine) -> (Netlist, crate::engine::PssOperatingPoint) {
    let netlist = Netlist::parse(CLOSED_LOOP_BUCK).expect("the closed loop parses");
    let point = converter_orbit(engine, &netlist, 300.0e-6);
    (netlist, point)
}

/// QSPICE's line-to-V(out) transfer of the closed-loop buck: a 50 mV sine on
/// Vin, both signs, 1 ns maximum step, Fourier integrators after 6 ms.
const CLOSED_LOOP_LINE: [(Value, Value); 2] = [(-9.713, 42.17), (-36.562, -167.93)];

#[test]
fn event_pac_meets_qspice_on_a_closed_loop_bucks_line_transfer() {
    let engine = Engine::new(SimulationConfig::default());
    let (netlist, point) = closed_loop_buck(&engine);
    let line = converter_pac(&engine, &netlist, &point, "Vin");
    assert_transfers("closed-loop buck line", line, CLOSED_LOOP_LINE, (0.03, 0.4));
}

/// QSPICE's loop gain of the closed-loop buck at Vprobe, `(Hz, dB, degrees)`:
/// Vprobe a sine of 20 mV (50 mV from 10 kHz up), both signs, 1 ns maximum
/// step, Fourier integrators over whole periods after 6 ms of settling, and
/// `T = −V(out)/V(outp)`. The same measurement at 5 mV gave −20.567 dB /
/// 136.96° at 10 kHz, −38.385 / 106.90 at 20 kHz and −55.660 / 103.23 at
/// 40 kHz: from 10 kHz up the reference's own noise floor is decibels wide.
const CLOSED_LOOP_GAIN: [(Value, Value, Value); 8] = [
    (200.0, 13.691, -90.79),
    (1.0e3, -0.158, -94.28),
    (1.25e3, -2.024, -95.45),
    (2.5e3, -7.375, -101.92),
    (4.0e3, -9.969, -112.75),
    (10.0e3, -21.759, 131.91),
    (20.0e3, -43.043, 105.87),
    (40.0e3, -61.835, 101.72),
];

/// The loop gain at `Vprobe` over two points an octave from 625 Hz, which
/// hold QSPICE's 1.25, 2.5, 10, 20 and 40 kHz.
fn loop_gain_config() -> crate::analysis::stb::StbConfig {
    let mut config = crate::analysis::stb::StbConfig::new()
        .with_sweep(625.0, 40.0e3, 2)
        .with_sweep_type(crate::analysis::stb::StbSweepType::Octave)
        .with_probe("Vprobe");
    config.carrier = crate::netlist::StbCarrier::Shooting;
    config
}

/// `result`'s loop gain at each reference frequency it swept, against
/// QSPICE's: within 0.2 dB and 0.6° up to 10 kHz, and above it within the
/// reference's own noise floor, which the 20 mV and 5 mV references put
/// decibels apart.
fn assert_loop_gains(result: &crate::engine::StbAnalysisResult) {
    let mut compared = 0;
    for &(frequency, gain, phase) in &CLOSED_LOOP_GAIN {
        let Some(index) = result
            .frequencies
            .iter()
            .position(|f| (f - frequency).abs() <= 1.0e-9 * frequency)
        else {
            continue;
        };
        let (decibels, degrees) = if frequency <= 10.0e3 {
            (0.2, 0.6)
        } else {
            (0.5, 2.0)
        };
        let got = result.loop_gains[index];
        let (got_gain, got_phase) = (20.0 * got.norm().log10(), got.arg().to_degrees());
        let off_gain = got_gain - gain;
        let off_phase = (got_phase - phase + 540.0).rem_euclid(360.0) - 180.0;
        eprintln!(
            "closed-loop buck loop gain {frequency} Hz: {got_gain:.3} dB {got_phase:.2}° against \
             QSPICE {gain:.3} dB {phase:.2}° ({off_gain:+.4} dB, {off_phase:+.3}°)"
        );
        assert!(
            off_gain.abs() <= decibels && off_phase.abs() <= degrees,
            "loop gain at {frequency} Hz: {off_gain:+.4} dB, {off_phase:+.3}° from QSPICE"
        );
        compared += 1;
    }
    assert_eq!(compared, 5, "the sweep holds five reference frequencies");
}

/// `.STB FROM=PSS` measures the closed-loop buck's loop gain through the
/// switch's moving edge, to QSPICE's, with its crossover and phase margin:
/// interpolated on QSPICE's 1 kHz and 1.25 kHz points, 981 Hz and 85.82°.
/// The margins are solved on the six-sample interpolant the Results sheets
/// read, so the octave sweep reads 980.16 Hz and 85.830°.
#[test]
fn event_stb_meets_qspice_on_a_closed_loop_bucks_loop_gain() {
    let engine = Engine::new(SimulationConfig::default());
    let (netlist, point) = closed_loop_buck(&engine);
    let stb = engine
        .run_stb_from_pss_with_abort(&netlist, loop_gain_config(), &point, &NoAbort)
        .expect("STB runs on the converter's orbit");
    assert_loop_gains(&stb);
    let phase_margin = stb
        .result
        .margins
        .phase_margin
        .expect("the loop crosses unity");
    let (crossover, margin) = (phase_margin.frequency, phase_margin.value);
    eprintln!("closed-loop buck crossover {crossover:.2} Hz, phase margin {margin:.3}°");
    assert!(
        (crossover / 981.0 - 1.0).abs() <= 0.005,
        "crossover {crossover} Hz"
    );
    assert!((margin - 85.82).abs() <= 0.1, "phase margin {margin}°");

    // `.PSTB` is the same measurement under Spectre's name.
    let card = crate::netlist::PstbCard {
        sweep: crate::netlist::PeriodicSweep {
            variation: crate::netlist::FreqVariation::Oct,
            points: 2,
            start_freq: 625.0,
            stop_freq: 40.0e3,
        },
        probe: "VPROBE".to_owned(),
        pair: None,
        compute_nyquist: true,
        loop_gain: crate::netlist::StbLoopGain::ReturnRatio,
    };
    let pstb = engine
        .run_pstb_card_from_pss_with_abort(&netlist, &card, &point, &NoAbort)
        .expect(".PSTB runs on the converter's orbit");
    assert_eq!(pstb.frequencies, stb.frequencies);
    assert_eq!(pstb.loop_gains, stb.loop_gains);
    assert_eq!(
        pstb.result.margins.phase_margin,
        stb.result.margins.phase_margin
    );
}

/// A synchronous buck: S2 closes as S1 opens, both on one control, so one
/// instant moves with Vc, not two. Counting it once for each switch gave
/// twice the transfer, 27.572 dB at 1 kHz. A driver that hands S2 an inverted
/// copy of the control, on a node of its own, moves the same one instant.
#[test]
fn event_pac_counts_one_edge_of_a_synchronous_buck_once() {
    let engine = Engine::new(SimulationConfig::default());
    for (label, low_side) in [
        ("synchronous buck control", "S2 sw 0 ramp vc swm"),
        (
            "synchronous buck control, inverted driver",
            "Einv gl 0 ramp vc 5\nS2 sw 0 gl 0 swm",
        ),
    ] {
        let deck = synchronous_buck().replace("S2 sw 0 ramp vc swm", low_side);
        let netlist = Netlist::parse(&deck).expect("the buck parses");
        let point = converter_orbit(&engine, &netlist, 100.0e-6);
        let control = converter_pac(&engine, &netlist, &point, "Vc");
        assert_transfers(label, control, SYNCHRONOUS_BUCK_CONTROL, (0.05, 0.25));
    }
}

/// The loop gain around the same edge. QSPICE, measured as
/// [`CLOSED_LOOP_GAIN`], gives -0.482 dB / -94.20° at 1 kHz and -21.997 dB /
/// 131.81° at 10 kHz; one move for each switch gave 5.589 dB at 1 kHz.
#[test]
fn event_stb_counts_one_edge_of_a_synchronous_buck_once() {
    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse(&closed_loop_synchronous_buck()).expect("the closed loop parses");
    let point = converter_orbit(&engine, &netlist, 300.0e-6);
    let mut config = crate::analysis::stb::StbConfig::new()
        .with_sweep(1.0e3, 10.0e3, 1)
        .with_sweep_type(crate::analysis::stb::StbSweepType::Decade)
        .with_probe("Vprobe");
    config.carrier = crate::netlist::StbCarrier::Shooting;
    let stb = engine
        .run_stb_from_pss_with_abort(&netlist, config, &point, &NoAbort)
        .expect("STB runs on the converter's orbit");
    assert_eq!(stb.frequencies.len(), 2);
    let qspice = [(-0.482, -94.20), (-21.997, 131.81)];
    for ((frequency, got), (gain, phase)) in stb.frequencies.iter().zip(&stb.loop_gains).zip(qspice)
    {
        let off_gain = 20.0 * got.norm().log10() - gain;
        let off_phase = (got.arg().to_degrees() - phase + 540.0).rem_euclid(360.0) - 180.0;
        eprintln!(
            "synchronous loop gain {frequency} Hz: {off_gain:+.4} dB, {off_phase:+.3}° from QSPICE"
        );
        assert!(
            off_gain.abs() <= 0.1 && off_phase.abs() <= 0.4,
            "loop gain at {frequency} Hz: {off_gain:+.4} dB, {off_phase:+.3}° from QSPICE"
        );
    }
}

/// The recurrence carries an edge two switches share through every step it
/// moves: around the closed loop, whose switching instant follows the error
/// amplifier's output, it meets the map's central differences, with Gear's
/// second-order formula too, which holds the ratio of each step to the one
/// before it. The differences' own error falls with their step until roundoff
/// takes over: Gear's misses are 4.56e-6, 1.01e-7, 1.39e-8 and 8.37e-8 at
/// 3e-4, 1e-4, 3e-5 and 1e-5.
#[test]
fn the_recurrence_carries_an_edge_two_switches_share() {
    let config = PssConfig::new(100.0e3).with_tstab(300.0e-6);
    for method in ["trap", "gear"] {
        let deck = closed_loop_synchronous_buck()
            .replace(".end\n", &format!(".options method={method}\n.end\n"));
        let monodromies = monodromies(&deck, &config, Some(3.0e-5));
        let central = monodromies.central.as_ref().expect("central differences");
        let (worst, (row, col)) = worst_relative(&monodromies.exact, central);
        eprintln!(
            "closed-loop synchronous buck, {method}: worst |recurrence - central| = {worst:.2e} \
             of the largest entry at ({}, {})",
            monodromies.names[row], monodromies.names[col]
        );
        assert!(worst <= 2.0e-7, "{method}: worst relative miss {worst:e}");
    }
}

/// V(out) from `input` at 1 kHz and 40 kHz, as [`converter_pac`] reads it,
/// by a `.PXF` card.
fn transfer_card(input: &str) -> crate::netlist::PxfCard {
    crate::netlist::PxfCard {
        sweep: crate::netlist::PeriodicSweep {
            variation: crate::netlist::FreqVariation::Lin,
            points: 2,
            start_freq: 1.0e3,
            stop_freq: 40.0e3,
        },
        input_source: input.to_owned(),
        input_sideband: 0,
        output_node: "out".to_owned(),
        output_ref: None,
        output_sideband: 0,
        max_sideband: 0,
        reltol: 1.0e-3,
        abstol: 1.0e-12,
        source: crate::netlist::PeriodicSourceSelector::Preceding,
    }
}

/// PXF reads its transfer from the PAC solve, so it inherits the moving edge:
/// the buck's control-to-output transfer as a `.PXF` card is QSPICE's.
#[test]
fn event_pxf_carries_a_buck_converters_moving_edge() {
    let netlist = Netlist::parse(&buck(2.0)).expect("the buck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = converter_orbit(&engine, &netlist, 100.0e-6);
    let pxf = engine
        .run_pxf_card_from_pss_with_abort(&netlist, &transfer_card("Vc"), &point, &NoAbort)
        .expect("PXF runs on the converter's orbit");
    assert_eq!(pxf.points.len(), 2);
    let transfers = [pxf.points[0].transfer, pxf.points[1].transfer];
    assert_transfers(
        "buck CCM control by PXF",
        transfers,
        BUCK_CCM_CONTROL,
        (0.05, 0.25),
    );
}

/// A PWM switch charging an RC: S1 (Ron 1 kΩ) closes while `vc` exceeds a
/// 1 MHz sawtooth that rises over 999 ns and falls over 1 ns, and 1 kΩ ∥ 1 nF
/// loads it. A small signal on `vc` moves both of the switch's changes: the
/// turn-off by `δτ = 999 ns` per volt, the turn-on during the fall by
/// `−1 ns` per volt. Each state is linear, so the orbit and its periodic
/// response are closed forms: between changes `δv' = −a·δv`, `a = (1/R_s +
/// 1/RL)/C`, and a change at `τ` moving by `δτ` kicks `δv` by
/// `(v'_before − v'_after)(τ)·δτ`. The switch's current `I(vm)` jumps at
/// each change by `J = (1 − v)(1/R_after − 1/R_before)`, which adds
/// `−(1/T)·J·e^{−jωτ}·δτ` to its sideband.
#[test]
fn event_pac_moves_a_pwm_switchs_changes_with_its_control() {
    use crate::analysis::{PacConfig, PacSweepType};
    let deck = "pwm switched rc
vin in 0 dc 1
vramp ramp 0 pulse(0 1 0 999n 1n 0 1u)
vc vc 0 dc 0.4
s1 in a vc ramp swm
vm a out 0
c1 out 0 1n
rl out 0 1k
.model swm sw vt=0 vh=1m ron=1k roff=1e9
.end
";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e6).with_tstab(20.0e-6),
            &NoAbort,
        )
        .expect("the orbit certifies");
    assert!(point.is_event_orbit());
    let config = PacConfig::new()
        .with_sweep(1.0e4, 4.0e5, 2)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-1, 1)
        .with_input_source("vc")
        .with_output_node("out");
    let pac = engine
        .run_pac_from_pss_with_abort(&netlist, config, &point, &NoAbort)
        .expect("PAC moves the switch's changes with its control");
    let result = &pac.result;
    let out = result.node_index("out").expect("v(out)");
    let vm = result
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("vm"))
        .expect("I(vm)");
    // The orbit: the switch closes where the fall crosses vc − vh and opens
    // where the rise crosses vc + vh.
    let (period, rise, fall) = (1.0e-6, 999.0e-9, 1.0e-9);
    let (vc, vh, ron, roff, rl, c) = (0.4, 1.0e-3, 1.0e3, 1.0e9, 1.0e3, 1.0e-9);
    let opens = (vc + vh) * rise;
    let closes = rise + (1.0 - (vc - vh)) * fall;
    let (on, off) = (opens + period - closes, closes - opens);
    let state = |r: Value| ((1.0 / r + 1.0 / rl) / c, (1.0 / r) / (1.0 / r + 1.0 / rl));
    let ((a_on, settle_on), (a_off, settle_off)) = (state(ron), state(roff));
    let (decay_on, decay_off) = ((-a_on * on).exp(), (-a_off * off).exp());
    // v where the switch closes, and where it opens.
    let at_close = (settle_off + (settle_on - settle_on * decay_on - settle_off) * decay_off)
        / (1.0 - decay_on * decay_off);
    let at_open = settle_on + (at_close - settle_on) * decay_on;
    let slope = |a: Value, settle: Value, v: Value| a * (settle - v);
    // The kicks per unit input at each change, and the current's jumps.
    let kick_open = (slope(a_on, settle_on, at_open) - slope(a_off, settle_off, at_open)) * rise;
    let kick_close =
        (slope(a_off, settle_off, at_close) - slope(a_on, settle_on, at_close)) * -fall;
    let jump_open = (1.0 - at_open) * (1.0 / roff - 1.0 / ron);
    let jump_close = (1.0 - at_close) * (1.0 / ron - 1.0 / roff);
    let omega_0 = std::f64::consts::TAU / period;
    for (index, &frequency) in result.frequencies.iter().enumerate() {
        let omega = std::f64::consts::TAU * frequency;
        let u = |t: Value| Complex64::from_polar(1.0, omega * t);
        // The period from the closing: closed until `opened`, then open.
        let opened = closes + on;
        let x0 = (kick_open * u(opened) * decay_off + kick_close * u(closes + period))
            / (u(period) - decay_on * decay_off);
        let after_open = x0 * decay_on + kick_open * u(opened);
        for m in [-1, 0, 1] {
            let w = omega + f64::from(m) * omega_0;
            let rotation = |t: Value| Complex64::from_polar(1.0, -w * t);
            let span = |a: Value, length: Value| {
                (1.0 - (-(Complex64::new(a, w)) * length).exp()) / Complex64::new(a, w)
            };
            let closed = x0 * rotation(closes) * span(a_on, on);
            let open = after_open * rotation(opened) * span(a_off, off);
            let voltage = (closed + open) / period;
            let current =
                (-closed / ron - open / roff - jump_open * rotation(opened) * u(opened) * rise
                    + jump_close * rotation(closes) * u(closes) * fall)
                    / period;
            let data = result.get_sideband_data(index, m).expect("the sideband");
            for (label, got, expected) in [
                ("V(out)", data.node_voltages[out], voltage),
                ("I(vm)", data.branch_currents[vm], current),
            ] {
                let miss = (got - expected).norm() / expected.norm();
                eprintln!(
                    "{label} {frequency:e} Hz sb {m:+}: {got:.6e} against {expected:.6e} ({miss:.2e})"
                );
                assert!(
                    miss < 1.0e-3,
                    "{label} {frequency:e} Hz sb {m:+}: {got} against {expected}"
                );
            }
        }
    }
}

/// The sources' rate is the slope of the right-hand side the transient
/// assembles: the same rows, signs and current multiplier. A source with no
/// finite slope gives none, as a bit pattern whose edges outlast its bits.
#[test]
fn the_sources_rate_is_the_slope_of_their_right_hand_side() {
    use super::variational::source_rate;
    use crate::circuit::SourceTimeSide;
    let deck = "sources on their slopes
v1 a 0 sin(1 2 1meg)
v2 b a pulse(0 5 0 0.2u 0.3u 0.1u 1u)
i1 0 b sin(0 1m 2meg) m=3
i2 b c pwl(0 0 1u 2m) r=0
r1 b 0 1k
r2 c 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let mut circuit = Engine::new(SimulationConfig::default())
        .build_circuit(&netlist)
        .expect("the circuit builds");
    let (nodes, n) = (circuit.num_nodes(), circuit.matrix_size());
    for time in [5.13e-6, 5.37e-6, 5.95e-6] {
        let values = |time: Value| {
            let mut rhs = vec![0.0; n];
            circuit.voltage_sources.update_transient_rhs_on_side(
                &mut rhs,
                time,
                |ordinal| nodes + ordinal,
                SourceTimeSide::LeftLimit,
            );
            circuit.current_sources.stamp_transient_rhs_on_side(
                &mut rhs,
                time,
                SourceTimeSide::LeftLimit,
            );
            rhs
        };
        let rate = source_rate(&circuit, time, n).expect("every source has a slope");
        let spacing = 1.0e-10;
        let (after, before) = (values(time + spacing), values(time - spacing));
        for (row, &rate) in rate.iter().enumerate() {
            let expected = (after[row] - before[row]) / (2.0 * spacing);
            assert!(
                (rate - expected).abs() <= 1.0e-5 * expected.abs() + 1.0e-3,
                "row {row} at {time:e} s: {rate:e} against {expected:e}"
            );
        }
        // Three of I1's sine enter node b, and I2's ramp leaves it.
        let omega = std::f64::consts::TAU * 2.0e6;
        let expected = 3.0e-3 * omega * (omega * time).cos() - 2.0e3;
        let b = circuit.get_node_by_name("b").expect("node b") - 1;
        assert!((rate[b] / expected - 1.0).abs() <= 1.0e-9, "{}", rate[b]);
    }
    circuit.voltage_sources.source_specs[0] = Some(crate::netlist::SourceSpec::Pat {
        vhi: 1.0,
        vlo: 0.0,
        delay: 0.0,
        rise: 4.0e-6,
        fall: 4.0e-6,
        sample: 1.0e-6,
        data: "B10".into(),
        repeat_count: -1,
    });
    assert!(source_rate(&circuit, 0.5e-6, n).is_none());
}

/// A switch that changes a few units in the last place after a mesh point
/// moves with its control by the ramp's own slope. A difference over the step
/// into it read the slope of a boost's ramp 2.6% high after 27 fs, which took
/// 0.22 dB off its whole control-to-output transfer.
#[test]
fn a_switch_change_just_after_a_mesh_point_moves_by_the_ramps_slope() {
    let deck = "pwm switched rc, 6 ms in
vin in 0 dc 1
vramp ramp 0 pulse(0 1 0 49.95u 50n 0 50u)
vc vc 0 dc 0.4
s1 in out vc ramp swm
c1 out 0 50n
rl out 0 1k
.model swm sw vt=0 vh=1m ron=1k roff=1e9
.end
";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(2.0e4).with_tstab(6.0e-3);
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (start, mesh) = (&prepared.image, &prepared.mesh);
    let z = prepared.basis.read(start).expect("the boundary's state");
    let circuit = &start.circuit;
    let source = circuit
        .voltage_sources
        .names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("vc"))
        .expect("the control's source");
    let mut excitation = vec![0.0; circuit.matrix_size()];
    excitation[circuit.num_nodes() + circuit.voltage_sources.branch_indices[source] - 1] = 1.0;
    let out = circuit.get_node_by_name("out").expect("node out") - 1;
    let read = |mesh: &[Value]| {
        let reading = super::pac::Reading {
            omega: std::f64::consts::TAU * 1.0e3,
            first: 0,
            count: 1,
            entries: Some((out, None)),
        };
        orbit
            .forced_period(AnalysisKind::Pac, start, &z, mesh, None)
            .expect("the recurrence runs")
            .expect("the recurrence is exact here")
            .read(
                &excitation,
                &[reading],
                std::f64::consts::TAU * 2.0e4,
                &NoAbort,
            )
            .expect("the response is read")[0][0][0]
    };
    let expected = read(mesh);
    let changes = orbit.traverse(start, &z, mesh).expect("one period").events;
    assert_eq!(changes.len(), 2, "S1 opens and closes once a period");
    // At 4e-17 s the capacitor's own rate, its charge's difference over the
    // step, is roundoff in its fourth digit: one unit in the last place
    // of v(out) is 1.4 V/s of some 1e4. The old slope is 6.6 times off there.
    for (ahead, within) in [(1.0e-12, 1.0e-6), (3.0e-14, 1.0e-6), (4.0e-17, 2.0e-4)] {
        let mut crowded = mesh.clone();
        crowded.extend(changes.iter().map(|change| change.before - ahead));
        crowded.sort_unstable_by(Value::total_cmp);
        let linearized = orbit
            .linearize(start, &z, &crowded)
            .expect("the recurrence runs")
            .expect("the recurrence is exact here");
        let into: Vec<Value> = (1..linearized.recurrence.len())
            .filter(|&step| linearized.recurrence.change(step).is_some())
            .map(|step| linearized.times[step] - linearized.times[step - 1])
            .collect();
        let got = read(&crowded);
        let miss = (got - expected).norm() / expected.norm();
        assert_eq!(into.len(), 2);
        assert!(into.iter().all(|&step| step <= 2.5 * ahead), "{into:?}");
        assert!(miss <= within, "{got} against {expected}");
    }
}

/// The transposed recurrence is the forward one's transpose, the switch
/// changes' rank-one terms included: over the sampler's period, whose two
/// changes move with v(c), random starts, forcings at every step's end and
/// functionals meet `ȳ·δx_N = x̄_0·δx_0 + Σ_k f̄_k·f_k` to roundoff.
#[test]
fn the_transposed_recurrence_is_the_forward_ones_transpose() {
    use super::variational::Work;
    let deck = "sampler
vin in 0 sin(0 1 1meg)
r1 in c 1k
c1 c 0 300p
vb b 0 dc 1
s1 b x c 0 swm
r2 x 0 2k
c2 x 0 300p
.model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let z = prepared.basis.read(&prepared.image).expect("coordinates");
    let linearized = orbit
        .linearize(&prepared.image, &z, &prepared.mesh)
        .expect("the recurrence runs")
        .expect("the recurrence is exact here");
    let recurrence = &linearized.recurrence;
    let (n, steps) = (recurrence.dimension(), recurrence.len());
    let changes = (0..steps)
        .filter(|&index| recurrence.change(index).is_some())
        .count();
    assert_eq!(changes, 2, "the sampler's switch closes and opens");
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut draw = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as Value / (1u64 << 53) as Value * 2.0 - 1.0
    };
    let count = 2;
    let start: Vec<Value> = (0..n * count).map(|_| draw()).collect();
    let forcings: Vec<Vec<Value>> = (0..steps)
        .map(|_| (0..n * count).map(|_| draw()).collect())
        .collect();
    let functional: Vec<Value> = (0..n * count).map(|_| draw()).collect();
    let mut work = Work::default();
    let mut variations = recurrence.start(start.clone(), count);
    let mut moved = 0.0_f64;
    for (index, forcing) in forcings.iter().enumerate() {
        recurrence
            .advance(index, &mut variations, Some(forcing), &mut work)
            .expect("a forward step");
        moved = variations
            .delays()
            .iter()
            .fold(moved, |m, d| m.max(d.abs()));
    }
    assert!(moved > 0.0, "the changes move with the start");
    let mut adjoints = recurrence.end_adjoints(&functional, count);
    let mut gradients = vec![Vec::new(); steps];
    for index in (0..steps).rev() {
        recurrence
            .retreat(index, &mut adjoints, &mut gradients[index], &mut work)
            .expect("a transposed step");
    }
    let gradient = recurrence.start_gradient(&adjoints);
    for j in 0..count {
        let range = j * n..(j + 1) * n;
        let dot = |a: &[Value], b: &[Value]| -> (Value, Value) {
            a.iter().zip(b).fold((0.0, 0.0), |(sum, size), (a, b)| {
                (sum + a * b, size + (a * b).abs())
            })
        };
        let (forward, forward_size) = dot(&functional[range.clone()], &variations.x[range.clone()]);
        let (mut backward, mut size) = dot(&gradient[range.clone()], &start[range.clone()]);
        for (gradient, forcing) in gradients.iter().zip(&forcings) {
            let (term, term_size) = dot(&gradient[range.clone()], &forcing[range.clone()]);
            backward += term;
            size += term_size;
        }
        let miss = (forward - backward).abs() / size.max(forward_size);
        eprintln!("ȳ·δx_N = {forward:.12e}, x̄_0·δx_0 + Σ f̄·f = {backward:.12e} ({miss:.2e})");
        assert!(miss <= 1.0e-10, "{forward:e} against {backward:e}");
    }
}

/// PAC carries the retained monodromy where its mesh is the one the PSS
/// certified: the sampler's recurrence on that mesh meets the retained `Φ`
/// to roundoff, and with every step halved it is its own.
#[test]
fn event_pac_carries_the_retained_monodromy_on_the_certified_mesh() {
    let deck = "sampler
vin in 0 sin(0 1 1meg)
r1 in c 1k
c1 c 0 300p
vb b 0 dc 1
s1 b x c 0 swm
r2 x 0 2k
c2 x 0 300p
.model swm sw vt=0.2 vh=0.05 ron=1k roff=1e9
.end
";
    let config = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit certifies");
    let retained = &event.analysis.monodromy;
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let super::certify::RebuiltPeriod { start, mesh, .. } = super::pac::reproduce_boundary(
        &orbit,
        &prepared.image,
        &event.state,
        &event.analysis.mesh,
        crate::identity::AnalysisKind::Pac,
    )
    .expect("PAC reproduces the orbit");
    let finer = super::mesh::halved(&mesh, &[], start.time);
    for (label, mesh, same) in [("certified", mesh, true), ("finer", finer, false)] {
        let linearized = orbit
            .linearize(&start, &event.state, &mesh)
            .expect("the recurrence runs")
            .expect("the recurrence is exact here");
        let phi = linearized.recurrence.monodromy().expect("Φ");
        let (worst, at) = worst_relative(&phi, retained);
        eprintln!("{label} mesh: |Φ − Φ_retained| = {worst:e} of the largest entry at {at:?}");
        let miss = orbit
            .retained_miss(&linearized.recurrence, &event.state, retained)
            .expect("the probe runs")
            .expect("the retained map is this recurrence's size");
        eprintln!("{label} mesh: the probe misses by {miss:e}");
        assert_eq!(miss <= super::forced::SAME_MAP, same, "{label} mesh");
        if same {
            assert!(worst <= 1.0e-12, "{worst:e} at {at:?}");
        }
    }
}

#[test]
fn a_refusal_gives_times_and_frequencies_as_a_person_reads_them() {
    assert_eq!(super::instant(5.999_996e-3), "5.999996 ms");
    assert_eq!(super::instant(6.005_928e-3), "6.005928 ms");
    assert_eq!(super::instant(1.0e-11), "10 ps");
    assert_eq!(super::instant(2.5e-6), "2.5 us");
    assert_eq!(super::instant(1.0), "1 s");
    assert_eq!(super::spice_number(25.0e3), "25k");
    assert_eq!(super::spice_number(1.5e6), "1.5meg");
    assert_eq!(super::spice_number(333.333_333_3), "333.3333");
}

/// A PWM buck whose comparator sees Vc through a 10 kΩ, 100 pF low pass: the
/// resistor's thermal noise reaches the switch's control and moves its
/// turn-off.
fn noisy_control_buck() -> String {
    pwm_converter(
        12.0,
        0.45,
        "Rn vc vn 10k\nCn vn 0 100p\nS1 in sw vn ramp swm\nD1 0 sw dfw\nL1 sw x 22u\n\
         RL x out 20m\nC1 out y 22u\nRC y 0 20m\nRload out 0 2",
    )
}

/// `deck`'s orbit at `frequency`, stabilized for `tstab`, linearized on
/// PNOISE's first mesh with every device noise source read along it: by the
/// period map's recurrence and by the theta steps.
struct NoisyPeriod {
    timed: super::forced::ForcedPeriod,
    held: super::pac::LinearPeriod,
    names: Vec<String>,
    fundamental: Value,
    /// Each named input's unit excitation.
    inputs: Vec<Vec<Value>>,
}

fn noisy_period(deck: &str, frequency: Value, tstab: Value, inputs: &[&str]) -> NoisyPeriod {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(frequency).with_tstab(tstab);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit certifies");
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let super::certify::RebuiltPeriod { start, mesh, .. } = super::pac::reproduce_boundary(
        &orbit,
        &prepared.image,
        &event.state,
        &event.analysis.mesh,
        crate::identity::AnalysisKind::PNoise,
    )
    .expect("PNOISE reproduces the orbit");
    let defaults = SimulationConfig::default();
    let catalog = super::pnoise::NoiseCatalog::new(defaults.mos_noise_model, defaults.temperature);
    let timed = orbit
        .forced_period_with_noise(
            AnalysisKind::PNoise,
            &start,
            &event.state,
            &mesh,
            Some(&event.analysis),
            Some(&catalog),
        )
        .expect("the recurrence runs")
        .expect("the recurrence is exact here");
    let circuit = &start.circuit;
    let structure = engine.build_matrix(circuit).expect("the circuit's matrix");
    let quiet = vec![0.0; circuit.matrix_size()];
    let held = orbit
        .linear_period(
            &start,
            &event.state,
            &mesh,
            &structure,
            &quiet,
            Some(&catalog),
        )
        .expect("the theta steps form");
    let inputs = inputs
        .iter()
        .map(|name| super::pac::input_excitation(circuit, name, "PAC").expect("the input"))
        .collect();
    let mut names = circuit.node_names_sorted();
    names.extend(circuit.branch_names_sorted());
    NoisyPeriod {
        timed,
        held,
        names,
        fundamental: std::f64::consts::TAU * frequency,
        inputs,
    }
}

impl NoisyPeriod {
    fn unknown(&self, name: &str) -> usize {
        self.names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} is an unknown of {:?}", self.names))
    }

    /// Each device noise source as a unit excitation: one ampere into its
    /// first node and out of its second.
    fn sources(&self) -> Vec<Vec<Value>> {
        let n = self.timed.dimension();
        let mut pairs: Vec<(usize, usize)> = self
            .timed
            .point_noise(1)
            .iter()
            .map(|source| (source.pos, source.neg))
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        pairs
            .into_iter()
            .filter(|(pos, neg)| pos != neg)
            .map(|(pos, neg)| {
                let mut excitation = vec![0.0; n];
                if let Some(row) = pos.checked_sub(1) {
                    excitation[row] += 1.0;
                }
                if let Some(row) = neg.checked_sub(1) {
                    excitation[row] -= 1.0;
                }
                excitation
            })
            .collect()
    }

    /// PAC's sideband `m` of `output` in the response to `excitation` at
    /// `omega`, by its read and by the read's transpose.
    fn read_both(
        &self,
        excitation: &[Value],
        omega: Value,
        m: i32,
        output: (usize, Option<usize>),
    ) -> (Complex64, Complex64) {
        let reading = super::pac::Reading {
            omega,
            first: m,
            count: 1,
            entries: Some(output),
        };
        let forward = self
            .timed
            .read(excitation, &[reading], self.fundamental, &NoAbort)
            .expect("PAC reads the period")[0][0][0];
        let functional = self
            .timed
            .sideband(omega + Value::from(m) * self.fundamental, output);
        let phases = self.timed.phases();
        let mut backward = Complex64::new(0.0, 0.0);
        self.timed
            .transpose(
                &[omega],
                &[functional],
                |omega| panic!("{omega} is a multiplier's frequency"),
                |step, gradient, _| {
                    let u = Complex64::from_polar(1.0, omega * phases[step + 1]);
                    for (&entry, &value) in excitation.iter().zip(gradient) {
                        backward += value * entry * u;
                    }
                },
            )
            .expect("the transpose runs");
        (forward, backward)
    }
}

/// PNOISE's adjoint is the exact transpose of PAC's read, its quadrature and
/// its edge term included: on the buck's period, whose turn-off moves with
/// Vc, a random excitation plus Vc's, read at sidebands −2..2 of V(out) and
/// of the switch node over V(out), which jumps at each change, gives the
/// same sideband forward and through the transposed periodic response. So
/// does the peak current-mode buck's, whose comparator and flip-flop the
/// period carries as code model sources, with VCTL's excitation and the
/// flip-flop's output over V(out).
#[test]
fn the_pnoise_adjoint_is_the_exact_transpose_of_pacs_read() {
    let cases = [
        (buck(2.0), 100.0e-6, "Vc", "sw"),
        (PEAK_CURRENT_MODE_BUCK.to_owned(), 200.0e-6, "VCTL", "q"),
    ];
    let mut worst: Value = 0.0;
    for (deck, tstab, input, jumping) in cases {
        let case = noisy_period(&deck, 100.0e3, tstab, &[input]);
        worst = worst.max(transpose_miss(&case, jumping));
    }
    assert!(
        worst <= 1.0e-12,
        "the transpose misses the read by {worst:e}"
    );
}

/// The largest miss, against the response's own size, between PAC's read
/// and its transpose of a random excitation plus the case's input, at
/// sidebands −2..2 of V(out) and of the node `jumping` over V(out).
fn transpose_miss(case: &NoisyPeriod, jumping: &str) -> Value {
    let n = case.timed.dimension();
    let mut seed: u64 = 0x5851_f42d_4c95_7f2d;
    let mut draw = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as Value / (1u64 << 53) as Value * 2.0 - 1.0
    };
    let excitation: Vec<Value> = case.inputs[0].iter().map(|value| value + draw()).collect();
    assert_eq!(excitation.len(), n);
    let (out, sw) = (case.unknown("out"), case.unknown(jumping));
    let mut worst: Value = 0.0;
    for frequency in [1.0e3, 40.0e3] {
        let omega = std::f64::consts::TAU * frequency;
        for output in [(out, None), (sw, Some(out))] {
            let pairs: Vec<(Complex64, Complex64)> = (-2..=2)
                .map(|m| case.read_both(&excitation, omega, m, output))
                .collect();
            // Against the response's own size: a far sideband is a small
            // difference of the near ones' terms.
            let scale = pairs
                .iter()
                .fold(0.0, |m: Value, (forward, _)| m.max(forward.norm()));
            for (m, (forward, backward)) in (-2..=2).zip(pairs) {
                let miss = (forward - backward).norm() / scale;
                eprintln!(
                    "{frequency:e} Hz sb {m:+} {output:?}: read {forward:.15e}, transpose \
                     {backward:.15e} ({miss:.2e})"
                );
                worst = worst.max(miss);
            }
        }
    }
    worst
}

/// Every device noise source's transfer to V(out), as PNOISE forms it, is
/// PAC's from that source, on the buck, boost and discontinuous boost (with
/// Vc, which moves their turn-off), the closed-loop buck (whose divider and
/// amplifier noise moves its switch through the loop), the buck whose
/// comparator control carries a resistor's noise, and the peak current-mode
/// buck, whose noise moves its switch through a comparator and a flip-flop.
#[test]
fn every_noise_sources_transfer_through_a_converter_is_pacs() {
    let cases = [
        ("buck CCM", buck(2.0), 100.0e-6, &["Vc"][..]),
        ("boost CCM", boost(12.0), 100.0e-6, &["Vc"][..]),
        ("boost DCM", boost(120.0), 100.0e-6, &["Vc"][..]),
        (
            "synchronous buck",
            synchronous_buck(),
            100.0e-6,
            &["Vc"][..],
        ),
        (
            "closed-loop buck",
            CLOSED_LOOP_BUCK.to_owned(),
            300.0e-6,
            &[][..],
        ),
        (
            "noisy-control buck",
            noisy_control_buck(),
            100.0e-6,
            &[][..],
        ),
        (
            "peak current-mode buck",
            PEAK_CURRENT_MODE_BUCK.to_owned(),
            200.0e-6,
            &["VCTL", "VIN"][..],
        ),
    ];
    for (label, deck, tstab, inputs) in cases {
        let case = noisy_period(&deck, 100.0e3, tstab, inputs);
        let out = case.unknown("out");
        let excitations: Vec<Vec<Value>> = case
            .sources()
            .into_iter()
            .chain(case.inputs.iter().cloned())
            .collect();
        let mut worst: Value = 0.0;
        for excitation in &excitations {
            let pairs: Vec<(Complex64, Complex64)> = [1.0e3, 40.0e3]
                .into_iter()
                .flat_map(|frequency| {
                    let omega = std::f64::consts::TAU * frequency;
                    (-1..=1).map(move |m| (omega, m))
                })
                .map(|(omega, m)| case.read_both(excitation, omega, m, (out, None)))
                .collect();
            // Against the source's own transfer: a far sideband is a small
            // difference of the near ones' terms.
            let scale = pairs
                .iter()
                .fold(0.0, |m: Value, (forward, _)| m.max(forward.norm()));
            for (forward, backward) in pairs {
                worst = worst.max((forward - backward).norm() / scale);
            }
        }
        eprintln!(
            "{label}: {} sources and inputs, PNOISE's transfers miss PAC's by at most {worst:.2e}",
            excitations.len()
        );
        assert!(worst <= 1.0e-6, "{label}: {worst:e}");
    }
}

/// Where no noise moves a switch's instant and every noise source drives
/// a node that holds a charge, PNOISE on the period map's recurrence keeps
/// the answer the theta steps gave, on the same mesh, within 0.01 dB: the
/// held-switch RC (no change) and the switched-capacitor twin (clocked
/// changes), averaged and sampled.
#[test]
fn pnoise_where_no_edge_moves_keeps_the_theta_steps_answer() {
    use super::pnoise::{NoisePeriod, NoiseProbe, Observation};
    let held_rc = "held switch rc\n\
         vdrv in 0 dc 0 sin(0 0.1 1meg)\n\
         vctl ctl 0 dc 1.8\n\
         s1 in out ctl 0 swc\n\
         c1 out 0 1n\n\
         .model swc sw vt=0.9 vh=0.1 ron=1k roff=1e12\n\
         .end\n";
    let cases = [
        (
            "held RC",
            held_rc.to_owned(),
            1.0e6,
            1.0e-6,
            [1.0e3, 1.0e5, 4.0e5],
            0.25e-6,
        ),
        (
            "switched capacitor",
            SC_PULSE.to_owned(),
            1.0e6,
            10.0e-6,
            [1.0e2, 1.0e5, 4.99e5],
            0.99e-6,
        ),
    ];
    for (label, deck, frequency, tstab, offsets, sample) in cases {
        let case = noisy_period(&deck, frequency, tstab, &[]);
        let out = case.unknown("out");
        let fundamental = case.fundamental;
        let (timed, held) = (
            NoisePeriod::Timed(Box::new(case.timed)),
            NoisePeriod::Held(Box::new(case.held), super::forced::HeldBecause::Unstated),
        );
        for observation in [Observation::Sideband(0), Observation::Sample(sample)] {
            let probes: Vec<NoiseProbe> = offsets
                .iter()
                .map(|&offset| NoiseProbe {
                    omega: std::f64::consts::TAU * offset,
                    observation: observation.clone(),
                    output: (out, None),
                })
                .collect();
            let noise = |period: &NoisePeriod| -> Vec<Value> {
                period
                    .noise(&probes, fundamental, None, &NoAbort)
                    .expect("PNOISE reads the period")
                    .iter()
                    .map(super::pnoise::OffsetNoise::total)
                    .collect()
            };
            for ((offset, a), b) in offsets.iter().zip(noise(&timed)).zip(noise(&held)) {
                let decibels = 10.0 * (a / b).log10();
                eprintln!(
                    "{label} {observation:?} at {offset:e} Hz: recurrence {a:.6e}, theta steps \
                     {b:.6e} ({decibels:+.5} dB)"
                );
                assert!(
                    decibels.abs() <= 0.01,
                    "{label} at {offset:e} Hz: {decibels:+} dB"
                );
            }
        }
    }
}

/// A buck's output noise at 1 kHz, far below its switching, is its
/// resistors' thermal noise through the averaged circuit. The switch and
/// the diode each hold the switch node through about 20 mΩ, so RL's 4kT·RL
/// reaches the output through the divider of the load (2 Ω beside C1 and
/// its 20 mΩ) against the source side (RL, the 20 mΩ, L1), and the load's
/// 4kT/R sees the two sides in parallel. RL runs from L1's end, which holds
/// no charge, to the output, which does; on the theta steps neither settles
/// on a mesh four bisections fine.
#[test]
fn a_bucks_output_noise_is_its_resistors_thermal_noise_through_the_averaged_circuit() {
    let netlist = Netlist::parse(&buck(2.0)).expect("the buck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = converter_orbit(&engine, &netlist, 100.0e-6);
    let frequency = 1.0e3;
    let request = crate::engine::PeriodicNoiseRequest {
        sampling: None,
        offsets: &[frequency],
        output_node: "out",
        output_ref: None,
        input_source: None,
        max_sideband: 7,
        sidebands: crate::engine::PeriodicNoiseSidebands::default(),
    };
    let result = engine
        .run_pnoise_from_pss_request_with_abort(&netlist, &request, &point, &NoAbort)
        .expect("PNOISE runs on the buck's orbit");
    let omega = std::f64::consts::TAU * frequency;
    let source = Complex64::new(0.02 + 0.02, omega * 22.0e-6);
    let capacitor = Complex64::new(0.02, -1.0 / (omega * 22.0e-6));
    let load = 2.0 * capacitor / (2.0 + capacitor);
    let expected = [
        (
            "RL",
            4.0 * BOLTZMANN_KELVIN * 0.02 * (load / (load + source)).norm_sqr(),
        ),
        (
            "RLOAD",
            4.0 * BOLTZMANN_KELVIN / 2.0 * (source * load / (source + load)).norm_sqr(),
        ),
    ];
    for (name, expected) in expected {
        let share = result
            .contributors
            .iter()
            .find(|(contributor, _)| contributor == name)
            .map(|(_, shares)| shares[0])
            .unwrap_or_else(|| panic!("{name} contributes"));
        eprintln!(
            "{name} at 1 kHz: {share:.6e} V²/Hz against the averaged circuit's {expected:.6e}"
        );
        assert!(
            (share / expected - 1.0).abs() <= 1.0e-2,
            "{name}: {share:e} against {expected:e}"
        );
    }
}

/// Noise at a comparator's control moves the switch's instant. The buck's
/// comparator sees Vc through 10 kΩ and 100 pF, so its control carries an
/// Ornstein-Uhlenbeck noise of variance kT/C and time constant 1 µs, and the
/// turn-off moves by `δτ = −δv/s`, `s` the slope of the control less the
/// ramp, −1 V per 9.99 µs. Edge-sampled at the switch node's fall, PNOISE's
/// timing noise is the control's noise sampled there over `s²`, and the
/// control's samples, once a period, are AR(1) with pole `e^{−T/τ}`: one-sided
/// `2T·(kT/C)·(1 − a²)/|1 − a·e^{−jωT}|²` on `[0, f₀/2]`.
#[test]
fn a_comparators_control_noise_is_the_switchs_timing_jitter() {
    use crate::analysis::pnoise::{PeriodicNoiseEdge, PeriodicNoiseEdgeDirection};
    use crate::engine::PeriodicNoiseSampling;
    let netlist = Netlist::parse(&noisy_control_buck()).expect("the buck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = converter_orbit(&engine, &netlist, 100.0e-6);
    let offsets = [1.0e3, 1.0e4, 4.0e4];
    let run = |output: &str, sampling: PeriodicNoiseSampling| {
        let request = crate::engine::PeriodicNoiseRequest {
            sampling: Some(&sampling),
            offsets: &offsets,
            output_node: output,
            output_ref: None,
            input_source: None,
            max_sideband: 7,
            sidebands: crate::engine::PeriodicNoiseSidebands::default(),
        };
        engine
            .run_pnoise_from_pss_request_with_abort(&netlist, &request, &point, &NoAbort)
            .expect("PNOISE runs on the converter's orbit")
    };
    let edge = PeriodicNoiseEdge {
        threshold_volts: 6.0,
        direction: PeriodicNoiseEdgeDirection::Falling,
        ..PeriodicNoiseEdge::default()
    };
    let timing = run("sw", PeriodicNoiseSampling::Edge { edge });
    let crossing = &timing.sampling.as_ref().expect("the crossing").output;
    eprintln!("the switch node falls through 6 V at {crossing:?}");
    let control = run(
        "vn",
        PeriodicNoiseSampling::Phase {
            phase_degrees: crossing.phase_degrees,
        },
    );
    let (period, tau, capacitance): (Value, Value, Value) = (10.0e-6, 1.0e-6, 100.0e-12);
    let slope = 1.0 / 9.99e-6;
    let pole = (-period / tau).exp();
    for (index, &frequency) in offsets.iter().enumerate() {
        let omega = std::f64::consts::TAU * frequency;
        let expected = 2.0 * period * BOLTZMANN_KELVIN / capacitance * (1.0 - pole * pole)
            / (Complex64::new(1.0, 0.0) - Complex64::from_polar(pole, -omega * period)).norm_sqr();
        let (jitter, voltage) = (timing.output_noise[index], control.output_noise[index]);
        let sigma_t = jitter.sqrt();
        let sigma_v = voltage.sqrt();
        eprintln!(
            "{frequency:e} Hz: control {voltage:.6e} V²/Hz against {expected:.6e}; σ_t \
             {sigma_t:.6e} s/√Hz against σ_v/|s| {:.6e}",
            sigma_v / slope
        );
        assert!(
            (voltage / expected - 1.0).abs() <= 1.0e-2,
            "control {voltage:e}"
        );
        assert!(
            (sigma_t * slope / sigma_v - 1.0).abs() <= 1.0e-2,
            "σ_t {sigma_t:e} against {:e}",
            sigma_v / slope
        );
    }
}

#[test]
fn event_shooting_requires_a_stationary_envelope_after_a_sine_burst() {
    let engine = Engine::default();
    let config = PssConfig::new(1.0e6).with_tstab(10.0e-6);
    let names = ["vin".to_owned(), "vph1".to_owned(), "vph2".to_owned()];
    for (profile, values, repeats) in [
        ("rspice", "1meg 0 100000 0 1.25", false),
        ("qspice", "1meg 0 100000 0 1.25", false),
        ("qspice", "1meg 0 -100000 0 1.25", false),
        ("rspice", "0 0 100000 90", false),
        ("ltspice", "1meg 0 100000 0 1.25", true),
        ("ltspice", "1meg 0 -100000 0 1.25", true),
        ("rspice", "1meg 0 0 0 1.25", true),
    ] {
        let deck = SC_PULSE
            .replace("1meg 0 0 -83", values)
            .replace(".end", &format!(".options rspice_dialect={profile}\n.end"));
        let netlist = Netlist::parse(&deck).unwrap();
        let preflight =
            engine.validate_pss_source_contract_with_abort(&netlist, &names, &config, &NoAbort);
        if repeats {
            preflight.unwrap();
        } else {
            for refusal in [
                preflight.unwrap_err(),
                engine
                    .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
                    .unwrap_err(),
            ] {
                let crate::SimulationError::UnsupportedCapability(error) = refusal else {
                    panic!("expected a source refusal, got {refusal}");
                };
                assert_eq!(error.capability, "analysis.pss.driven_source_waveform");
                assert!(
                    error
                        .instance
                        .as_deref()
                        .is_some_and(|name| name.eq_ignore_ascii_case("vin"))
                );
            }
        }
    }
}

/// A source that settles before the orbit can start is constant on it: a
/// soft-start supply ramping to 1 V over the first 5 µs drives the switched
/// RL's orbit once the stabilization runs a period past the ramp, at
/// TSTAB = 20 µs, and the app's preflight agrees. At TSTAB = 5 µs the orbit
/// may start at 4 µs, inside the ramp, and both refuse the supply by name.
#[test]
fn event_shooting_takes_a_source_that_settles_before_the_orbit_starts() {
    let deck = "soft-started switched rl
vdd in 0 pwl(0 0 5u 1)
vclk clk 0 pulse(0 1 0 1n 1n 499n 1u)
s1 in x clk 0 sw1
rf x 0 10
l1 x 0 10u
.model sw1 sw vt=0.5 vh=0 ron=10 roff=1e12
.end
";
    let netlist = Netlist::parse(deck).expect("the soft-started switched RL parses");
    let engine = Engine::new(SimulationConfig::default());
    let sources = ["vdd".to_owned(), "vclk".to_owned()];
    let settled = PssConfig::new(1.0e6).with_tstab(20.0e-6);
    engine
        .validate_pss_source_contract_with_abort(&netlist, &sources, &settled, &NoAbort)
        .expect("the preflight takes a supply that settled before the orbit");
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, settled, &NoAbort)
        .expect("event shooting solves the settled supply's orbit");
    assert!(point.is_event_orbit());

    let ramping = PssConfig::new(1.0e6).with_tstab(5.0e-6);
    let refusals = [
        engine
            .validate_pss_source_contract_with_abort(&netlist, &sources, &ramping, &NoAbort)
            .expect_err("the preflight refuses a supply still ramping"),
        engine
            .run_pss_operating_point_with_abort(&netlist, ramping, &NoAbort)
            .expect_err("event shooting refuses a supply still ramping"),
    ];
    for refusal in refusals {
        let crate::SimulationError::UnsupportedCapability(refusal) = refusal else {
            panic!("a capability refusal: {refusal}");
        };
        assert_eq!(refusal.capability, "analysis.pss.driven_source_waveform");
        assert!(
            refusal.detail.contains(
                "last changes at 5 us, inside the last period before the \
                     stabilization time (tstab) ends at 5 us. Raise tstab to at least 6 us, or \
                     make the source repeat every 1 us."
            ),
            "{}",
            refusal.detail
        );
        assert!(
            refusal
                .instance
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("vdd")),
            "{refusal:?}"
        );
    }

    // At TSTAB = 3 µs the ramp ends after the stabilization does.
    let short = PssConfig::new(1.0e6).with_tstab(3.0e-6);
    let refusal = engine
        .validate_pss_source_contract_with_abort(&netlist, &sources, &short, &NoAbort)
        .expect_err("the preflight refuses a supply that ramps past tstab");
    let crate::SimulationError::UnsupportedCapability(refusal) = refusal else {
        panic!("a capability refusal: {refusal}");
    };
    assert!(
        refusal.detail.contains(
            "last changes at 5 us, after the stabilization time (tstab) ends at 3 us. Raise \
             tstab to at least 6 us"
        ),
        "{}",
        refusal.detail
    );
}

/// The orbit's waveform is the engine's own: a deck that saves and prints
/// one node still has every node and branch of its orbit, each sampled at
/// every orbit time.
#[test]
fn event_shooting_keeps_the_whole_orbit_whatever_the_deck_prints() {
    let deck = "switched rl that prints one node
vdd in 0 dc 1
vclk clk 0 pulse(0 1 0 1n 1n 499n 1u)
s1 in x clk 0 sw1
rf x 0 10
l1 x 0 10u
.model sw1 sw vt=0.5 vh=0 ron=10 roff=1e12
.save v(x)
.print pss v(x)
.end
";
    let netlist = Netlist::parse(deck).expect("the printing switched RL parses");
    let pss = Engine::new(SimulationConfig::default())
        .run_pss(&netlist, PssConfig::new(1.0e6).with_tstab(20.0e-6))
        .expect("the orbit is solved whatever the deck prints");
    let result = &pss.result;
    assert!(!result.time.is_empty());
    assert!(
        !result.branch_waveforms.is_empty(),
        "{:?}",
        result.branch_names
    );
    for waveform in result.waveforms.iter().chain(&result.branch_waveforms) {
        assert_eq!(waveform.values.len(), result.time.len());
    }
}

/// A source whose delay is over before the orbit can start repeats on it: a
/// supply whose 1 MHz ripple starts at 3 µs drives the switched RL's orbit
/// at TSTAB = 20 µs. At TSTAB = 3 µs the orbit may start at 2 µs, before the
/// ripple does, and the supply is refused by name with the tstab to set.
#[test]
fn event_shooting_takes_a_source_whose_delay_ends_before_the_orbit_starts() {
    let deck = "delayed ripple on a switched rl
vdd in 0 sin(1 0.2 1meg 3u)
vclk clk 0 pulse(0 1 0 1n 1n 499n 1u)
s1 in x clk 0 sw1
rf x 0 10
l1 x 0 10u
.model sw1 sw vt=0.5 vh=0 ron=10 roff=1e12
.end
";
    let netlist = Netlist::parse(deck).expect("the delayed ripple parses");
    let engine = Engine::new(SimulationConfig::default());
    let sources = ["vdd".to_owned(), "vclk".to_owned()];
    let started = PssConfig::new(1.0e6).with_tstab(20.0e-6);
    engine
        .validate_pss_source_contract_with_abort(&netlist, &sources, &started, &NoAbort)
        .expect("the preflight takes a ripple that started before the orbit");
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, started, &NoAbort)
        .expect("event shooting solves the delayed ripple's orbit");
    assert!(point.is_event_orbit());
    let early = PssConfig::new(1.0e6).with_tstab(3.0e-6);
    let refusal = engine
        .validate_pss_source_contract_with_abort(&netlist, &sources, &early, &NoAbort)
        .expect_err("the preflight refuses a ripple that starts inside the orbit");
    let crate::SimulationError::UnsupportedCapability(refusal) = refusal else {
        panic!("a capability refusal: {refusal}");
    };
    assert_eq!(refusal.capability, "analysis.pss.driven_source_waveform");
    assert!(
        refusal
            .instance
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("vdd")),
        "{refusal:?}"
    );
    assert!(
        refusal.detail.contains(
            "repeats every 1 us only from 3 us on, inside the last period before the \
             stabilization time (tstab) ends at 3 us. Raise tstab to at least 4 us."
        ),
        "{}",
        refusal.detail
    );

    // A 300 kHz ripple never repeats every 1 us: the refusal names the
    // period it repeats with and the fundamental that takes it.
    let foreign = Netlist::parse(&deck.replace("sin(1 0.2 1meg 3u)", "sin(1 0.2 300k)"))
        .expect("the 300 kHz ripple parses");
    let refusal = engine
        .validate_pss_source_contract_with_abort(&foreign, &sources, &early, &NoAbort)
        .expect_err("the preflight refuses a ripple of another period");
    let crate::SimulationError::UnsupportedCapability(refusal) = refusal else {
        panic!("a capability refusal: {refusal}");
    };
    assert!(
        refusal.detail.contains(
            "repeats every 3.333333 us, and the PSS period of 1 us is not a whole number of \
             those. Set the fundamental frequency (fund) to 300k or to that divided by a whole \
             number, or make the source repeat every 1 us."
        ),
        "{}",
        refusal.detail
    );
}

/// A behavioural source that reads the time drives an orbit only when its
/// expression repeats with the period: a 1 MHz ripple written with `time`
/// does. A soft-start ramp written with `time` is refused by name, as
/// nothing tells when such an expression settles.
#[test]
fn event_shooting_takes_a_behavioural_source_only_when_it_repeats() {
    let deck = |supply: &str| {
        format!(
            "behavioural supply on a switched rl
b1 in 0 v={supply}
vclk clk 0 pulse(0 1 0 1n 1n 499n 1u)
s1 in x clk 0 sw1
rf x 0 10
l1 x 0 10u
.model sw1 sw vt=0.5 vh=0 ron=10 roff=1e12
.end
"
        )
    };
    let engine = Engine::new(SimulationConfig::default());
    let ripple = Netlist::parse(&deck("1+0.2*sin(2*pi*1meg*time)")).expect("the ripple parses");
    let point = engine
        .run_pss_operating_point_with_abort(
            &ripple,
            PssConfig::new(1.0e6).with_tstab(20.0e-6),
            &NoAbort,
        )
        .expect("event shooting takes a ripple that repeats with the period");
    assert!(point.is_event_orbit());
    let ramp = Netlist::parse(&deck("min(time/5u,1)")).expect("the ramp parses");
    let refusal = engine
        .run_pss_operating_point_with_abort(
            &ramp,
            PssConfig::new(1.0e6).with_tstab(20.0e-6),
            &NoAbort,
        )
        .expect_err("event shooting refuses a ramp written with the time");
    let crate::SimulationError::UnsupportedCapability(refusal) = refusal else {
        panic!("a capability refusal: {refusal}");
    };
    assert_eq!(refusal.capability, "analysis.pss.driven_source_waveform");
    assert!(
        refusal
            .instance
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("b1")),
        "{refusal:?}"
    );
}

/// A switch between two ports, which PSS solves by following the switch
/// through the period.
const SWITCHED_PORTS: &str = "switched ports
Vlo lo 0 PULSE(0 1 0 10n 10n 490n 1u)
S1 a b lo 0 swm
R1 p1 a 50
R2 b p2 50
Cb b 0 10p
PP1 p1 0 PORT=1 Z0=50 DC 0
PP2 p2 0 PORT=2 Z0=50 DC 0
.model swm SW(Ron=1 Roff=1Meg Vt=0.5 Vh=0.01)
.PSS FUND=1Meg
.PSP LIN 4 10k 100k PORTS=(2,1) MAXSIDEBAND=2
.PXF LIN 4 100k 400k OUT=V(p2) SOURCES=ALL MAXSIDEBAND=2 FROM=PSS
.end
";

/// PSP and a PXF from every source linearize only a steady state native
/// shooting solved: around one in which a switch changes state each is
/// refused in sentences that name the switch, say why, and say what runs.
#[test]
fn an_analysis_native_shooting_alone_feeds_says_why_and_what_runs() {
    use crate::netlist::AnalysisCommand;
    let netlist = Netlist::parse(SWITCHED_PORTS).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, PssConfig::new(1.0e6), &NoAbort)
        .expect("the switched ports' orbit certifies");
    assert!(point.is_event_orbit());
    let detail = |error: crate::SimulationError| {
        let crate::SimulationError::UnsupportedCapability(refusal) = error else {
            panic!("a capability refusal: {error}");
        };
        assert_eq!(refusal.capability, super::EVENT_CARRIER);
        assert_eq!(refusal.instance.as_deref(), Some("S1"), "{refusal:?}");
        refusal.detail
    };
    let psp = netlist
        .analyses
        .iter()
        .find_map(|command| match command {
            AnalysisCommand::Psp(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("the deck carries a .PSP");
    let psp = detail(
        engine
            .run_psp_card_from_pss_with_abort(&netlist, &psp, &point, &NoAbort)
            .expect_err("PSP is refused"),
    );
    assert_eq!(
        psp,
        "PSP cannot run around this steady state: switch S1 changes state inside the period, \
         and PSP can only linearize a steady state in which no switch changes state. PAC, PXF \
         from one input, PNOISE, STB and PSTB do run around it."
    );
    let every = netlist
        .analyses
        .iter()
        .find_map(|command| match command {
            AnalysisCommand::Hbxf(card) => Some(card.as_ref().clone()),
            _ => None,
        })
        .expect("the deck carries an every-source .PXF");
    let every = detail(
        engine
            .run_hbxf_card_from_pss_with_abort(&netlist, &every, &point, &NoAbort)
            .expect_err("a PXF from every source is refused"),
    );
    assert_eq!(
        every,
        "PXF cannot take every source at once (SOURCES=) around this steady state: switch S1 \
         changes state inside the period, and a PXF from every source can only linearize a \
         steady state in which no switch changes state. Run one PXF per source instead, naming \
         the source with INPUT= in place of SOURCES=."
    );
}

/// The transient noise a `.TRAN` card asks for belongs to that transient,
/// and a PSS is deterministic: a BJT stage, which native shooting solves,
/// and the switched-capacitor filter, which only event shooting solves,
/// each solve to the same orbit bit for bit with the card's noise keywords
/// as without them, rather than refusing.
#[test]
fn a_pss_ignores_the_transient_noise_a_tran_card_asks_for() {
    const STAGE: &str = "bjt stage
vcc vcc 0 5
vin b 0 sin(0.65 10m 1meg)
rc vcc c 1k
cc c 0 10p
q1 c b 0 qn
.model qn npn(is=1e-14 bf=100 cje=1p cjc=1p tf=0.1n)
";
    let engine = Engine::new(SimulationConfig::default());
    let filter = SC_PULSE.trim_end().trim_end_matches(".end");
    for (body, node, event) in [(STAGE, "c", false), (filter, "out", true)] {
        let orbit = |tran: &str| {
            let netlist = Netlist::parse(&format!("{body}\n{tran}.end\n")).expect("it parses");
            assert_eq!(netlist.options.transient_noise.is_some(), !tran.is_empty());
            let point = engine
                .run_pss_operating_point_with_abort(
                    &netlist,
                    PssConfig::new(1.0e6).with_tstab(5.0e-6),
                    &NoAbort,
                )
                .expect("the PSS solves");
            assert_eq!(point.is_event_orbit(), event, "{body}");
            waveform(&point.analysis().result, node).to_vec()
        };
        assert_eq!(
            orbit(".tran 1n 10u NOISEFMAX=1G NOISESCALE=1e6\n"),
            orbit(""),
            "{body}"
        );
    }
}

/// The analyses on one event orbit share what its PSS stabilized. A PAC and
/// a PNOISE on the PSS's own point, which keeps the boundary it laid the
/// orbit out at, read bit for bit what they read on it again, from the
/// period the first of them rebuilt, and on the same point carried through
/// transport, which keeps neither and forms its own.
#[test]
fn analyses_on_an_event_orbit_read_alike_from_a_kept_boundary_and_a_fresh_one() {
    use crate::analysis::{PacConfig, PacSweepType};
    let deck = SC_PULSE.replace(
        "sin(0.5 0.2 1meg 0 0 -83)",
        "sin(0.5 0.2 1meg 0 0 -83) ac 1",
    );
    let netlist = Netlist::parse(&deck).expect("the filter parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e6).with_tstab(10.0e-6),
            &NoAbort,
        )
        .expect("event shooting solves the switched-capacitor orbit");
    assert!(
        point.event_orbit().kept().is_some(),
        "the PSS keeps the boundary it stabilized"
    );
    let carried = crate::engine::PssOperatingPoint::try_from_authenticated_parts(
        point
            .producer_identity()
            .expect("the PSS names its producer")
            .clone(),
        point.config().clone(),
        point.analysis().clone(),
        point.shooting_state_basis().to_vec(),
        point.shooting_state().to_vec(),
    )
    .expect("the point is carried");
    assert!(
        carried.event_orbit().kept().is_none(),
        "a carried point keeps nothing"
    );
    let readings = |point: &crate::engine::PssOperatingPoint| {
        let config = PacConfig::new()
            .with_sweep(1.0e3, 1.0e5, 1)
            .with_sweep_type(PacSweepType::Decade)
            .with_sidebands(-1, 1)
            .with_input_source("vin")
            .with_output_node("out");
        let pac = engine
            .run_pac_from_pss_with_abort(&netlist, config, point, &NoAbort)
            .expect("PAC runs on the event orbit");
        let noise = event_pnoise(&netlist, point, &[1.0e3, 1.0e5], Some(356.4));
        format!("{:?}\n{noise:?}", pac.result)
    };
    let first = readings(&point);
    assert!(
        point
            .event_orbit()
            .kept()
            .as_ref()
            .is_some_and(|kept| kept.rebuilt.is_some()),
        "the first analysis keeps the period it rebuilt"
    );
    assert!(readings(&point) == first, "the kept period reads alike");
    assert!(
        readings(&carried) == first,
        "a boundary formed afresh reads alike"
    );
}

/// The period moved by a difference's step keeps `base`'s events and, after
/// each landing, an order-one step as long. That step is halved until it fits
/// twice before the next mesh point, so a move that takes the landing far
/// enough halves it once more or once less, and the map jumps there.
fn assert_keeps_the_steps(moved: &super::newton::Traversal, base: &super::newton::Traversal) {
    assert_eq!(
        super::newton::signature(&moved.events),
        super::newton::signature(&base.events)
    );
    assert_eq!(moved.accepted.len(), base.accepted.len());
    for (moved, base) in moved.accepted.windows(2).zip(base.accepted.windows(2)) {
        let (length, kept) = (moved[1].time - moved[0].time, base[1].time - base[0].time);
        assert!(
            !base[1].restart || (length / kept).log2().abs() < 0.5,
            "the step that restarts at {:e} s takes {length:e} s, not {kept:e} s",
            base[0].time
        );
    }
}

/// `Φ` by central differences of the map from `image` with `z` written over
/// `mesh`: each column steps its coordinate by `relative` of its scale both
/// ways, and both trials keep `base`'s events and steps.
fn central_monodromy(
    orbit: &super::newton::Orbit<'_>,
    image: &crate::engine::transient::state_capture::CapturedTransientState,
    (z, mesh): (&[Value], &[Value]),
    base: &super::newton::Traversal,
    relative: Value,
) -> Vec<Vec<Value>> {
    let n = z.len();
    let mut phi = vec![vec![0.0; n]; n];
    for column in 0..n {
        let step = relative * orbit.basis.unit(column).scale(z[column]);
        let end = |sign: Value| {
            let mut trial = z.to_vec();
            trial[column] += sign * step;
            let traversal = orbit.traverse(image, &trial, mesh).expect("one period");
            assert_keeps_the_steps(&traversal, base);
            traversal.z_end
        };
        let (after, before) = (end(1.0), end(-1.0));
        for (row, values) in phi.iter_mut().enumerate() {
            values[column] = (after[row] - before[row]) / (2.0 * step);
        }
    }
    phi
}

/// The closed-loop buck with an OTA special function as its error amplifier
/// in place of the transconductor: 0.1 mS into the compensation capacitor,
/// its current bounded to 200 µA by `IOUT·tanh(G·v/IOUT)`, so its
/// transconductance moves with the error over the period. The OTA keeps no
/// state and its partials are its current's exact derivatives, so the period
/// map's recurrence carries it, linearized at each point's own bias.
///
/// Central differences of relative step `h` err by their truncation `c·h²`
/// and their rounding `ρ/h`. Between steps of 1.5e-4 and 1e-4 they change by
/// 4.5e-9 of the largest entry, at most `c` = 0.36. From 1e-4 down to 2e-7
/// each changes from the one before by no more than `ρ` = 8.0e-13 over its
/// step. At 1e-4 they err by at most 3.6e-9 + 8.0e-9 = 1.2e-8, and the
/// recurrence meets them to 4.7e-9. A step above 1.54e-4 moves the opening
/// 1.55 ns toward the next mesh point, and the 942 ps step that leaves it no
/// longer fits there twice: it is halved, and the differences are 1.1e-6 off.
/// Linearized at the boundary's bias instead, as the OTA was before it was
/// evaluated at each point, the recurrence missed them by 3.9e-6.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_buck_under_an_ota_error_amplifier() {
    let deck = CLOSED_LOOP_BUCK.replace(
        "G1 0 comp ref fb 0.1m",
        "A1 fb ref 0 0 0 0 comp 0 OTA G=0.1m IOUT=200u VHIGH=1e9 VLOW=-1e9",
    );
    assert!(
        deck.contains(" OTA "),
        "the OTA replaces the transconductor"
    );
    let config = PssConfig::new(100.0e3).with_tstab(300.0e-6);
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    assert!(
        orbit.admits_variational(image).is_ok(),
        "a memoryless OTA stores nothing a segment's start leaves behind"
    );
    let z = prepared
        .basis
        .read(image)
        .expect("the boundary's coordinates");
    let base = orbit.traverse(image, &z, mesh).expect("one period");
    let exact = orbit
        .variational_jacobian(image, &z, mesh)
        .expect("the recurrence runs")
        .expect("the recurrence is exact here");
    let central = central_monodromy(&orbit, image, (&z, mesh), &base, 1.0e-4);
    let (miss, at) = worst_relative(&exact, &central);
    eprintln!("OTA buck: |exact - central| = {miss:e} of the largest entry at {at:?}");
    assert!(
        miss <= 1.2e-8,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// The worst miss, as a share of the largest entry, of the period map's
/// recurrence against its central differences of relative step `relative`,
/// on the event orbit `deck` settles into at `frequency` after `tstab`.
fn recurrence_miss(
    deck: &str,
    frequency: Value,
    tstab: Value,
    relative: Value,
) -> (Value, (usize, usize)) {
    recurrence_miss_of(deck, frequency, tstab, |central| central(relative))
}

/// [`recurrence_miss`] against the differences of steps `relative` and half
/// of it, extrapolated to no step: `(4·D(h/2) - D(h))/3` cancels their
/// truncation `c·h²`, and leaves `d·h⁴/4` of the next term `d·h⁴`. Of a
/// rounding `ρ/h` in each it leaves at most `(4·2ρ/h + ρ/h)/3 = 3ρ/h`.
fn extrapolated_recurrence_miss(
    deck: &str,
    frequency: Value,
    tstab: Value,
    relative: Value,
) -> (Value, (usize, usize)) {
    recurrence_miss_of(deck, frequency, tstab, |central| {
        let (whole, mut half) = (central(relative), central(0.5 * relative));
        for (half, whole) in half.iter_mut().flatten().zip(whole.iter().flatten()) {
            *half = (4.0 * *half - whole) / 3.0;
        }
        half
    })
}

/// The worst miss of the period map's recurrence against what `differenced`
/// makes of the central differences, which it is given by their relative
/// step.
fn recurrence_miss_of(
    deck: &str,
    frequency: Value,
    tstab: Value,
    differenced: impl Fn(&dyn Fn(Value) -> Vec<Vec<Value>>) -> Vec<Vec<Value>>,
) -> (Value, (usize, usize)) {
    let config = PssConfig::new(frequency).with_tstab(tstab);
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let z = prepared
        .basis
        .read(image)
        .expect("the boundary's coordinates");
    let base = orbit.traverse(image, &z, mesh).expect("one period");
    let exact = orbit
        .variational_jacobian(image, &z, mesh)
        .expect("the recurrence runs")
        .expect("the recurrence carries the code models");
    let central = |relative| central_monodromy(&orbit, image, (&z, mesh), &base, relative);
    worst_relative(&exact, &differenced(&central))
}

/// A phase detector whose B input rises 1 us after its A input pumps
/// 100 uA into 10 kOhm and 1 nF for that microsecond. Event shooting
/// carries the detector's state, and the recurrence carries it as a
/// coordinate of the map: its pump starts and stops where its inputs cross.
///
/// Central differences of relative step `h` err by their truncation `c·h²`
/// and their rounding `ρ/h`. Between steps of 1e-3 and 1e-4 they change by
/// 3.0e-12 of the largest entry, at most `c` = 3.1e-6. Between 1e-4 and
/// 1e-5 they change by 3.9e-11, all rounding: `ρ` = 4.3e-16. At 1e-3 they
/// err by at most 3.1e-12 + 4.3e-13 = 3.5e-12, and the recurrence meets
/// them to 2.2e-13.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_phase_detector_pumping_an_rc() {
    let (miss, at) = recurrence_miss(
        "phase detector pumping an RC\nVA a 0 PULSE(0 1 0 1n 1n 4u 10u)\n\
         VB b 0 PULSE(0 1 1u 1n 1n 4u 10u)\nA1 a b 0 0 0 0 out 0 PHASEDET IOUT=100u\n\
         R1 out 0 10k\nC1 out 0 1n\n.end\n",
        100.0e3,
        50.0e-6,
        1.0e-3,
    );
    eprintln!("phase detector: |exact - central| = {miss:e} of the largest entry at {at:?}");
    assert!(
        miss <= 3.5e-12,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// A sample-and-hold that samples a 10 kHz sine twice a period onto 10 nF.
/// Its sampled step holds the input's value where the clock crossed; the
/// held value is a coordinate of the map, and the recurrence carries it.
///
/// Between steps of 1e-3 and 1e-4 the central differences change by 1.2e-8
/// of the largest entry, at most `c` = 1.2e-2. Between 1e-4 and 1e-5 they
/// change by 6.3e-8, all rounding: `ρ` = 7.0e-13. At 1e-3 they err by at
/// most 1.2e-8 + 7.0e-10 = 1.3e-8, and the recurrence meets them to
/// 1.1e-9.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_sample_and_hold() {
    let (miss, at) = recurrence_miss(
        "sample-and-hold\nVS in 0 SIN(0 1 10k)\nVCLK clk 0 PULSE(0 1 12.5u 1n 1n 10u 50u)\n\
         A1 in 0 clk 0 0 0 out 0 SAMPLEHOLD\nC1 out 0 10n\n.end\n",
        10.0e3,
        500.0e-6,
        1.0e-3,
    );
    eprintln!("sample-and-hold: |exact - central| = {miss:e} of the largest entry at {at:?}");
    assert!(
        miss <= 1.3e-8,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// A buck whose switch an SR flip-flop drives: a clock sets it and a second
/// pulse resets it 4 us later. The flip-flop has no rise time, so its output
/// jumps where an input crosses, and the switch it drives lands a step later
/// on a control that never moved into that landing. That landing moves with
/// the flip-flop's instant, and takes no saltation of its own.
///
/// Between steps of 1e-3 and 1e-4 the central differences change by 3.7e-9
/// of the largest entry, at most `c` = 3.8e-3. Between 1e-5 and 3e-6 they
/// change by 1.5e-9, all rounding: `ρ` = 6.5e-15. At 1e-4 they err by at
/// most 3.8e-11 + 6.5e-11 = 1.1e-10, and the recurrence meets them to
/// 3.8e-11.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_buck_under_a_jumping_flip_flop() {
    let (miss, at) = recurrence_miss(
        "buck under a flip-flop\nVIN in 0 12\nVCC vcc 0 5\n\
         VCLK clk 0 PULSE(0 5 0 1n 1n 100n 10u)\nVCTL vc 0 1.0\nS1 in s1 q 0 swmod\n\
         .model swmod sw vt=2.5 ron=10m roff=10meg\nRSENSE s1 sw 10m\nECS cs 0 s1 sw 50\n\
         D1 0 sw dmod\n.model dmod d is=1e-12 rs=5m\nL1 sw out 47u\nC1 out 0 22u\n\
         RL out 0 2\nVRST rst 0 PULSE(0 5 4u 1n 1n 100n 10u)\n\
         A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=5 VLOW=0\n.end\n",
        100.0e3,
        200.0e-6,
        1.0e-4,
    );
    eprintln!("flip-flop buck: |exact - central| = {miss:e} of the largest entry at {at:?}");
    assert!(
        miss <= 1.1e-10,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// A buck under peak current control: a clock sets an SR flip-flop that
/// drives the switch, and a comparator on the sensed inductor current resets
/// it. The flip-flop's output ramps over 10 ns. The step that leaves the
/// comparator's landing restarts short of the next mesh point, and the
/// longest step cuts the one after it short too: it ends a fixed interval
/// after its start and moves with that landing.
///
/// Between steps of 1e-6 and 3e-7 the central differences change by 6.8e-7
/// of the largest entry, at most `c` = 7.5e5. Between 3e-7 and 1e-7 they
/// change by 4.4e-7, all rounding: `ρ` = 6.6e-14. At 3e-7 they err by at
/// most 6.8e-8 + 2.2e-7 = 2.9e-7, and the recurrence meets them to 1.0e-7.
/// With the cut step's end held where it was, it missed them by 5.5e-7.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_current_mode_buck_whose_flip_flop_ramps() {
    let (miss, at) = recurrence_miss(
        "current-mode buck\nVIN in 0 12\nVCC vcc 0 5\n\
         VCLK clk 0 PULSE(0 5 0 1n 1n 100n 10u)\nVCTL vc 0 1.0\nS1 in s1 q 0 swmod\n\
         .model swmod sw vt=2.5 ron=10m roff=10meg\nRSENSE s1 sw 10m\nECS cs 0 s1 sw 50\n\
         D1 0 sw dmod\n.model dmod d is=1e-12 rs=5m\nL1 sw out 47u\nC1 out 0 22u\n\
         RL out 0 2\nX1 cs vc vcc 0 rst RSPICE_FN_COMPARATOR\n\
         A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=5 VLOW=0 TRISE=10n\n.end\n",
        100.0e3,
        200.0e-6,
        3.0e-7,
    );
    eprintln!(
        "ramped current-mode buck: |exact - central| = {miss:e} of the largest entry at {at:?}"
    );
    assert!(
        miss <= 2.9e-7,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// A buck under peak current control whose sensed current is filtered by
/// 1 Ohm and 1 nF: a clock sets an SR flip-flop that drives the switch, and
/// a comparator on the filtered current resets it.
const FILTERED_CURRENT_MODE_BUCK: &str = "filtered current-mode buck\nVIN in 0 12\nVCC vcc 0 5\n\
     VCLK clk 0 PULSE(0 5 0 1n 1n 100n 10u)\nVCTL vc 0 1.0\nS1 in s1 q 0 swmod\n\
     .model swmod sw vt=2.5 ron=10m roff=10meg\nRSENSE s1 sw 10m\nECS csr 0 s1 sw 50\n\
     RF csr cs 1\nCF cs 0 1n\nD1 0 sw dmod\n.model dmod d is=1e-12 rs=5m\n\
     L1 sw out 47u\nC1 out 0 22u\nRL out 0 2\nX1 cs vc vcc 0 rst RSPICE_FN_COMPARATOR\n\
     A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=5 VLOW=0\n.end\n";

/// The same buck with its sensed current filtered by 1 Ohm and 1 nF, under a
/// flip-flop that jumps. The comparator's output is still rising when the
/// opened switch pulls its input back, and it decides to fall before that
/// rise has ended. The rise's end stays dated by the crossing it left from,
/// not by the later decision, and moves with that crossing's instant.
///
/// Between steps of 5e-7, 3e-7 and 2e-7 the central differences change by
/// 1.2e-8 of the largest entry, at most `c` = 2.4e5. From 5e-7 down to 1e-9
/// each changes from the one before by no more than `ρ` = 5.7e-15 over its
/// step. At 3e-7 they err by at most 2.1e-8 + 1.9e-8 = 4.0e-8, and the
/// recurrence meets them to 1.0e-8. With the rise's end dated by the later
/// decision, it missed them by 3.2e-7. A step of 7e-7 halves the step that
/// leaves a landing another number of times ([`assert_keeps_the_steps`]).
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_buck_whose_comparator_turns_mid_rise() {
    let (miss, at) = recurrence_miss(FILTERED_CURRENT_MODE_BUCK, 100.0e3, 200.0e-6, 3.0e-7);
    eprintln!(
        "filtered current-mode buck: |exact - central| = {miss:e} of the largest entry at {at:?}"
    );
    assert!(
        miss <= 4.0e-8,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// The filtered buck on the two finer meshes its certificate takes. The
/// clock's landing and the switch landing just after it, which the
/// flip-flop's jump carries across, lie a search's resolution apart.
/// Halving laid a point between them, within that resolution of the clock's
/// crossing, which no landing then dated, and the recurrence gave way to
/// differences on both meshes. Halving now stops at the least time a
/// traversal resolves, as refinement does, and the search and the
/// certificate take the recurrence's `Φ` on both.
///
/// The recurrence's `Φ` is checked along three seeded directions, each entry
/// drawn between -1 and 1 times its unknown's own scale, against central
/// differences of the map along each. A difference of relative step `h` errs
/// by its truncation `c·h²` and its rounding `ρ/h`, so long as the moved
/// periods keep their steps ([`assert_keeps_the_steps`]), which bounds `h`
/// here: along the third direction a step of 1e-6 moves the opening 7.4 ps
/// and doubles the 14.5 ps step that leaves it on the first finer mesh, and
/// the differences are 7.5e-7 off. On that mesh, between steps of 5e-7,
/// 3e-7 and 2e-7 the differences change by at most `c` = 2.9e5 makes, and
/// from 5e-7 down to 1e-9 each changes from the one before by no more than
/// `ρ` = 1.21e-14 over its step. At 3e-7 they err by at most 2.6e-8 + 4.0e-8
/// = 6.6e-8, and the recurrence meets them to 2.9e-8. On the second, between
/// 2e-7 and 1.5e-7 they change by at most `c` = 1.41e6 makes, and from 2e-7
/// down to 1.5e-8 by no more than `ρ` = 7.5e-15 over the shorter step on
/// the original orbit. A changed Newton start moved the final bits enough
/// for one pair at 1.5e-7 to miss by 8.74e-8. On this mesh fit the slope
/// through three symmetric pairs about that step. Each traversal must
/// still keep the same events and steps, and the 8.2e-8 bound still applies.
#[test]
fn the_recurrence_meets_the_differenced_period_maps_of_a_filtered_buck_on_its_finer_meshes() {
    let mut steps = [
        (&[3.0e-7][..], 6.6e-8),
        (&[1.0e-7, 1.5e-7, 2.0e-7][..], 8.2e-8),
    ]
    .into_iter();
    on_finer_meshes(
        FILTERED_CURRENT_MODE_BUCK,
        (100.0e3, 200.0e-6),
        2,
        |orbit, start, solved, mesh| {
            let (relative, bound) = steps.next().expect("a step for each mesh");
            assert!(
                solved.exact,
                "the search takes the recurrence's Φ on {} steps",
                mesh.len()
            );
            let exact = orbit
                .variational_jacobian(start, &solved.z, mesh)
                .expect("the recurrence runs")
                .expect("the recurrence carries the finer mesh");
            let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
            let mut draw = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 11) as Value / (1u64 << 53) as Value * 2.0 - 1.0
            };
            for direction in 0..3 {
                let along: Vec<Value> = (0..solved.z.len())
                    .map(|index| draw() * orbit.basis.unit(index).scale(solved.z[index]))
                    .collect();
                let predicted: Vec<Value> = exact
                    .iter()
                    .map(|row| row.iter().zip(&along).map(|(a, b)| a * b).sum())
                    .collect();
                let central = central_along(
                    orbit,
                    start,
                    (&solved.z, mesh),
                    &solved.traversal,
                    (&along, relative),
                );
                let scale = central.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
                let (miss, at) = predicted
                    .iter()
                    .zip(&central)
                    .map(|(p, c)| (p - c).abs() / scale)
                    .enumerate()
                    .fold(
                        (0.0, 0),
                        |worst, (at, miss)| {
                            if miss > worst.0 { (miss, at) } else { worst }
                        },
                    );
                let name = orbit.basis.name(at);
                eprintln!(
                    "filtered buck on {} steps, direction {direction}: |exact - central| = \
                     {miss:e} of the largest entry, at {name}",
                    mesh.len()
                );
                assert!(
                    miss <= bound,
                    "the recurrence misses the map along direction {direction} by {miss:e} at \
                     {name} on {} steps, beyond the differences' own error",
                    mesh.len()
                );
            }
        },
    );
    assert!(steps.next().is_none(), "both finer meshes are measured");
}

/// Least-squares slope of the map along a direction. Pairing opposite
/// displacements cancels the intercept and even powers before summation.
/// One pair gives the ordinary central difference.
fn central_along(
    orbit: &super::newton::Orbit<'_>,
    image: &crate::engine::transient::state_capture::CapturedTransientState,
    (z, mesh): (&[Value], &[Value]),
    base: &super::newton::Traversal,
    (direction, steps): (&[Value], &[Value]),
) -> Vec<Value> {
    let end = |offset: Value| {
        let trial: Vec<Value> = z
            .iter()
            .zip(direction)
            .map(|(z, d)| z + offset * d)
            .collect();
        let traversal = orbit.traverse(image, &trial, mesh).expect("one period");
        assert_keeps_the_steps(&traversal, base);
        traversal.z_end
    };
    let mut slope = vec![0.0; z.len()];
    let mut norm = 0.0;
    for &h in steps {
        let (after, before) = (end(h), end(-h));
        for ((sum, a), b) in slope.iter_mut().zip(after).zip(before) {
            *sum += h * (a - b);
        }
        norm += 2.0 * h * h;
    }
    for value in &mut slope {
        *value /= norm;
    }
    slope
}

/// The orbit on the finer meshes its certificate takes, `levels` of them:
/// solved on the mesh its own steps asked for, then on each one's next mesh
/// at half the length, from the boundary the coarser one solved, as the
/// certificate solves it. `each` is given every finer one's start, its
/// solved orbit and its mesh.
fn on_finer_meshes(
    deck: &str,
    (frequency, tstab): (Value, Value),
    levels: usize,
    mut each: impl FnMut(
        &super::newton::Orbit<'_>,
        &crate::engine::transient::state_capture::CapturedTransientState,
        &super::newton::Solved,
        &[Value],
    ),
) {
    let config = PssConfig::new(frequency).with_tstab(tstab);
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, adapted, _) = orbit
        .solve_discrete(
            prepared.image.clone(),
            prepared.mesh.clone(),
            prepared.period,
        )
        .expect("the orbit solves");
    let (mut coarse, mut coarse_mesh, mut halvings) =
        (adapted.solved, adapted.mesh, adapted.halvings);
    for _ in 0..levels {
        let fine_mesh = orbit.next_mesh(&coarse.traversal, &coarse_mesh, image.time, halvings + 1);
        let start = orbit
            .basis
            .write(&image, &coarse.z)
            .expect("the boundary takes the orbit");
        let finer = orbit
            .solve_adapted(
                &start,
                fine_mesh,
                halvings + 1,
                Some((coarse.jacobian.clone(), coarse.exact)),
            )
            .expect("the orbit solves on the finer mesh");
        each(&orbit, &start, &finer.solved, &finer.mesh);
        (coarse, coarse_mesh, halvings) = (finer.solved, finer.mesh, finer.halvings);
    }
}

/// Forming an event orbit again is its PSS's own work. A point carried
/// through transport keeps no orbit, and the first analysis on it forms the
/// orbit afresh under the limits the PSS ran under, not its own. Under a
/// result budget of 64 values, which a PNOISE's answer fits but forming this
/// RC's orbit does not (its traversal rows alone ask 132), a carried point
/// reads bit for bit what the PSS's own point reads, and an analysis refused
/// on it leaves every later one's answer as it was.
#[test]
fn a_carried_event_orbit_is_formed_again_under_its_pss_limits() {
    use crate::analysis::{PacConfig, PacSweepType};
    use crate::engine::PssOperatingPoint;
    use crate::netlist::AnalysisCommand;
    let netlist = Netlist::parse(
        "budget\nV1 in 0 DC 0\nR1 in out 1k\nC1 out 0 1n\nS9 x 0 xc 0 idle\nRX x 0 1k\n\
         VXC xc 0 DC 0\n.model idle sw vt=0.5 ron=1 roff=1meg\n\
         .pnoise LIN 2 1 2 OUT=out INPUT=V1 MAXSIDEBAND=1\n.end\n",
    )
    .expect("the RC parses");
    let AnalysisCommand::Pnoise(card) = &netlist.analyses[0] else {
        panic!("the deck holds a PNOISE card")
    };
    let point = Engine::new(SimulationConfig::default())
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1.0e3)
                .with_harmonics(2)
                .with_points_per_period(32)
                .with_tstab_periods(0),
            &NoAbort,
        )
        .expect("event shooting solves the RC");
    assert!(point.is_event_orbit(), "the idle switch puts it on events");
    let limited = |values: usize| {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_result_values = values;
        Engine::new(config)
    };
    let pnoise = |values: usize, point: &PssOperatingPoint| {
        limited(values)
            .run_pnoise_card_from_pss_with_abort(&netlist, card, point, &NoAbort)
            .map(|noise| format!("{noise:?}"))
    };
    let pac = |values: usize, point: &PssOperatingPoint, input: &str| {
        let config = PacConfig::new()
            .with_sweep(10.0, 100.0, 2)
            .with_sweep_type(PacSweepType::Linear)
            .with_sidebands(-1, 1)
            .with_input_source(input)
            .with_output_node("out");
        limited(values)
            .run_pac_from_pss_with_abort(&netlist, config, point, &NoAbort)
            .map(|pac| format!("{:?}", pac.result))
    };
    let noise = pnoise(64, &point).expect("the PNOISE fits 64 values");
    let transfer = pac(64, &point, "V1").expect("the PAC fits 64 values");
    let carried = || {
        PssOperatingPoint::try_from_authenticated_parts(
            point
                .producer_identity()
                .expect("the PSS names its producer")
                .clone(),
            point.config().clone(),
            point.analysis().clone(),
            point.shooting_state_basis().to_vec(),
            point.shooting_state().to_vec(),
        )
        .expect("the point is carried")
    };
    // Refused first: once on its own budget before the orbit forms, once on
    // an input the circuit lacks after it has formed.
    let first = carried();
    assert!(pnoise(1, &first).is_err(), "two offsets outgrow one value");
    assert!(pac(64, &first, "V9").is_err(), "the circuit has no V9");
    assert_eq!(pnoise(64, &first).expect("PNOISE runs"), noise);
    assert_eq!(pnoise(1 << 20, &first).expect("PNOISE runs"), noise);
    assert_eq!(pac(64, &first, "V1").expect("PAC runs"), transfer);
    // Formed first by an analysis under a large budget.
    let second = carried();
    assert_eq!(pac(1 << 20, &second, "V1").expect("PAC runs"), transfer);
    assert_eq!(pnoise(64, &second).expect("PNOISE runs"), noise);
    #[cfg(feature = "veriloga")]
    {
        let stored: PssOperatingPoint =
            serde_json::from_str(&serde_json::to_string(&point).expect("the point serializes"))
                .expect("the point reads back");
        assert_eq!(pnoise(64, &stored).expect("PNOISE runs"), noise);
        assert_eq!(pac(64, &stored, "V1").expect("PAC runs"), transfer);
    }
}

/// A peak current-mode buck: its comparator resets the flip-flop that drives
/// the switch where the sensed current reaches the control, so an input that
/// reaches the comparator moves the switch's opening.
const PEAK_CURRENT_MODE_BUCK: &str = "current-mode buck\nVIN in 0 12\nVCC vcc 0 5\n\
     VCLK clk 0 PULSE(0 5 0 1n 1n 100n 10u)\nVCTL vc 0 1.0\nS1 in s1 q 0 swmod\n\
     .model swmod sw vt=2.5 ron=10m roff=10meg\nRSENSE s1 sw 10m\nECS cs 0 s1 sw 50\n\
     D1 0 sw dmod\n.model dmod d is=1e-12 rs=5m\nL1 sw out 47u\nC1 out 0 22u\n\
     RL out 0 2\nX1 cs vc vcc 0 rst RSPICE_FN_COMPARATOR\n\
     A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=5 VLOW=0\n.end\n";

/// Steps that hold every instant cannot follow the peak current-mode buck's
/// moving opening, and they once answered as though its duty cycle were
/// fixed: 0 from the control to the output at 1 kHz and 0.33 − 0.05j from
/// the line, where a transient with a small sine on each measures
/// 3.469 − 0.937j and −0.0160 + 0.0048j. Held, as where the PSS rejected
/// the recurrence, PAC now refuses an input that reaches the comparator's
/// input at its change, and PNOISE refuses noise that does, naming the
/// comparator.
#[test]
fn held_steps_refuse_an_input_that_moves_a_comparators_change() {
    let netlist = Netlist::parse(PEAK_CURRENT_MODE_BUCK).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(200.0e-6),
            &NoAbort,
        )
        .expect("the orbit certifies");
    let rejected = point.clone().with_rejected_recurrence();
    for input in ["vctl", "vin"] {
        let config = crate::analysis::PacConfig::new()
            .with_sweep(1.0e3, 1.0e3, 1)
            .with_sweep_type(crate::analysis::PacSweepType::Linear)
            .with_sidebands(0, 0)
            .with_input_source(input)
            .with_output_node("out");
        let refusal = engine
            .run_pac_from_pss_with_abort(&netlist, config, &rejected, &NoAbort)
            .expect_err("the input moves the comparator's change")
            .to_string();
        assert!(
            refusal.contains("PAC cannot follow X1.A1"),
            "{input}: {refusal}"
        );
    }
    let refusal = engine
        .run_pnoise_from_pss_with_abort(
            &netlist,
            &[1.0e3],
            "out",
            None,
            Some("vctl"),
            0,
            &rejected,
            &NoAbort,
        )
        .expect_err("noise moves the comparator's change")
        .to_string();
    assert!(refusal.contains("PNOISE cannot follow X1.A1"), "{refusal}");
}

/// PAC on the peak current-mode buck's orbit carries the comparator and the
/// flip-flop, so the control and the line move the switch's opening as they
/// move the sensed current's crossing of the control. A transient with a
/// small sine on each input, measured over its last period after 2 ms,
/// gives V(out)'s response at 1 kHz: 3.468893 − 0.937103j per volt of the
/// control (5 mV and 10 mV sines on 12.5 ns and 25 ns steps agree within
/// 3.3e-6) and −0.01599294 + 0.004835767j per volt of the line (50 mV and
/// 100 mV within 1.7e-6). The response converges at first order with the
/// mesh, each halving halving its change: 2.2e-4, 1.1e-4 and 5.4e-5 from the
/// control over 985 to 7929 points, and 2.2e-5, 1.0e-5 and 5.1e-6 from the
/// line. So the finer of the two meshes PAC's settle accepts is off the
/// limit by the change between them, which the settle holds within its
/// relative tolerance, 1e-3, of V(out)'s response, a waveform that holds
/// its phase over the period. PAC meets each reference within that on top
/// of the reference's spread, though the comparator's output, whose
/// sideband is the near-cancellation of its two edges' terms, is judged by
/// the size of those terms.
#[test]
fn event_pac_moves_a_peak_current_mode_bucks_opening_with_its_control_and_line() {
    let netlist = Netlist::parse(PEAK_CURRENT_MODE_BUCK).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(200.0e-6),
            &NoAbort,
        )
        .expect("the orbit certifies");
    let references = [
        ("vctl", Complex64::new(3.468893, -0.937_102_7), 3.3e-6),
        ("vin", Complex64::new(-0.015_992_94, 0.004_835_767), 1.7e-6),
    ];
    for (input, reference, spread) in references {
        let config = crate::analysis::PacConfig::new()
            .with_sweep(1.0e3, 1.0e3, 1)
            .with_sweep_type(crate::analysis::PacSweepType::Linear)
            .with_sidebands(0, 0)
            .with_input_source(input)
            .with_output_node("out");
        let reltol = config.reltol;
        let pac = engine
            .run_pac_from_pss_with_abort(&netlist, config, &point, &NoAbort)
            .expect("PAC moves the opening with the input");
        let out = pac.result.node_index("out").expect("v(out)");
        let response = pac
            .result
            .get_sideband_data(0, 0)
            .expect("the sideband")
            .node_voltages[out];
        let miss = (response - reference).norm();
        let bound = reltol * reference.norm() + spread;
        eprintln!(
            "{input}: PAC {response:.7}, transient {reference:.7}, miss {miss:.2e} of {bound:.2e}"
        );
        assert!(miss <= bound, "{input}: {response} against {reference}");
    }
}

/// PNOISE on the orbit of the peak current-mode buck with the filter a
/// current-mode controller puts on its sense voltage, 1 kΩ and 10 pF,
/// referred to VCTL, carries the comparator and the flip-flop through its
/// transposed periodic response. Without a filter, the white noise of the
/// sense resistor, the switch and the diode reaches the comparator's
/// threshold through nodes that hold no charge, and the instant the
/// comparator changes samples it: its spread has no bound, and no mesh
/// settles it. The gain from VCTL that divides the output noise is the
/// control's transfer, whose square a transient with a small sine on VCTL
/// measures as |3.468029 − 0.936539j|² = 12.9043 at 1 kHz (5 mV and 10 mV
/// sines on 12.5 ns and 25 ns steps agree within 3.2e-6). The transfer converges at
/// first order with the mesh (the unfiltered buck's is 4.4e-4 off its
/// transient's on the orbit's own mesh, and half that at each halving), so
/// on the meshes PNOISE runs it is within the relative tolerance, 1e-3, and
/// its square within (1 + 1e-3 + 3.2e-6/|H|)² − 1.
#[test]
fn event_pnoise_refers_a_peak_current_mode_bucks_noise_through_its_comparator() {
    let deck = PEAK_CURRENT_MODE_BUCK.replace(
        "ECS cs 0 s1 sw 50\n",
        "ECS csr 0 s1 sw 50\nRF csr cs 1k\nCF cs 0 10p\n",
    );
    assert_ne!(deck, PEAK_CURRENT_MODE_BUCK, "the filter is in the deck");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(200.0e-6),
            &NoAbort,
        )
        .expect("the orbit certifies");
    let noise = engine
        .run_pnoise_from_pss_with_abort(
            &netlist,
            &[1.0e3],
            "out",
            None,
            Some("vctl"),
            0,
            &point,
            &NoAbort,
        )
        .expect("PNOISE follows the comparator's change");
    let input = noise.input_noise.as_ref().expect("PNOISE refers to VCTL");
    let gain = noise.output_noise[0] / input[0];
    let transfer = Complex64::new(3.468029, -0.936539);
    let reltol = crate::analysis::PacConfig::new().reltol;
    let bound = (1.0 + reltol + 3.2e-6 / transfer.norm()).powi(2) - 1.0;
    let miss = (gain / transfer.norm_sqr() - 1.0).abs();
    eprintln!(
        "PNOISE's gain {gain:.6}, the transient's {:.6}, miss {miss:.2e} of {bound:.2e}",
        transfer.norm_sqr()
    );
    assert!(
        miss <= bound,
        "PNOISE's gain {gain} against {}",
        transfer.norm_sqr()
    );
}

/// [`PEAK_CURRENT_MODE_BUCK`] under its own loop: an integrator of 0.81 mS
/// into 100 nF sets the control from half the output, through the probe
/// VPROBE, against a reference ramped to 1.8 V.
const CLOSED_LOOP_CURRENT_MODE_BUCK: &str = "closed-loop current-mode buck\nVIN in 0 12\n\
     VCC vcc 0 5\nVCLK clk 0 PULSE(0 5 0 1n 1n 100n 10u)\nVref ref 0 PWL(0 0 200u 1.8)\n\
     Vprobe out outp 0\nRf1 outp fb 10k\nRf2 fb 0 10k\nG1 0 vc ref fb 0.81m\n\
     Ccomp vc 0 100n\nRo vc 0 10Meg\nS1 in s1 q 0 swmod\n\
     .model swmod sw vt=2.5 ron=10m roff=10meg\nRSENSE s1 sw 10m\nECS cs 0 s1 sw 50\n\
     D1 0 sw dmod\n.model dmod d is=1e-12 rs=5m\nL1 sw out 47u\nC1 out 0 22u\n\
     RL out 0 2\nX1 cs vc vcc 0 rst RSPICE_FN_COMPARATOR\n\
     A1 clk rst 0 0 0 0 q 0 SRFLOP VHIGH=5 VLOW=0\n.end\n";

/// PSTB carries the comparator and the flip-flop round the current-mode
/// buck's own loop. Middlebrook's injection of a 5 mV or 10 mV sine at VPROBE
/// in a transient on 12.5 ns or 25 ns steps, read over a whole period after
/// 3 ms as −V(out)/V(outp), measures the loop gain at each frequency (the
/// four agree within 2.1e-6 of it). Injected as a voltage, the gain carries
/// `(1 + 1/|T|)·Zs/Zl` beside the return ratio, with Zs, the output's
/// impedance, at most RL = 2 Ω, and Zl, the divider's, 20 kΩ. PSTB settles the
/// gain to its relative tolerance, so each frequency is held to
/// `ε = reltol + 1e-4·(1 + 1/|T|) + 2.1e-6` of the transient's. The crossover
/// and the margin are interpolated alike between 2 kHz and 2.5 kHz, ln|T| and
/// the phase each a line in ln f: the crossover moves by `ε` over ln|T|'s
/// slope there, and the margin by `ε` in radians and the phase's slope times
/// the crossover's move.
#[test]
fn event_pstb_carries_a_current_mode_bucks_comparator_round_its_loop() {
    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse(CLOSED_LOOP_CURRENT_MODE_BUCK).expect("the deck parses");
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(1.0e-3),
            &NoAbort,
        )
        .expect("the orbit certifies");
    let references = [
        (1.0e3, Complex64::new(-0.6076696, -2.2465416)),
        (1.25e3, Complex64::new(-0.5870528, -1.7332144)),
        (2.0e3, Complex64::new(-0.5115753, -0.9374507)),
        (2.5e3, Complex64::new(-0.4573050, -0.6661906)),
        (4.0e3, Complex64::new(-0.3135415, -0.2776774)),
    ];
    let mut gains = Vec::new();
    for (start, stop) in [(1.0e3, 4.0e3), (1.25e3, 2.5e3)] {
        let mut config = crate::analysis::stb::StbConfig::new()
            .with_sweep(start, stop, 1)
            .with_sweep_type(crate::analysis::stb::StbSweepType::Octave)
            .with_probe("Vprobe");
        config.carrier = crate::netlist::StbCarrier::Shooting;
        let stb = engine
            .run_stb_from_pss_with_abort(&netlist, config, &point, &NoAbort)
            .expect("PSTB follows the comparator round the loop");
        gains.extend(
            stb.frequencies
                .iter()
                .copied()
                .zip(stb.loop_gains.iter().copied()),
        );
    }
    gains.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(gains.len(), references.len(), "{gains:?}");
    let reltol = SimulationConfig::default()
        .convergence_config
        .voltage_reltol;
    let epsilon = |gain: Complex64| reltol + 1.0e-4 * (1.0 + 1.0 / gain.norm()) + 2.1e-6;
    for (&(frequency, got), &(at, reference)) in gains.iter().zip(&references) {
        assert!((frequency / at - 1.0).abs() <= 1.0e-12, "{frequency} Hz");
        let miss = (got - reference).norm() / reference.norm();
        eprintln!(
            "loop gain {frequency} Hz: PSTB {got:.7}, transient {reference:.7}, miss {miss:.2e} of \
             {:.2e}",
            epsilon(reference)
        );
        assert!(
            miss <= epsilon(reference),
            "{frequency} Hz: {got} against {reference}"
        );
    }
    let crossing = |below: (Value, Complex64), above: (Value, Complex64)| {
        let (low, high) = (below.1.norm().ln(), above.1.norm().ln());
        let share = low / (low - high);
        let crossover = (below.0.ln() + share * (above.0.ln() - below.0.ln())).exp();
        let phase = below.1.arg() + share * (above.1.arg() - below.1.arg());
        (crossover, 180.0 + phase.to_degrees())
    };
    let (crossover, margin) = crossing(gains[2], gains[3]);
    let (expected_crossover, expected_margin) = crossing(references[2], references[3]);
    let span = (references[3].0 / references[2].0).ln();
    let slope = (references[2].1.norm() / references[3].1.norm()).ln() / span;
    let worst = epsilon(references[2].1).max(epsilon(references[3].1));
    let crossover_bound = worst / slope;
    let phase_slope = (references[3].1.arg() - references[2].1.arg()).abs() / span;
    let margin_bound = (worst + phase_slope * crossover_bound).to_degrees();
    eprintln!(
        "crossover {crossover:.3} Hz against {expected_crossover:.3} Hz (within {:.3} Hz), margin \
         {margin:.4}° against {expected_margin:.4}° (within {margin_bound:.4}°)",
        crossover_bound * expected_crossover
    );
    assert!(
        (crossover / expected_crossover).ln().abs() <= crossover_bound,
        "crossover {crossover} Hz against {expected_crossover} Hz"
    );
    assert!(
        (margin - expected_margin).abs() <= margin_bound,
        "margin {margin}° against {expected_margin}°"
    );
}

/// PNOISE refuses the unfiltered current-mode buck's noise and names its
/// path. ECS copies the sense voltage V(s1) − V(sw) to the comparator at
/// once, and neither node holds a charge (the diode has no junction
/// capacitance), so white noise there moves the instant the comparator
/// changes and its timing jitter has no finite value. Where the comparator
/// changes, S1 is on and the inductor holds its current: the sense
/// resistor's and the diode's noise moves sw alone and reaches the
/// threshold, and S1's moves s1 and sw together, which reads none of it
/// until sw is held. So charge at sw alone would leave S1's noise reaching
/// through s1, and the refusal names all three devices and both nodes. It
/// was refused before only once no mesh settled, with a remedy that could
/// not help: more shooting points.
#[test]
fn pnoise_names_noise_that_reaches_a_comparators_threshold_through_nodes_without_charge() {
    let netlist = Netlist::parse(PEAK_CURRENT_MODE_BUCK).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(200.0e-6),
            &NoAbort,
        )
        .expect("the orbit certifies");
    let refusal = engine
        .run_pnoise_from_pss_with_abort(
            &netlist,
            &[1.0e3],
            "out",
            None,
            Some("vctl"),
            0,
            &point,
            &NoAbort,
        )
        .expect_err("the jitter has no finite value")
        .to_string();
    eprintln!("{refusal}");
    let (named, rest) = refusal
        .split_once(" reaches the threshold of X1.A1 through nodes ")
        .expect("one cause, through more than one node");
    let devices = named
        .split_once("Noise from ")
        .expect("the noise's devices")
        .1
        .replace(" and ", ", ");
    let mut devices: Vec<&str> = devices.split(", ").collect();
    devices.sort_unstable();
    assert_eq!(devices, ["D1", "RSENSE", "S1"], "{refusal}");
    let nodes = rest
        .split_once(", which hold no charge")
        .expect("the nodes")
        .0
        .replace(" and ", ", ");
    let mut nodes: Vec<&str> = nodes.split(", ").collect();
    nodes.sort_unstable();
    assert_eq!(nodes, ["S1", "SW"], "{refusal}");
    for part in [
        "PNOISE cannot follow X1.A1.",
        "has no finite value",
        "Add capacitance at those nodes, or filter the signal X1.A1 compares",
    ] {
        assert!(refusal.contains(part), "{part}: {refusal}");
    }
    assert!(!refusal.contains("shooting points"), "{refusal}");
}

/// A modulator at a constant 1 MHz, its `cos` output behind its 1 Ω ROUT
/// into 1 kΩ and 1 nF. Nothing feeds its phase back, so every start phase
/// gives an orbit, and the period of the 100 kHz fundamental holds ten of
/// its turns.
const OPEN_LOOP_MODULATOR: &str = "open-loop modulator
A1 0 0 0 0 0 c 0 0 MODULATOR mark=1Meg space=500k
R1 c out 1k
C1 out 0 1n
.options timeint reltol=1e-5 abstol=1e-9
.end
";

/// The solved coordinate named `name` of an event orbit.
fn solved_coordinate(event: &super::EventPss, name: &str) -> Value {
    let index = event
        .basis
        .iter()
        .position(|candidate| {
            candidate
                .trim_start_matches(super::EVENT_BASIS_PREFIX)
                .eq_ignore_ascii_case(name)
        })
        .unwrap_or_else(|| panic!("{name} is a coordinate of {:?}", event.basis));
    event.state[index]
}

/// Event shooting carries the modulator's phase as an angle, holds the
/// start phase nothing pulls back, and closes the orbit on whole turns. The
/// load's response to `A·cos(φ₀ + 2πft)` is
/// `Re[A·e^{iφ(t)} / (1 + iω(R + ROUT)C)]`, with `φ₀` the solved phase at
/// the boundary, and the orbit is held to the deck's TIMEINT tolerance:
/// RELTOL of the output's peak and its ABSTOL.
#[test]
fn event_shooting_carries_a_modulators_phase_into_an_rc_as_its_closed_form() {
    let netlist = Netlist::parse(OPEN_LOOP_MODULATOR).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event shooting carries the modulator");
    let result = &event.analysis.result;
    let start = solved_coordinate(&event, "A1: phase");
    let boundary = event.certification.boundary_phase;
    let omega = 2.0 * std::f64::consts::PI * 1.0e6;
    let response = Complex64::new(1.0, 0.0) / Complex64::new(1.0, omega * 1001.0 * 1.0e-9);
    let closed = |time: Value| {
        let phase = start + omega * (time - boundary);
        (Complex64::from_polar(1.0, phase) * response).re
    };
    let worst = result
        .time
        .iter()
        .zip(waveform(result, "out"))
        .map(|(&time, &value)| (value - closed(time)).abs())
        .fold(0.0, Value::max);
    let peak = response.norm();
    let allowed = 1.0e-5 * peak + 1.0e-9;
    eprintln!(
        "open loop: {} points, start phase {start}, |V(out) - closed form| = {worst:e} V of \
         {allowed:e} V",
        result.time.len()
    );
    assert!(
        worst <= allowed,
        "|V(out) - closed form| = {worst:e} V, beyond the {allowed:e} V the deck's tolerance \
         allows on its {peak} V peak"
    );
}

/// The same modulator at 1.037 MHz turns 10.37 times in a period of the
/// 100 kHz fundamental: its phase never repeats there, and the refusal says
/// so by its count.
#[test]
fn a_modulator_turning_a_fraction_of_a_turn_more_than_whole_turns_is_refused_by_its_count() {
    let deck = OPEN_LOOP_MODULATOR.replace("mark=1Meg", "mark=1.037Meg");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let refusal = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect_err("a fractional turn has no orbit")
        .to_string();
    assert!(
        refusal.contains(
            "MODULATOR 'A1' turns 10.37 times in one period of the 100 kHz fundamental, so its \
             phase cannot repeat at that fundamental. Choose a fundamental whose period holds a \
             whole number of its turns."
        ),
        "{refusal}"
    );
}

/// The open-loop modulator with its AM input held at zero: no output moves
/// with the phase, which nothing pulls back, and the angle's test divides by
/// no amplitude, so the orbit is the load at rest, to the deck's ABSTOL.
#[test]
fn a_modulator_at_zero_amplitude_holds_its_phase_and_drives_nothing() {
    let deck = OPEN_LOOP_MODULATOR.replace("A1 0 0 0 0 0 c 0 0", "VAM am 0 0\nA1 0 am 0 0 0 c 0 0");
    assert!(deck.contains("VAM"), "the AM input is held at zero");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("a silent modulator has an orbit");
    let worst = waveform(&event.analysis.result, "out")
        .iter()
        .fold(0.0, |worst: Value, value| worst.max(value.abs()));
    assert!(worst <= 1.0e-9, "V(out) reaches {worst:e} V");
}

/// A modulator swept by FM between 800 kHz and 1.2 MHz at the 100 kHz
/// fundamental, its `cos` output behind ROUT into 1 kΩ alone, so that node
/// reads the phase at every accepted point:
/// `V(c) = 1000/1001·cos φ`. The frequency is `1 MHz + 200 kHz·sin ω_m t`,
/// ten turns a period, and the phase from the boundary is its integral,
/// `φ_b + 2π·(1 MHz·Δt − (200 kHz/ω_m)·Δcos ω_m t)`.
///
/// The phase follows the frequency by the trapezoid, whose step `h` misses
/// the integral by at most `h³/12·max|φ‴|`, `φ‴ = 2π·200 kHz·ω_m²·sin`. The
/// bound at each point is the sum over the steps from the boundary plus the
/// period's closure, times the node's 1000/1001, with the traversal's Newton
/// tolerance (a millionth) beside it. The closure is the angle's tolerance,
/// TOL of the peak of its unwrapped integral plus ABSTOL: the orbit's point
/// at the boundary meets the period's end only that closely. FM comes from a voltage the period starts from, so the phase's
/// row of the map is not the unit row; its multiplier is one all the same,
/// and it is held as a free phase.
#[test]
fn event_shooting_follows_a_frequency_modulated_phase_to_its_integral() {
    let deck = "fm modulator
VF fm 0 SIN(0.5 0.5 100k)
A1 fm 0 0 0 0 c 0 0 MODULATOR mark=1.2Meg space=800k
R1 c 0 1k
R2 fm y 1k
C2 y 0 1n
.end
";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let period = 10.0e-6;
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event shooting carries the swept modulator");
    let result = &event.analysis.result;
    let start = solved_coordinate(&event, "A1: phase");
    let boundary = event.certification.boundary_phase;
    let tau = std::f64::consts::TAU;
    let omega = tau * 100.0e3;
    let phase = |time: Value| {
        start
            + tau
                * (1.0e6 * (time - boundary)
                    - 200.0e3 / omega * ((omega * time).cos() - (omega * boundary).cos()))
    };
    let third = tau * 200.0e3 * omega * omega;
    // The period closes the held phase to the angle's tolerance, TOL of the
    // peak of its unwrapped integral plus ABSTOL. The phase only rises, so
    // that peak is the start plus its ten turns.
    let closure = config.tolerance * (start + 10.0 * tau) + config.abstol;
    // Each point by its time after the boundary, round the period.
    let mut points: Vec<(Value, Value)> = result
        .time
        .iter()
        .zip(waveform(result, "c"))
        .map(|(&time, &value)| ((time - boundary).rem_euclid(period), value))
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut previous, mut missed, mut worst) = (0.0, 0.0, (0.0, 0.0));
    for &(after, value) in &points {
        let h = after - previous;
        missed += h * h * h / 12.0 * third;
        previous = after;
        let allowed = 1000.0 / 1001.0 * (missed + closure) + 1.0e-6;
        let error = (value - 1000.0 / 1001.0 * phase(boundary + after).cos()).abs();
        if error / allowed > worst.0 {
            worst = (error / allowed, error);
        }
    }
    eprintln!(
        "fm: {} points, start phase {start}, worst |V(c) - closed form| = {:e} V, {} of its \
         bound, {missed:e} rad over the period",
        points.len(),
        worst.1,
        worst.0
    );
    assert!(
        worst.0 <= 1.0,
        "V(c) misses the integral by {:e} V, {} times the trapezoid's bound",
        worst.1,
        worst.0
    );
}

/// A start phase just below a whole turn, on a period that holds ten turns
/// and `η = 2e-9` rad: the model wraps its phase past zero, and the period
/// map reads the end in the start's chart, so the period moves the angle by
/// `η` and not by a turn. The deck's frequency sets `η`; the period's steps
/// add it to roundoff, an ulp of a turn for each of the traversal's steps.
#[test]
fn a_modulators_phase_is_read_across_its_wrap_in_the_chart_of_its_start() {
    let eta = 2.0e-9;
    let tau = std::f64::consts::TAU;
    let mark = 1.0e6 * (1.0 + eta / (10.0 * tau));
    let deck = OPEN_LOOP_MODULATOR.replace("mark=1Meg", &format!("mark={mark:.17e}"));
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let mut z = prepared.basis.read(image).expect("coordinates");
    let angle = prepared.basis.angles()[0].index;
    z[angle] = tau - 1.0e-9;
    let traversal = orbit.traverse(image, &z, mesh).expect("one period");
    let raw = prepared
        .basis
        .read(&traversal.end)
        .expect("the end's coordinates")[angle];
    let moved = traversal.z_end[angle] - z[angle];
    let roundoff = traversal.accepted.len() as Value * Value::EPSILON * tau;
    eprintln!(
        "wrap: start {}, stored end {raw}, read end {}, moved {moved:e} rad against {eta:e}, \
         {} turns, roundoff {roundoff:e}",
        z[angle], traversal.z_end[angle], traversal.turns[0]
    );
    assert!(raw < 1.0e-6, "the model wraps its phase past zero: {raw}");
    assert!(
        (moved - eta).abs() <= roundoff,
        "the period moves the angle by {moved:e} rad, not {eta:e}"
    );
    assert!(
        (traversal.turns[0] - 10.0).abs() <= 1.0e-9,
        "{} turns",
        traversal.turns[0]
    );
}

/// A modulator whose FM an RC filters and whose AM a sine sets, driving
/// both outputs into RC loads: the recurrence carries its phase through the
/// filtered FM at both ends of each step, and through both drives.
fn swept_quadrature_modulator() -> &'static str {
    "swept quadrature modulator
VS src 0 SIN(0.5 0.3 100k)
RF src fm 1k
CF fm 0 1n
VA am 0 SIN(1 0.2 100k 0 0 30)
A1 fm am 0 0 0 c s 0 MODULATOR mark=1.2Meg space=800k
R1 c oc 1k
C1 oc 0 1n
R2 s os 2k
C2 os 0 470p
.end
"
}

/// Central differences of relative step `h` err by their truncation
/// `c·h² + d·h⁴` and their rounding `ρ/h`. Between steps of 1e-2 and 3e-3
/// they change by 8.66676e-5 of the largest entry and between 3e-3 and 1e-3
/// by 7.61937e-6, which gives `c` = 0.952 and `d` = -0.30. From 3e-6 down to
/// 1e-7 each changes from the one before by no more than `ρ` = 7.0e-15 over
/// its step. Extrapolated from steps of 1e-3 and 5e-4 they err by at most
/// 0.30e-12/4 + 3·7.0e-12 < 2.2e-11, and the recurrence meets them to
/// 7.3e-12. A single step errs by 6.8e-10 at best,
/// where truncation and rounding balance.
#[test]
fn the_recurrence_meets_the_differenced_period_map_of_a_swept_quadrature_modulator() {
    let (miss, at) =
        extrapolated_recurrence_miss(swept_quadrature_modulator(), 100.0e3, 30.0e-6, 1.0e-3);
    eprintln!("swept modulator: |exact - extrapolated| = {miss:e} of the largest entry at {at:?}");
    assert!(
        miss <= 2.2e-11,
        "the recurrence misses the map by {miss:e} at {at:?}, beyond the differences' own \
         error"
    );
}

/// A Verilog-A VCO whose phase, in turns, is `idtmod(f0 + kv·V(ctl), 0, 1,
/// 0)` and whose output is `sin 2π·phase`, the LRM's own VCO.
#[cfg(feature = "veriloga")]
fn idtmod_vco(name: &str, modulus: &str) -> String {
    write_module(
        name,
        &format!(
            "`include \"disciplines.vams\"\n\
             module idtmod_vco(ctl, out);\n\
             inout ctl, out;\n\
             electrical ctl, out;\n\
             parameter real f0 = 1.0e6;\n\
             parameter real kv = 0.0;\n\
             real phase;\n\
             analog begin\n\
             phase = idtmod(f0 + kv * V(ctl), 0.0, {modulus}, 0.0);\n\
             V(out) <+ sin(6.283185307179586 * phase);\n\
             end\n\
             endmodule\n"
        ),
    )
}

/// The VCO `XV` at `parameters`, its control set by `control`, into 1 kΩ.
#[cfg(feature = "veriloga")]
fn idtmod_vco_deck(model: &str, control: &str, parameters: &str) -> String {
    format!(
        "idtmod vco\n{control}\nXV ctl out idtmod_vco {parameters}\nR1 out 0 1k\n\
         .va \"{model}\" idtmod_vco\n.end\n"
    )
}

/// The index of the VCO's phase among an event orbit's coordinates.
#[cfg(feature = "veriloga")]
fn idtmod_phase(event: &super::EventPss) -> usize {
    event
        .basis
        .iter()
        .position(|name| name.contains("XV: state"))
        .unwrap_or_else(|| panic!("the phase is a coordinate of {:?}", event.basis))
}

/// The traversal's Newton test of a node near 1 V: its relative tolerance of
/// the volt and its fraction of VNTOL's default microvolt.
#[cfg(feature = "veriloga")]
const TRAVERSAL_VOLT: Value = super::TRAVERSAL_RELTOL + super::TRAVERSAL_ABSTOL_FRACTION * 1.0e-6;

/// Event shooting carries an open-loop Verilog-A VCO's `idtmod` phase as an
/// angle: at a constant 1 MHz the period of the 100 kHz fundamental holds
/// ten turns, nothing pulls the start phase back, and it is held. Every
/// companion formula integrates a constant exactly, so from the boundary the
/// phase is `φ₀ + f·(t − t_b)` to the rounding its steps add, an ulp of its
/// unwrapped peak per step, and `V(out) = sin 2π·phase` meets that to 2π
/// times the rounding plus the traversal's Newton test of the node.
#[cfg(feature = "veriloga")]
#[test]
fn event_shooting_carries_an_idtmod_phase_as_its_closed_form() {
    let model = idtmod_vco("idtmod_vco_open", "1.0");
    let deck = idtmod_vco_deck(&model, "VC ctl 0 0", "f0=1Meg");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event shooting carries the idtmod phase");
    let result = &event.analysis.result;
    let start = event.state[idtmod_phase(&event)];
    let boundary = event.certification.boundary_phase;
    let tau = std::f64::consts::TAU;
    let worst = result
        .time
        .iter()
        .zip(waveform(result, "out"))
        .map(|(&time, &value)| (value - (tau * (start + 1.0e6 * (time - boundary))).sin()).abs())
        .fold(0.0, Value::max);
    let rounding = result.time.len() as Value * Value::EPSILON * (start.abs() + 11.0);
    let allowed = tau * rounding + TRAVERSAL_VOLT;
    eprintln!(
        "idtmod open loop: {} points, start phase {start}, |V(out) - closed form| = {worst:e} V \
         of {allowed:e} V",
        result.time.len()
    );
    assert!(
        (0.0..1.0).contains(&start),
        "the phase starts within its turn: {start}"
    );
    assert!(
        worst <= allowed,
        "|V(out) - closed form| = {worst:e} V, beyond the {allowed:e} V of rounding and the \
         traversal's Newton test"
    );
}

/// The same VCO at 1.037 MHz turns 10.37 times in a period of the 100 kHz
/// fundamental: its phase never repeats there, and the refusal says so by
/// its count.
#[cfg(feature = "veriloga")]
#[test]
fn an_idtmod_turning_a_fraction_of_a_turn_more_than_whole_turns_is_refused_by_its_count() {
    let model = idtmod_vco("idtmod_vco_fraction", "1.0");
    let deck = idtmod_vco_deck(&model, "VC ctl 0 0", "f0=1.037Meg");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let refusal = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect_err("a fractional turn has no orbit")
        .to_string();
    assert!(
        refusal.contains(
            "idtmod in 'XV' turns 10.37 times in one period of the 100 kHz fundamental, so its \
             phase cannot repeat at that fundamental. Choose a fundamental whose period holds a \
             whole number of its turns."
        ),
        "{refusal}"
    );
}

/// The VCO swept by its control between 800 kHz and 1.2 MHz at the 100 kHz
/// fundamental: the frequency is `1 MHz + 200 kHz·sin ω_m t`, ten turns a
/// period, and the phase from the boundary is its integral,
/// `φ_b + 1 MHz·Δt − (200 kHz/ω_m)·Δcos ω_m t` turns.
///
/// The trapezoid misses that integral by at most `h³/12·max|φ‴|` over a step
/// `h`, with `φ‴ = 200 kHz·ω_m²·sin`; the period's first step starts the
/// integration again by backward Euler, which misses it by `h²/2·max|φ″|`,
/// `φ″ = 200 kHz·ω_m·cos`. The bound at each point is the sum over the steps
/// from the boundary plus the period's closure, TOL of the peak of the
/// unwrapped integral plus ABSTOL, times 2π, with the traversal's Newton
/// test of the node beside it.
#[cfg(feature = "veriloga")]
#[test]
fn event_shooting_follows_a_frequency_modulated_idtmod_phase_to_its_integral() {
    let model = idtmod_vco("idtmod_vco_fm", "1.0");
    let deck = idtmod_vco_deck(&model, "VC ctl 0 SIN(0.5 0.5 100k)", "f0=800k kv=400k");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let period = 10.0e-6;
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event shooting carries the swept phase");
    let result = &event.analysis.result;
    let start = event.state[idtmod_phase(&event)];
    let boundary = event.certification.boundary_phase;
    let tau = std::f64::consts::TAU;
    let omega = tau * 100.0e3;
    let phase = |time: Value| {
        start + 1.0e6 * (time - boundary)
            - 200.0e3 / omega * ((omega * time).cos() - (omega * boundary).cos())
    };
    let (second, third) = (200.0e3 * omega, 200.0e3 * omega * omega);
    let closure = config.tolerance * (start + 10.0) + config.abstol;
    let mut points: Vec<(Value, Value)> = result
        .time
        .iter()
        .zip(waveform(result, "out"))
        .map(|(&time, &value)| ((time - boundary).rem_euclid(period), value))
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut previous, mut missed, mut worst) = (0.0, 0.0, (0.0, 0.0));
    for (index, &(after, value)) in points.iter().enumerate() {
        let h = after - previous;
        missed += if index == 1 {
            h * h / 2.0 * second
        } else {
            h * h * h / 12.0 * third
        };
        previous = after;
        let allowed = tau * (missed + closure) + TRAVERSAL_VOLT;
        let error = (value - (tau * phase(boundary + after)).sin()).abs();
        if error / allowed > worst.0 {
            worst = (error / allowed, error);
        }
    }
    eprintln!(
        "idtmod fm: {} points, start phase {start}, worst |V(out) - closed form| = {:e} V, {} of \
         its bound, {missed:e} turns over the period",
        points.len(),
        worst.1,
        worst.0
    );
    assert!(
        worst.0 <= 1.0,
        "V(out) misses the integral by {:e} V, {} times its bound",
        worst.1,
        worst.0
    );
}

/// A start phase just below a whole turn, on a period that holds ten turns
/// and `η = 2e-9` turn: the runtime wraps its phase past zero, and the
/// period map reads the end as the start plus the integral's exact advance
/// less the ten turns, so the period moves the angle by `η` and not by a
/// turn. The frequency sets `η`; the steps add it to an ulp of the
/// unwrapped peak each.
#[cfg(feature = "veriloga")]
#[test]
fn an_idtmod_phase_is_read_across_its_wrap_in_the_chart_of_its_start() {
    let eta = 2.0e-9;
    let model = idtmod_vco("idtmod_vco_wrap", "1.0");
    let frequency = 1.0e6 * (1.0 + eta / 10.0);
    let deck = idtmod_vco_deck(&model, "VC ctl 0 0", &format!("f0={frequency:.17e}"));
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let prepared = engine
        .prepare_event_orbit(&netlist, None, &config, None, &NoAbort)
        .expect("the orbit stabilizes");
    let orbit = prepared.orbit(&netlist, &config, &NoAbort);
    let (image, mesh) = (&prepared.image, &prepared.mesh);
    let mut z = prepared.basis.read(image).expect("coordinates");
    let angle = prepared.basis.angles()[0];
    assert_eq!(
        angle.turns, 10.0,
        "the stabilization counts ten turns a period"
    );
    z[angle.index] = 1.0 - 1.0e-9;
    let traversal = orbit.traverse(image, &z, mesh).expect("one period");
    let raw = prepared
        .basis
        .read(&traversal.end)
        .expect("the end's coordinates")[angle.index];
    let moved = traversal.z_end[angle.index] - z[angle.index];
    let roundoff = traversal.accepted.len() as Value * Value::EPSILON * 11.0;
    eprintln!(
        "idtmod wrap: start {}, stored end {raw}, read end {}, moved {moved:e} against {eta:e}, \
         {} turns, roundoff {roundoff:e}",
        z[angle.index], traversal.z_end[angle.index], traversal.turns[0]
    );
    assert!(raw < 1.0e-6, "the runtime wraps its phase past zero: {raw}");
    assert!(
        (moved - eta).abs() <= roundoff,
        "the period moves the angle by {moved:e}, not {eta:e}"
    );
    assert!(
        (traversal.turns[0] - 10.0 - eta).abs() <= roundoff,
        "{} turns",
        traversal.turns[0]
    );
}

/// A VCO whose control a step at the start charges through 100 µs, and
/// still charges at the end of a 20 µs stabilization: with `kv` of 2 MHz/V its count rises by 1.6 turns from one
/// 10 µs period to the next, so the count had not settled, and the refusal
/// gives both counts. Each lies between the counts of the stabilization's
/// first period and of the period after it ends: `f0·T + kv·∫V`, with
/// `V = 1 − e^(−t/τ)`.
#[cfg(feature = "veriloga")]
#[test]
fn an_idtmod_whose_turns_had_not_settled_is_refused_with_both_counts() {
    let model = idtmod_vco("idtmod_vco_unsettled", "1.0");
    let deck = idtmod_vco_deck(
        &model,
        "VS s 0 PWL(0 0 1n 1)\nRS s ctl 1k\nCS ctl 0 100n",
        "f0=1Meg kv=2Meg",
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let refusal = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect_err("an unsettled count has no orbit yet")
        .to_string();
    let (head, tail) = (
        "idtmod in 'XV' turned ",
        " times in the last, so its turn count had not settled. Raise the stabilization time \
         (tstab), or choose a fundamental whose period holds a whole number of its turns.",
    );
    let middle = " times in the second-last period of the 100 kHz fundamental and ";
    let sentence = refusal
        .find(head)
        .map(|at| &refusal[at + head.len()..])
        .and_then(|rest| rest.find(tail).map(|end| &rest[..end]))
        .unwrap_or_else(|| panic!("{refusal}"));
    let (earlier, last) = sentence
        .split_once(middle)
        .unwrap_or_else(|| panic!("{refusal}"));
    let (earlier, last): (Value, Value) = (
        earlier.parse().expect("a count"),
        last.parse().expect("a count"),
    );
    let (period, tau) = (10.0e-6, 100.0e-6);
    let count = |from: Value| {
        1.0e6 * period
            + 2.0e6 * (period - tau * ((-from / tau).exp() - (-(from + period) / tau).exp()))
    };
    eprintln!("idtmod unsettled: {earlier} then {last}; {refusal}");
    assert!(last > earlier, "{refusal}");
    for turns in [earlier, last] {
        assert!(
            turns >= count(0.0).floor() && turns <= count(20.0e-6).ceil(),
            "{turns} turns lies outside [{}, {}]",
            count(0.0),
            count(20.0e-6)
        );
    }
}

/// An `idtmod` whose modulus reads a node voltage is refused before the
/// orbit is laid out: its turns per period need a modulus fixed for the
/// whole analysis.
#[cfg(feature = "veriloga")]
#[test]
fn an_idtmod_whose_modulus_reads_a_voltage_is_refused_by_name() {
    let model = idtmod_vco("idtmod_vco_moving_modulus", "1.0 + 0.1 * V(ctl)");
    let deck = idtmod_vco_deck(&model, "VC ctl 0 0", "f0=1Meg");
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::new(100.0e3).with_tstab(20.0e-6);
    let refusal = engine
        .run_pss(&netlist, config)
        .map(drop)
        .expect_err("a moving modulus is refused")
        .to_string();
    assert!(
        refusal.contains(
            "PSS cannot find a steady state with idtmod in 'XV' (module 'idtmod_vco'): its \
             modulus or offset reads more than constants and parameters"
        ),
        "{refusal}"
    );
}

/// The first rising zero crossing of `values` from a step that starts in
/// `[from, from + period)`, by linear interpolation.
#[cfg(feature = "veriloga")]
fn rising_zero(time: &[Value], values: &[Value], from: Value, period: Value) -> Value {
    time.windows(2)
        .zip(values.windows(2))
        .find(|(t, v)| t[0] >= from && t[0] < from + period && v[0] <= 0.0 && v[1] > 0.0)
        .map(|(t, v)| t[0] + (t[1] - t[0]) * -v[0] / (v[1] - v[0]))
        .unwrap_or_else(|| panic!("a rising zero crossing after {from:e} s"))
}

/// The trapezoid mean of `values` over `[from, from + period]`.
#[cfg(feature = "veriloga")]
fn trapezoid_mean(time: &[Value], values: &[Value], from: Value, period: Value) -> Value {
    let to = from + period;
    let at = |instant: Value| {
        let after = time.partition_point(|&t| t < instant).min(time.len() - 1);
        let before = after.saturating_sub(1);
        if time[after] == time[before] {
            return values[after];
        }
        values[before]
            + (values[after] - values[before]) * (instant - time[before])
                / (time[after] - time[before])
    };
    let mut points: Vec<(Value, Value)> = vec![(from, at(from))];
    points.extend(
        time.iter()
            .zip(values)
            .filter(|(t, _)| **t > from && **t < to)
            .map(|(&t, &v)| (t, v)),
    );
    points.push((to, at(to)));
    points
        .windows(2)
        .map(|pair| 0.5 * (pair[0].1 + pair[1].1) * (pair[1].0 - pair[0].0))
        .sum::<Value>()
        / period
}

/// A phase-locked loop: a multiplier compares the VCO with a 100 kHz sine,
/// and an RC filters the product into the VCO's control, `f = 95 kHz +
/// 20 kHz/V·V(ctl)`. Locked, the phase advances one whole turn a period, so
/// the trapezoid mean of the control over the period is `(f_ref − f0)/kv =
/// 0.25 V`, to the angle's closure over `kv·T`: TOL of its unwrapped peak,
/// at most two turns, plus ABSTOL. The capacitor's charge balances over the
/// period too: the filter's current has zero mean, so the product's mean is
/// the control's, to `C·R/T` times the closure of the capacitor's voltage.
/// Eighty periods of transient settle on the orbit to the change halving
/// their step made, their last period's motion, and the orbit's closure,
/// which moves the VCO's lag behind the reference by the angle's closure
/// over the frequency.
#[cfg(feature = "veriloga")]
#[test]
fn an_idtmod_vco_locks_where_its_phase_advances_one_turn_a_period() {
    let model = idtmod_vco("idtmod_vco_pll", "1.0");
    let deck = format!(
        "idtmod pll\n\
         VREF ref 0 SIN(0 1 100k)\n\
         B1 pd 0 V=V(ref)*V(vco)\n\
         RL pd ctl 10k\n\
         CL ctl 0 2n\n\
         XV ctl vco idtmod_vco f0=95k kv=20k\n\
         .va \"{model}\" idtmod_vco\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let period = 10.0e-6;
    let config = PssConfig::new(100.0e3).with_tstab(600.0e-6);
    let event = engine
        .run_event_pss(&netlist, None, &config, None, &NoAbort)
        .expect("event shooting locks the loop");
    let result = &event.analysis.result;
    let t0 = result.time[0];
    let lag_of = |time: &[Value], reference: &[Value], vco: &[Value], from: Value| {
        let lag = (rising_zero(time, vco, from, period)
            - rising_zero(time, reference, from, period))
        .rem_euclid(period);
        if lag > period / 2.0 {
            lag - period
        } else {
            lag
        }
    };
    let (ctl, pd) = (waveform(result, "ctl"), waveform(result, "pd"));
    let control = trapezoid_mean(&result.time, ctl, t0, period);
    let product = trapezoid_mean(&result.time, pd, t0, period);
    let lag = lag_of(
        &result.time,
        waveform(result, "ref"),
        waveform(result, "vco"),
        t0,
    );
    let turn_closure = config.tolerance * 2.0 + config.abstol;
    let mean_closure = turn_closure / (20.0e3 * period);
    let control_peak = ctl
        .iter()
        .fold(0.0, |peak: Value, value| peak.max(value.abs()));
    let charge_closure = 2.0e-9 * 10.0e3 / period * (config.tolerance * control_peak + 1.0e-6);
    eprintln!(
        "idtmod pll: {} points, mean control {control:.12} V (closure {mean_closure:e}), mean \
         product {product:.12} V (closure {charge_closure:e}), lag {lag:.9e} s",
        result.time.len()
    );
    assert!(
        (control - 0.25).abs() <= mean_closure,
        "the mean control {control} V is not 0.25 V to {mean_closure:e}"
    );
    assert!(
        (product - control).abs() <= charge_closure,
        "the mean product {product} V is not the mean control {control} V to {charge_closure:e}"
    );
    let settled = |step: Value| {
        let tran = engine
            .run_tran(&netlist, 80.0 * period, step)
            .expect("the transient runs");
        let node = |name: &str| {
            tran.node_index_named(name)
                .and_then(|node| tran.try_voltage_waveform(node))
                .unwrap_or_else(|| panic!("V({name}) is kept"))
        };
        let (reference, vco, ctl) = (node("ref"), node("vco"), node("ctl"));
        // The reference rises at whole periods, so its crossing is sought
        // half a period either side of one.
        let at = |k: Value| {
            (
                lag_of(&tran.time, reference, vco, (k - 0.5) * period),
                trapezoid_mean(&tran.time, ctl, k * period, period),
            )
        };
        (at(79.0), at(78.0))
    };
    let ((coarse, _), (fine, earlier)) = (settled(20.0e-9), settled(10.0e-9));
    eprintln!(
        "idtmod pll transient: lag {:.9e} s at 20 ns, {:.9e} s at 10 ns, {:.9e} s a period \
         earlier; mean control {:.12} V, {:.12} V, {:.12} V",
        coarse.0, fine.0, earlier.0, coarse.1, fine.1, earlier.1
    );
    for (quantity, orbit, coarse, fine, earlier, closure) in [
        (
            "lag",
            lag,
            coarse.0,
            fine.0,
            earlier.0,
            turn_closure / 100.0e3,
        ),
        (
            "mean control",
            control,
            coarse.1,
            fine.1,
            earlier.1,
            mean_closure,
        ),
    ] {
        let bound = (coarse - fine).abs() + (fine - earlier).abs() + closure;
        assert!(
            (orbit - fine).abs() <= bound,
            "the {quantity} is {orbit:.9e} over the PSS period and {fine:.9e} over the \
             transient's ({coarse:.9e} at twice the step): {:e} apart, more than {bound:e}",
            (orbit - fine).abs()
        );
    }
}
