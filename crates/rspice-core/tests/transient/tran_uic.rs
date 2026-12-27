//! `.TRAN ... UIC`: skip the operating point and integrate from user
//! initial conditions, ngspice-style. Without `UIC` the same `.IC` card
//! instead constrains the bias solution that starts the transient.

use rspice_core::NoAbort;
use rspice_core::config::ExpressionDialect;
use rspice_core::engine::{
    ConvergenceConfig, Engine, SimulationConfig, SpiceDialect, TransientStartupMode,
};
use rspice_core::netlist::{AnalysisCommand, Netlist, NetlistParseOptions};
use rspice_core::numerics::integration::IntegrationMethod;

fn out_waveform(deck: &str) -> (Vec<f64>, Vec<f64>) {
    out_waveform_with_config(deck, SimulationConfig::default())
}

fn out_waveform_with_config(deck: &str, config: SimulationConfig) -> (Vec<f64>, Vec<f64>) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(config);
    let result = engine
        .run_tran(&netlist, 5e-3, 1e-5)
        .expect("transient solves");
    let out_idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out node present");
    (result.time.clone(), result.voltages[out_idx].clone())
}

const RC_DECK_UIC: &str = "\
* rc charge from zero (uic)
v1 in 0 dc 5
r1 in out 1k
c1 out 0 1u
.tran 10u 5m uic
.end
";

const RC_DECK_OP: &str = "\
* rc at operating point
v1 in 0 dc 5
r1 in out 1k
c1 out 0 1u
.tran 10u 5m
.end
";

#[test]
fn femtofarad_storage_has_no_numerical_leakage_including_after_resume() {
    use TransientStartupMode::{OperatingPoint, Uic};
    let engine = Engine::new(SimulationConfig::default());
    for (elements, startup, initial, slope) in [
        ("C1 out 0 1f IC=1", Uic, 1., 0.),
        ("C1 out 0 1f IC=1\nI1 0 out 1f", Uic, 1., 1.),
        (
            "V1 in 0 1\nC1 in out 1f\nC2 out 0 1f",
            OperatingPoint,
            0.5,
            0.,
        ),
        (
            "V1 in 0 3\nC1 in a 1f\nC2 a out 1f\nC3 out 0 1f",
            OperatingPoint,
            1.,
            0.,
        ),
    ] {
        let deck = Netlist::parse(&format!("Charge storage\n{elements}\n.end\n")).unwrap();
        let (full, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &deck,
                1.,
                0.01,
                startup,
                &[0.5],
                &NoAbort,
            )
            .unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &scheduled[0].checkpoint, 1., 0.01, &NoAbort)
            .unwrap();
        for run in [&full, &resumed] {
            assert_eq!(run.time.last(), Some(&1.));
            let out = run.try_voltage_waveform_named("out").unwrap();
            for (&t, &v) in run.time.iter().zip(out.iter()) {
                assert!(
                    (v - (initial + slope * t)).abs() < 1e-7,
                    "{elements}, {t}: {v}"
                );
            }
        }
    }
}

#[test]
fn explicit_shunt_still_discharges_storage() {
    let deck =
        Netlist::parse("Physical leakage\nC1 out 0 1f IC=1\n.options RSHUNT=1e15\n.end\n").unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_tran_with_startup_mode_and_abort(&deck, 1., 0.001, TransientStartupMode::Uic, &NoAbort)
        .unwrap();
    let out = result.try_voltage_waveform_named("out").unwrap();
    assert!((out.last().unwrap() - (-1.0_f64).exp()).abs() < 1e-4);
}

#[test]
fn uic_keyword_parses() {
    let netlist = Netlist::parse(RC_DECK_UIC).expect("deck parses");
    assert!(
        netlist
            .analyses
            .iter()
            .any(|a| matches!(a, AnalysisCommand::Tran { uic: true, .. })),
        "UIC keyword must reach the analysis command"
    );
    let plain = Netlist::parse(RC_DECK_OP).expect("deck parses");
    assert!(
        plain
            .analyses
            .iter()
            .any(|a| matches!(a, AnalysisCommand::Tran { uic: false, .. })),
        "without the keyword the flag stays clear"
    );
}

#[test]
fn uic_starts_from_zero_and_charges() {
    let (time, v_out) = out_waveform(RC_DECK_UIC);
    assert!(
        v_out[0].abs() < 1e-6,
        "UIC must start the capacitor at 0 V (no operating point), got {}",
        v_out[0]
    );
    // tau = 1 ms: at t = 5 ms the capacitor sits at 5*(1 - e^-5) = 4.966 V.
    let v_end = *v_out.last().unwrap();
    let expected = 5.0 * (1.0 - (-5.0_f64).exp());
    assert!(
        (v_end - expected).abs() < 0.05,
        "RC charge from zero: expected ~{expected:.3} V at t=5ms, got {v_end:.3}"
    );
    // And the trajectory matches the analytic charge curve mid-way.
    let mid_idx = time.iter().position(|&t| t >= 1e-3).unwrap();
    let expected_mid = 5.0 * (1.0 - (-time[mid_idx] / 1e-3).exp());
    assert!(
        (v_out[mid_idx] - expected_mid).abs() < 0.05,
        "at t={:.3e}: expected {expected_mid:.3} V, got {:.3}",
        time[mid_idx],
        v_out[mid_idx]
    );
}

#[test]
fn uic_first_accepted_rc_point_contains_the_integrated_state() {
    let netlist = Netlist::parse(
        "first UIC RC step\n\
         v0 1 0 dc 1\n\
         r1 1 2 1k\n\
         c1 2 0 1u\n\
         .tran 100u 10m uic\n\
         .print tran all\n\
         .control\n\
         tran 100u 10m uic\n\
         plot v(2)\n\
         .endc\n\
         .end\n",
    )
    .expect("deck parses");
    let result = Engine::new(SimulationConfig {
        max_iterations: SimulationConfig::default().max_iterations.max(1200),
        convergence_config: ConvergenceConfig::robust(),
        integration_method: IntegrationMethod::Trapezoidal,
        min_timestep: 1e-12,
        spice_dialect: SpiceDialect::Ngspice,
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 10e-3, 100e-6)
    .expect("transient solves");
    let out = result
        .try_voltage_waveform_named("2")
        .expect("node 2 waveform exists");
    let first = result
        .time
        .iter()
        .position(|time| *time > 0.0)
        .expect("positive-time result point exists");
    let dt = result.time[first];
    let expected_backward_euler = dt / (1e-3 + dt);
    assert!(
        (out[first] - expected_backward_euler).abs() <= 1e-9,
        "at first accepted t={dt:e}, expected {expected_backward_euler:e}, got {:e}",
        out[first]
    );
}

#[test]
fn without_uic_the_operating_point_applies() {
    let (_, v_out) = out_waveform(RC_DECK_OP);
    assert!(
        (v_out[0] - 5.0).abs() < 1e-6,
        "without UIC the transient starts at the DC operating point, got {}",
        v_out[0]
    );
}

#[test]
fn uic_honors_element_ic_value() {
    let deck = "\
* element IC under uic
v1 in 0 dc 5
r1 in out 1k
c1 out 0 1u ic=2
.tran 10u 1m uic
.end
";
    let (_, v_out) = out_waveform(deck);
    assert!(
        (v_out[0] - 2.0).abs() < 0.01,
        "IC=2 must seed the capacitor under UIC, got {}",
        v_out[0]
    );
}

#[test]
fn xyce_without_uic_honors_capacitor_ic_value() {
    let deck = "\
* Xyce capacitor IC without uic
r1 out 0 1k
c1 out 0 1u ic=1
.tran 10u 1m
.end
";
    let (_, v_out) = out_waveform_with_config(
        deck,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce),
    );
    assert!(
        (v_out[0] - 1.0).abs() < 0.01,
        "Xyce dialect should seed capacitor IC=1 without UIC, got {}",
        v_out[0]
    );
}

#[test]
fn default_dialect_without_uic_uses_operating_point_over_capacitor_ic() {
    let deck = "\
* ngspice-style capacitor IC without uic
r1 out 0 1k
c1 out 0 1u ic=1
.tran 10u 1m
.end
";
    let (_, v_out) = out_waveform(deck);
    assert!(
        v_out[0].abs() < 0.01,
        "default dialect should keep the operating-point startup without UIC, got {}",
        v_out[0]
    );
}

#[test]
fn uic_honors_dot_ic_node_voltage() {
    let deck = "\
* .ic node voltage under uic
v1 in 0 dc 5
r1 in out 1k
c1 out 0 1u
.ic v(out)=3
.tran 10u 1m uic
.end
";
    let (_, v_out) = out_waveform(deck);
    assert!(
        (v_out[0] - 3.0).abs() < 0.01,
        ".ic v(out)=3 must seed the node under UIC, got {}",
        v_out[0]
    );
}

#[test]
fn without_uic_dot_ic_constrains_the_bias_solution() {
    // ngspice forces the `.ic` node voltages during the bias solution that
    // starts an ordinary `.tran`, then releases them. V(n1) discriminates the
    // three candidate semantics: 1.0 V is the clamped bias solution, 2.0 V is
    // a post-solve overlay onto an unconstrained solve, 0.0 V is UIC.
    let deck = "\
IC clamp scope discriminator
V1 in 0 DC 2
R1 in n1 1k
R2 n1 n2 1k
C1 n2 0 1n
.ic v(n2)=0
.tran 1u 5u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 5e-6, 1e-6)
        .expect("IC-constrained transient solves");
    let n1 = result
        .try_voltage_waveform_named("n1")
        .expect("n1 waveform exists")[0];
    let n2 = result
        .try_voltage_waveform_named("n2")
        .expect("n2 waveform exists")[0];
    assert_eq!(n2.to_bits(), 0.0f64.to_bits());
    assert!(
        (n1 - 1.0).abs() <= 1e-9,
        ".ic v(n2)=0 must constrain the t=0 bias solution (ngspice-46 reports V(n1)=1), got {n1}"
    );
}

#[test]
fn without_uic_an_ideal_source_outvotes_dot_ic() {
    // A clamped node keeps the branch equations that pass through it, so an
    // ideal source still owns the node and the clamp only shows up as the
    // current it takes to hold it. ngspice-46 reports in=2, n1=1 and
    // v1#branch=-1.5e10 for this deck.
    let deck = "\
IC clamp on a source-driven node
V1 in 0 DC 2
R1 in n1 1k
R2 n1 0 1k
.ic v(in)=0.5
.tran 1u 5u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 5e-6, 1e-6)
        .expect("outvoted IC transient solves");
    let node = |name: &str| {
        result
            .try_voltage_waveform_named(name)
            .unwrap_or_else(|| panic!("{name} waveform exists"))[0]
    };
    assert!(
        (node("in") - 2.0).abs() <= 1e-9,
        "V1 owns node in; .ic must not overwrite it, got {}",
        node("in")
    );
    assert!(
        (node("n1") - 1.0).abs() <= 1e-9,
        "the rest of the t=0 solution must stay consistent, got {}",
        node("n1")
    );
    let branch = result
        .try_branch_current_waveform_named("v1")
        .expect("v1 branch current waveform exists")[0];
    assert!(
        (branch + 1.5e10).abs() <= 1.0,
        "the clamp current the source takes must reach the branch, got {branch}"
    );
}

#[test]
fn without_uic_dot_ic_holds_a_vdmos_gate_off_under_a_high_drain_supply() {
    // A gate-charge bench: the gate driven only by a current source and a
    // clamp that the `.ic` holds 10 V reverse, the drain at 50 V through a
    // load. The VDMOS's series drain resistor puts a private node behind the
    // drain, which the bias solution must bring up to the supply with the
    // gate held. QSPICE and ngspice-46 run the deck from V(g)=0; QSPICE puts
    // the gate at 3.5325 V when the drain has fallen to half the supply
    // (ngspice-46: 3.5282 V), 3 mV of it across the card's RG = 3 Ω at the
    // 1 mA drive (3.5295 V with RG = 0). Both reach 10 V after 22.150 nC at
    // RELTOL=1e-5 and 22.151 nC at 1e-7. At the default 1e-3 both accept plateau
    // iterates whose stored gate charge runs about 75 pC ahead of the charge
    // the drive delivered, and read 22.077 nC.
    let deck = "\
Gate charge n
.model XFET530 VDMOS(Rg=3 Vto=3.2 Rd=40m Rs=25m Rb=50m Kp=8 Lambda=0.01 Cgdmax=1.1n Cgdmin=50p Cgs=700p Cjo=450p Is=10p Vds=100 Qg=26n)
IG 0 g PULSE(0 1m 0 52n 52n 520u 1.04m)
VDD vdd 0 DC 50
RL vdd d 50
DCL g gcl DCLAMP
VCL gcl 0 DC 10
.model DCLAMP D(IS=1e-14)
.ic V(g)=0
M1 d g 0 XFET530
.tran 26n 52u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 52e-6, 26e-9)
        .expect("the IC-held gate-charge transient solves");
    let gate = result.try_voltage_waveform_named("g").expect("g waveform");
    let drain = result.try_voltage_waveform_named("d").expect("d waveform");
    assert!(
        gate[0].abs() <= 1e-9,
        "the gate starts at its .ic, got {}",
        gate[0]
    );
    assert!(
        (drain[0] - 50.0).abs() <= 1e-3,
        "the drain starts at the supply, got {}",
        drain[0]
    );
    // Where `values` first crosses `level`, interpolated: (index, fraction).
    let crossing = |values: &[f64], level: f64| {
        let k = (1..values.len())
            .find(|&k| (values[k - 1] - level) * (values[k] - level) <= 0.0)
            .expect("the waveform crosses the level");
        (k, (level - values[k - 1]) / (values[k] - values[k - 1]))
    };
    let (k, f) = crossing(drain, 25.0);
    let plateau = gate[k - 1] + f * (gate[k] - gate[k - 1]);
    assert!(
        (plateau - 3.5325).abs() <= 1e-3,
        "the Miller plateau sits within 1 mV of QSPICE's 3.5325 V, got {plateau}"
    );
    let (k, f) = crossing(gate, 10.0 - 1e-3);
    let time = result.time[k - 1] + f * (result.time[k] - result.time[k - 1]);
    // The drive's charge: 1 mA after a 52 ns ramp.
    let charge = 1e-3 * (time - 26e-9);
    assert!(
        (charge / 22.151e-9 - 1.0).abs() <= 0.002,
        "the gate reaches 10 V within 0.2% of QSPICE's converged 22.151 nC, got {charge:e}"
    );
}

/// A high-side transistor whose source or emitter an `.ic` holds at hundreds of
/// volts, as the output of a power converter: its gate or base, driven from a
/// supply that stands on that node, and the nodes inside it have as far to go.
/// Off, it passes nothing, so the output leaves the held value as its capacitor
/// and load say.
#[test]
fn an_initial_condition_at_hundreds_of_volts_holds_under_a_switched_off_transistor() {
    for (transistor, model) in [
        (
            "M1 b g s HV",
            "VDMOS(VTO=4 KP=20 RG=1.5 RD=80m RS=10m RB=20m)",
        ),
        ("M1 b g s s HV", "NMOS(VTO=2 KP=1)"),
        ("Q1 b g s HV", "NPN(IS=1e-15)"),
    ] {
        for held in [100.0, 200.0, 390.0, 2000.0] {
            let deck = format!(
                "output held at its start voltage\nVB b 0 {supply}\n{transistor}\nVG g s 0\n\
                 .model HV {model}\nCO s 0 1u\nRO s 0 50\n.ic v(s)={held}\n.tran 50n 1u\n.end\n",
                supply = held + 10.0,
            );
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let result = Engine::new(SimulationConfig::default())
                .run_tran(&netlist, 1e-6, 50e-9)
                .unwrap_or_else(|error| panic!("{transistor} at {held} V: {error}"));
            let at = |node: &str| result.try_voltage_waveform_named(node).expect(node);
            let (output, gate) = (at("s"), at("g"));
            // The clamp holds to the solver's own voltage tolerance.
            assert!((output[0] - held).abs() <= 1e-3 * held);
            assert!((gate[0] - output[0]).abs() <= 1e-9 * held);
            let decayed = held * (-1.0_f64 / 50.0).exp();
            let last = output[output.len() - 1];
            assert!(
                (last - decayed).abs() <= 1e-3 * held,
                "{transistor} at {held} V: {last} V after 1 us, {decayed} V by the capacitor and load"
            );
        }
    }
}

#[test]
fn uic_resistor_current_starts_from_its_terminal_voltages() {
    // A control allocates a branch for the first resistor. Link
    // conditioning allocates one for the second without a reader. The
    // equivalent G and B conductances have a zero-volt lead meter.
    for (link, gain) in [
        ("R1 z x 1k M=2\nBaux out 0 V={1k*I(R1)}", -2e-3),
        ("R1 x z 100u", 1e4),
        ("G1 x z z x 1m\nBaux out 0 V=I(G1)", -1e-3),
        ("B1 x z I={1e4*V(x,z)}\nBaux out 0 V=I(B1)", 1e4),
    ] {
        let name = &link[..2];
        let deck = Netlist::parse(&format!(
            "initial current\nCx x 0 1u IC=1\nCz z 0 1u\n.ic V(z)=.25\n{link}\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        assert!(
            engine
                .build_circuit(&deck)
                .unwrap()
                .get_branch_by_name(name)
                .is_some()
        );
        let result = engine
            .run_tran_with_startup_mode_and_abort(
                &deck,
                1e-9,
                1e-10,
                TransientStartupMode::Uic,
                &NoAbort,
            )
            .unwrap();
        let i = result.try_branch_current_waveform_named(name).unwrap();
        let x = result.try_voltage_waveform_named("x").unwrap();
        let z = result.try_voltage_waveform_named("z").unwrap();
        assert_eq!((result.time[0], x[0], z[0]), (0., 1., 0.25));
        assert!(result.time[1] > 0.);
        for k in 0..=1 {
            assert!(
                (i[k] - (x[k] - z[k]) * gain).abs() <= 1e-12 * gain.abs(),
                "{link} at {}: {}",
                result.time[k],
                i[k]
            );
        }
    }
}

#[test]
fn uic_currents_handle_overflow_before_reporting_the_initial_state() {
    let engine = Engine::default();
    let run = |link: &str| {
        let deck = Netlist::parse(&format!(
            "UIC range\n{link}\nRz z 0 1k\n.ic V(x)=1e308 V(z)=-1e308\n.end"
        ))
        .unwrap();
        engine.run_tran_with_startup_mode_and_abort(
            &deck,
            1e-9,
            1e-10,
            TransientStartupMode::Uic,
            &NoAbort,
        )
    };
    let trace = run("R1 x z 1e100").unwrap();
    let initial = trace.try_branch_current_waveform_named("R1").unwrap()[0];
    assert!((initial / 2e208 - 1.).abs() < 1e-15);
    for link in ["R1 x z 1m", "G1 x z x z 1k\nBaux out 0 V=I(G1)"] {
        let error = run(link).unwrap_err();
        assert!(
            matches!(error, rspice_core::SimulationError::Circuit(ref message)
            if message.contains("UIC current") && message.contains(&link[..2])),
            "{error}"
        );
    }
}

#[test]
fn uic_checkpoint_preserves_the_pre_source_current_only_at_zero() {
    let engine = Engine::default();
    let deck =
        Netlist::parse("UIC seam\nI1 0 x PWL(0 1m 20n 2m)\nR1 x 0 1k\nC1 x 0 1u IC=.5\n.end")
            .unwrap();
    let (full, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            1e-9,
            1e-10,
            TransientStartupMode::Uic,
            &[0., 5e-10],
            &NoAbort,
        )
        .unwrap();
    let drive = full.try_branch_current_waveform_named("I1").unwrap();
    assert_eq!(drive[0], 0.);
    assert!(drive[1] >= 1e-3);
    for point in scheduled {
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &point.checkpoint, 1e-9, 1e-10, &NoAbort)
            .unwrap();
        let offset = full
            .time
            .iter()
            .position(|&t| t == point.checkpoint.time)
            .unwrap();
        assert_eq!(resumed.time, full.time[offset..]);
        assert_eq!(
            resumed.try_branch_current_waveform_named("I1").unwrap(),
            &drive[offset..]
        );
    }
}

#[test]
fn xyce_capacitor_ic_retains_its_bias_current_at_a_zero_time_checkpoint() {
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        ..SimulationConfig::default()
    });
    let deck = Netlist::parse("IC bias\nI1 0 x 1m\nR1 x 0 1k\nC1 x 0 1u IC=.5\n.end").unwrap();
    let (full, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            1e-9,
            1e-10,
            TransientStartupMode::OperatingPoint,
            &[0., 5e-10],
            &NoAbort,
        )
        .unwrap();
    let plate = full.try_branch_current_waveform_named("C1").unwrap();
    assert!((plate[0] - 5e-4).abs() < 1e-15);
    for point in scheduled {
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &point.checkpoint, 1e-9, 1e-10, &NoAbort)
            .unwrap();
        let offset = full
            .time
            .iter()
            .position(|&t| t == point.checkpoint.time)
            .unwrap();
        assert_eq!(
            resumed.try_branch_current_waveform_named("C1").unwrap(),
            &plate[offset..]
        );
    }
}

#[test]
fn uic_honors_inductor_ic_branch_current() {
    let deck = "\
* inductor IC under uic
i1 in 0 10
r1 in mid 3
r2 mid 0 3
l1 mid 0 1 ic=2
.tran 10m 20m uic
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_tran(&netlist, 20e-3, 10e-3)
        .expect("transient solves");
    let initial = result
        .try_branch_current_waveform_named("l1")
        .and_then(|waveform| waveform.first().copied())
        .expect("inductor branch current waveform exists");

    assert!(
        (initial - 2.0).abs() < 1e-12,
        "inductor IC=2 must seed the branch current under UIC, got {initial}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn xyce_inductor_ic_cannot_fall_back_to_an_unconstrained_dc_solution() {
    // Xyce 7.10 refuses both decks: the imposed currents cannot satisfy KCL.
    // Exercise both the configured numerical floor and the unregularized
    // solve, which used to accept different incorrect recovery paths.
    for dialect in [SpiceDialect::Xyce, SpiceDialect::BestAvailable] {
        for floor in [0.0, 1e-15] {
            let mut config = SimulationConfig::default().with_spice_dialect(dialect);
            config.convergence_config.gmin_target = floor;
            let engine = Engine::new(config);
            for load in [
                "R1 out winding 10\nL1 winding 0 5n IC=-.0002\n",
                "L1 out 0 5n IC=.0005\nD1 out 0 diode\n.model diode D(IS=1e-14)\n",
            ] {
                let deck = Netlist::parse(&format!(
                    "Inconsistent winding current\nI1 0 out .00025\n{load}.options GMIN=0\n.end\n"
                ))
                .unwrap();
                let result = engine.run_tran_with_startup_mode_and_abort(
                    &deck,
                    2e-9,
                    5e-12,
                    TransientStartupMode::OperatingPoint,
                    &NoAbort,
                );
                assert!(
                    result.is_err(),
                    "{dialect:?}, floor {floor:e}: an unsatisfied winding IC in {load} must not be silently replaced by DC: {:?}",
                    result.map(|value| value.try_branch_current_waveform_named("l1").unwrap()[0])
                );
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn xyce_inductor_ic_seeds_a_valid_rl_operating_point_and_decay() {
    for source in ["V1 in 0 1", "V1 reference 0 1\nE1 in 0 reference 0 1"] {
        let deck = Netlist::parse(&format!(
        "Authored RL current\n{source}\nR1 in winding 10\nL1 winding 0 5n IC=-.0002\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-14 VNTOL=1e-10\n.end\n",
    ))
    .unwrap();
        for method in [
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
            IntegrationMethod::TrapGear,
        ] {
            let config = SimulationConfig {
                integration_method: method,
                ..SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce)
            };
            let result = Engine::new(config).run_tran(&deck, 2e-9, 1e-12).unwrap();
            let current = result.try_branch_current_waveform_named("l1").unwrap();
            let voltage = result.try_voltage_waveform_named("winding").unwrap();
            assert!((current[0] + 0.0002).abs() < 1e-14);
            assert!((voltage[0] - 1.002).abs() < 1e-12);
            for ((&time, &current), &voltage) in result.time.iter().zip(current).zip(voltage) {
                let expected = 0.1 - 0.1002 * (-time / 0.5e-9).exp();
                assert!(
                    (current - expected).abs() < 5e-7,
                    "{method:?} at {time:e}: {current:e} != {expected:e}"
                );
                assert!((voltage - (1.0 - 10.0 * current)).abs() < 1e-10);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn xyce_inductor_ic_preserves_a_valid_nonlinear_operating_point() {
    let deck = Netlist::parse(
        "Authored diode winding current\nI1 0 out .00025\nL1 out 0 5n IC=.0002\nD1 out 0 diode\n.model diode D(IS=1e-14)\n.options GMIN=0\n.end\n",
    )
    .unwrap();
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let result = engine.run_tran(&deck, 2e-9, 5e-12).unwrap();
    let initial_current = result.try_branch_current_waveform_named("l1").unwrap()[0];
    let initial_voltage = result.try_voltage_waveform_named("out").unwrap()[0];
    assert!((initial_current - 0.0002).abs() < 1e-14);
    assert!((0.5..0.7).contains(&initial_voltage));
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn xyce_nodeset_holds_a_latch_whose_input_has_no_dc_path() {
    // Each latch input is reached only through a capacitor and a
    // controlled-source sense, so only its NODESET defines it at DC.
    let deck = Netlist::parse_with_options(
        include_str!("../../../../tests/xyce/Netlists/Certification_Tests/BUG_1962/nodeset.cir"),
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..NetlistParseOptions::default()
        },
    )
    .expect("BUG_1962 nodeset deck parses");
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let result = engine
        .run_tran(&deck, 1e-3, 2e-4)
        .expect("BUG_1962 nodeset transient runs");
    // Xyce 7.10, OutputData/Certification_Tests/BUG_1962/nodeset.cir.prn:
    // every printed node is 5 V at every row from 0 to 1 ms. A subcircuit
    // port prints under its inner name and flattens to the outer net.
    for (node, flattened) in [
        ("in_1", "in_1"),
        ("out_1", "out_1"),
        ("out_2", "out_2"),
        ("X1:in_1", "5"),
        ("X1:out_1", "x1.out_1"),
        ("X1:out_2", "x1.out_2"),
        ("X2:X1:in_1", "x2.foo"),
        ("X2:X1:out_1", "x2.x1.out_1"),
    ] {
        let waveform = result
            .try_voltage_waveform_named(flattened)
            .unwrap_or_else(|| panic!("missing waveform for {node} ({flattened})"));
        for (time, value) in result.time.iter().zip(waveform) {
            assert!(
                (value - 5.0).abs() <= 1e-6,
                "V({node}) at {time:e} s is {value}; Xyce 7.10 holds 5 V"
            );
        }
    }
}

#[test]
fn mixed_tran_cards_require_and_honor_explicit_selected_startup_mode() {
    let netlist = Netlist::parse(
        "selected transient startup mode\n\
         v1 in 0 5\n\
         r1 in out 1k\n\
         c1 out 0 1u\n\
         .tran 10u 1m\n\
         .tran 10u 1m uic\n\
         .end\n",
    )
    .expect("mixed transient deck parses");
    let engine = Engine::default();

    let error = engine
        .run_tran(&netlist, 1.0e-3, 10.0e-6)
        .expect_err("the compatibility API must not guess between mixed startup modes");
    assert!(error.to_string().contains("explicit TransientStartupMode"));

    let operating_point = engine
        .run_tran_with_startup_mode_and_abort(
            &netlist,
            1.0e-3,
            10.0e-6,
            TransientStartupMode::OperatingPoint,
            &NoAbort,
        )
        .expect("the selected ordinary .TRAN executes");
    let uic = engine
        .run_tran_with_startup_mode_and_abort(
            &netlist,
            1.0e-3,
            10.0e-6,
            TransientStartupMode::Uic,
            &NoAbort,
        )
        .expect("the selected UIC .TRAN executes");
    let op_out = operating_point
        .try_voltage_waveform_named("out")
        .expect("ordinary output waveform");
    let uic_out = uic
        .try_voltage_waveform_named("out")
        .expect("UIC output waveform");
    assert!((op_out[0] - 5.0).abs() <= 1.0e-9);
    assert!(uic_out[0].abs() <= 1.0e-12);
}

/// The first accepted point after t=0 of a `.TRAN ... UIC` run, per node.
///
/// UIC records t=0 as the assigned startup state (zero everywhere the deck
/// named nothing); the state a device-line `IC=` seeded shows up in the first
/// integrated point, exactly as it does in ngspice's own printout.
fn first_integrated_point(deck: &str, tstop: f64, tstep: f64, nodes: &[&str]) -> Vec<f64> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, tstop, tstep)
        .expect("transient solves");
    let index = result
        .time
        .iter()
        .position(|&t| t > 0.0)
        .expect("at least one integrated point");
    nodes
        .iter()
        .map(|node| {
            result
                .try_voltage_waveform_named(node)
                .unwrap_or_else(|| panic!("missing waveform for {node}"))[index]
        })
        .collect()
}

fn bjt_ic_deck(tail: &str, startup: &str) -> String {
    format!(
        "bjt device ic under uic\n\
         vcc cc 0 dc 5\n\
         rc cc c 1k\n\
         q1 c b 0 qnpn{tail}\n\
         rb b 0 1meg\n\
         cb b 0 1p\n\
         .model qnpn npn is=1e-16 bf=100 cje=2p cjc=1p tf=1n\n\
         .tran 1n 20n{startup}\n\
         .end\n"
    )
}

#[test]
fn bjt_instance_ic_vector_opens_the_uic_transient_at_the_authored_junction_state() {
    // `bjtload.c:245-252` evaluates the UIC transient operating point at
    // `vbe = type*BJTicVBE`, `vce = type*BJTicVCE`; ngspice-46 reports
    // v(b) = 5.425358e-01 and v(c) = 2.849371e+00 at its first integrated
    // point for this deck, against 3.322830e-03 and 1.331804e-02 without the
    // vector.
    let seeded =
        first_integrated_point(&bjt_ic_deck(" ic=0.7,3", " uic"), 20e-9, 1e-9, &["b", "c"]);
    for (label, got, expected) in [
        ("v(b)", seeded[0], 5.425358e-01),
        ("v(c)", seeded[1], 2.849371e+00),
    ] {
        let rel = (got - expected).abs() / expected.abs();
        assert!(
            rel < 1.0e-5,
            "{label}: rspice={got:.9e} ngspice={expected:.9e} rel={rel:.3e}"
        );
    }

    // The vector, not the deck, produces that state. An unseeded instance
    // still opens its first UIC load at tVcrit here rather than at the node
    // bias ngspice's `BJTgetic` would have filled in, which is a separate and
    // wider gap in RSpice's UIC startup — pinned only as "materially different"
    // so closing it later does not have to touch this test.
    let bare = first_integrated_point(&bjt_ic_deck("", " uic"), 20e-9, 1e-9, &["b"]);
    assert!(
        (bare[0] - 5.425358e-01).abs() > 1.0e-1,
        "the seeded state must come from the vector, not the deck, got {}",
        bare[0]
    );
}

#[test]
fn instance_ic_vectors_stay_out_of_an_ordinary_transient() {
    // The arm is gated on `MODEUIC` in every ngspice family that has one
    // (`bjtload.c:246`, `dioload.c:154`, `jfetload.c:108`), and ngspice-46
    // agrees: the same deck without the keyword reports the identical
    // waveform with and without `IC=`.
    let bare = first_integrated_point(&bjt_ic_deck("", ""), 20e-9, 1e-9, &["b", "c"]);
    let seeded = first_integrated_point(&bjt_ic_deck(" ic=0.7,3", ""), 20e-9, 1e-9, &["b", "c"]);
    assert_eq!(
        bare, seeded,
        "an ordinary .TRAN must ignore a device-line IC vector"
    );
}

#[test]
fn jfet_instance_ic_vector_opens_the_uic_transient_at_the_authored_channel_state() {
    // `jfetload.c:106-111`: `vds = type*icVDS`, `vgs = type*icVGS`.
    // ngspice-46 on this deck reports v(g) = -5.97642e-01 and
    // v(d) = 1.407991e+00 at its first integrated point, against
    // 3.287650e-03 and 1.318037e-02 without the vector. The few-percent
    // residual is RSpice's gate depletion charge at reverse bias, which the
    // vector exposes rather than causes: the zero-gate-bias deck below agrees
    // with ngspice to six figures.
    let deck = |tail: &str| {
        format!(
            "jfet device ic under uic\n\
             vdd dd 0 dc 5\n\
             rd dd d 1k\n\
             j1 d g 0 jmod{tail}\n\
             rg g 0 1meg\n\
             cg g 0 1p\n\
             .model jmod njf vto=-2 beta=1m cgs=2p cgd=1p\n\
             .tran 1n 20n uic\n\
             .end\n"
        )
    };

    let zero_gate = first_integrated_point(&deck(" ic=3,0"), 20e-9, 1e-9, &["d"]);
    let rel = (zero_gate[0] - 2.990738e+00).abs() / 2.990738e+00;
    assert!(
        rel < 1.0e-5,
        "v(d) with IC=3,0: {zero_gate:?} rel={rel:.3e}"
    );

    let reverse_gate = first_integrated_point(&deck(" ic=1,-1"), 20e-9, 1e-9, &["g", "d"]);
    for (label, got, expected) in [
        ("v(g)", reverse_gate[0], -5.97642e-01),
        ("v(d)", reverse_gate[1], 1.407991e+00),
    ] {
        let rel = (got - expected).abs() / expected.abs();
        assert!(
            rel < 5.0e-2,
            "{label}: rspice={got:.9e} ngspice={expected:.9e} rel={rel:.3e}"
        );
    }
}

#[test]
fn mosfet_instance_ic_vector_opens_the_uic_transient_at_the_authored_bias() {
    // `mos1load.c:396-408` assigns `vds/vgs/vbs` from the vector and skips the
    // limiter block entirely. ngspice-46 reports v(d) = 1.957231e+00 at its
    // first integrated point for this deck, against 9.912537e-03 without the
    // vector; the drain carries the bulk junction charge the vector sets.
    let deck = |tail: &str| {
        format!(
            "mos device ic under uic\n\
             vdd dd 0 dc 5\n\
             rd dd d 1k\n\
             m1 d g 0 0 nm w=10u l=1u{tail}\n\
             rg g 0 1meg\n\
             cg g 0 1p\n\
             .model nm nmos level=1 vto=1 kp=20u cgso=1n cgdo=1n cbd=1p cbs=1p\n\
             .tran 1n 20n uic\n\
             .end\n"
        )
    };

    let seeded = first_integrated_point(&deck(" ic=2,3,0"), 20e-9, 1e-9, &["d"]);
    let rel = (seeded[0] - 1.957231e+00).abs() / 1.957231e+00;
    assert!(rel < 1.0e-3, "v(d): rspice={:.9e} rel={rel:.3e}", seeded[0]);

    let bare = first_integrated_point(&deck(""), 20e-9, 1e-9, &["d"]);
    let rel = (bare[0] - 9.912537e-03).abs() / 9.912537e-03;
    assert!(
        rel < 1.0e-5,
        "without the vector the deck must keep its ngspice answer: {:.9e}",
        bare[0]
    );
}

#[test]
fn diode_instance_ic_reaches_the_uic_startup_state() {
    // The diode's `IC` is a scalar junction voltage in both references
    // (`dio/dio.c:16` declares `IF_REAL`; `N_DEV_Diode.C:79` a plain
    // `addPar`), and both document the same UIC arm: `dioload.c:153-157`
    // assigns `vd = DIOinitCond` and `N_DEV_Diode.C:1151-1154` assigns
    // `Vd = InitCond`.
    //
    // There is no ngspice oracle for this one. `dio/dioparam.c:62-64` sets
    // `DIOinitCond` without ever setting `DIOinitCondGiven` — the flag is
    // declared at `diodefs.h:113`, read at `diogetic.c:28` and set nowhere —
    // so ngspice-46 overwrites the authored value with the node difference
    // before its own arm can read it, and measurably reports the same
    // waveform with and without `IC=`. Xyce binds the same parameter through
    // `setGivenMember(&InitCondGiven)` and does reach the arm, so the value
    // is honoured here.
    let deck = |tail: &str, startup: &str| {
        format!(
            "diode device ic under uic\n\
             v1 a 0 dc 0\n\
             r1 a n 1meg\n\
             d1 n 0 dmod{tail}\n\
             c1 n 0 1p\n\
             .model dmod d is=1e-14 cjo=2p tt=1n rs=0\n\
             .tran 1n 20n{startup}\n\
             .end\n"
        )
    };

    let bare = first_integrated_point(&deck("", " uic"), 20e-9, 1e-9, &["n"]);
    let seeded = first_integrated_point(&deck(" ic=0.7", " uic"), 20e-9, 1e-9, &["n"]);
    assert!(
        bare[0].abs() < 1.0e-9,
        "an unseeded diode starts the UIC run at its own zero bias, got {}",
        bare[0]
    );
    assert!(
        seeded[0] > 1.0e-3,
        "IC=0.7 must charge the junction the UIC run starts from, got {}",
        seeded[0]
    );

    assert_eq!(
        first_integrated_point(&deck("", ""), 20e-9, 1e-9, &["n"]),
        first_integrated_point(&deck(" ic=0.7", ""), 20e-9, 1e-9, &["n"]),
        "an ordinary .TRAN must ignore the diode IC"
    );
}

/// With MJE=0 the base/emitter depletion charge is an exact 1 pF capacitor.
/// IS=1e-30 makes junction conduction negligible throughout this 0.1 V step,
/// so the independent reference is the 1 ns RC charging law. Tightening LTE
/// must improve startup itself, including the first 96 accepted intervals.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn uic_bjt_charge_accuracy_improves_with_requested_tolerance() {
    for method in [
        IntegrationMethod::BackwardEuler,
        IntegrationMethod::Trapezoidal,
        IntegrationMethod::Gear2,
    ] {
        for (kind, sign) in [("NPN", 1.0), ("PNP", -1.0)] {
            let errors = [1e-3, 1e-8].map(|reltol| {
                let source = Netlist::parse(&format!(
                    "BJT linear charge UIC\nV1 in 0 {}\nR1 in b 1k\nQ1 0 b 0 qm\n.model qm {kind}(IS=1e-30 BF=100 CJE=1p MJE=0)\n.options TEMP=27 GMIN=0 RELTOL={reltol} ABSTOL=1e-18 VNTOL=1e-10 CHGTOL=1e-24\n.end\n",
                    sign * 0.1,
                ))
                .unwrap();
                let mut config = SimulationConfig {
                    integration_method: method,
                    ..SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice)
                };
                config.convergence_config.gmin_target = 0.0;
                let result = Engine::new(config)
                    .run_tran_with_startup_mode_and_abort(&source, 4e-9, 100e-12, TransientStartupMode::Uic, &NoAbort)
                    .unwrap();
                assert_eq!(result.time.last(), Some(&4e-9));
                let voltage = result.try_voltage_waveform_named("b").unwrap();
                assert!(voltage.iter().all(|value| value.is_finite()));
                result
                    .time
                    .iter()
                    .zip(voltage)
                    .map(|(&time, &value)| (sign * value + 0.1 * (-time / 1e-9).exp_m1()).abs())
                    .fold(0.0, f64::max)
            });
            // Global waveform error is distinct from the local LTE tolerance.
            // Both an absolute bound and refinement must hold over the full run.
            assert!(
                errors[1] < 1e-5 && errors[1] < errors[0] / 20.0,
                "{method:?}/{kind}: loose/tight maximum errors {errors:?}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ngspice_inductor_ic_requires_uic_for_linear_and_nonlinear_startup() {
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    for (circuit, dc_current, authored_current) in [
        (
            "V1 in 0 1\nR1 in out 10\nL1 out 0 5n IC=-.0002\n",
            0.1,
            -0.0002,
        ),
        (
            "I1 0 out .00025\nL1 out 0 5n IC=.0002\nD1 out 0 diode\n.model diode D(IS=1e-14)\n",
            0.00025,
            0.0002,
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "Ngspice authored winding current\n{circuit}.options GMIN=0\n.end\n"
        ))
        .unwrap();
        for startup in [
            TransientStartupMode::OperatingPoint,
            TransientStartupMode::Uic,
        ] {
            let result = engine
                .run_tran_with_startup_mode_and_abort(&deck, 0.1e-9, 1e-12, startup, &NoAbort)
                .unwrap();
            let current = result.try_branch_current_waveform_named("l1").unwrap()[0];
            let expected = if startup == TransientStartupMode::Uic {
                authored_current
            } else {
                dc_current
            };
            assert!(
                (current - expected).abs() < 1e-14,
                "{startup:?}: {current:e} != {expected:e}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn coupled_winding_initial_currents_survive_packed_continuation() {
    use rspice_core::engine::{TransientCheckpoint, TransientCheckpointEncoding};
    let deck = Netlist::parse("Coupled winding ICs\nV1 in 0 1\nR1 in first 10\nL1 first 0 5n IC=-.0002\nV2 drive 0 2\nR2 drive second 20\nL2 second 0 20n IC=.0003\nK1 L1 L2 .4\n.options GMIN=0\n.end\n").unwrap();
    for dialect in [
        SpiceDialect::Xyce,
        SpiceDialect::Ngspice,
        SpiceDialect::BestAvailable,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for startup in [
            TransientStartupMode::OperatingPoint,
            TransientStartupMode::Uic,
        ] {
            let (full, scheduled) = engine
                .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                    &deck,
                    0.4e-9,
                    1e-12,
                    startup,
                    &[0.2e-9],
                    &rspice_core::NoAbort,
                )
                .unwrap();
            for (name, authored) in [("l1", -0.0002), ("l2", 0.0003)] {
                let expected = if dialect == SpiceDialect::Ngspice
                    && startup == TransientStartupMode::OperatingPoint
                {
                    0.1
                } else {
                    authored
                };
                assert!(
                    (full.try_branch_current_waveform_named(name).unwrap()[0] - expected).abs()
                        < 1e-14,
                    "{dialect:?}/{startup:?}/{name}"
                );
            }
            let checkpoint = TransientCheckpoint::from_bytes(
                &scheduled[0]
                    .checkpoint
                    .to_bytes(TransientCheckpointEncoding::Packed)
                    .unwrap(),
            )
            .unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &deck,
                    &checkpoint,
                    0.4e-9,
                    1e-12,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            let offset = full
                .time
                .iter()
                .position(|time| time.to_bits() == checkpoint.time.to_bits())
                .unwrap();
            assert_eq!(resumed.time, full.time[offset..], "{dialect:?}/{startup:?}");
            for (actual, expected) in resumed
                .voltages
                .iter()
                .zip(&full.voltages)
                .chain(resumed.branch_currents.iter().zip(&full.branch_currents))
            {
                assert_eq!(actual.len(), expected[offset..].len());
                for (a, b) in actual.iter().zip(&expected[offset..]) {
                    assert_eq!(a.to_bits(), b.to_bits(), "{dialect:?}/{startup:?}");
                }
            }
        }
    }
}
