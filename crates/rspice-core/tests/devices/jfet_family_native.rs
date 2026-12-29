//! Native classic JFET-family integration tests.
//!
//! JFET2 has its own focused coverage in `jfet2_native.rs`; this file pins the
//! classic level-1 JFET path and related `J`/`Z` family behavior to external
//! simulator oracles.

use super::waveform;

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use waveform::interpolate;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

// ngspice 46 OP and independent 1 GHz AC runs. The gate susceptance also
// checks the charge law when the channel current is temperature adjusted.
fn assert_hfet1_channel(sign: f64, options: &str, params: &str, expected: [f64; 3]) {
    let family = if sign > 0.0 { "NHFET" } else { "PHFET" };
    let net = Netlist::parse(&format!(
        "* HFET1\n{options}\nVd d 0 {sign}\nVg g 0 {} AC 1\nZ1 d g 0 H L=1u W=10u\n\
         .model H {family}(level=5 vto={} mu=.385 lambda=.17 {params})\n.end",
        sign * 0.3,
        sign * 0.13,
    ))
    .unwrap();
    let [id, _, gm, bg] = zfet_terminals(&net);
    for (got, want) in [id, gm, bg].into_iter().zip(expected) {
        assert!(
            (got - want).abs() < want.abs() * 1e-5,
            "{family} {params}: {got} vs {want}"
        );
    }
}

fn zfet_terminals(net: &Netlist) -> [f64; 4] {
    let op = engine().run_dc_op(net).unwrap();
    let ac = &engine().run_ac(net, &[1e9]).unwrap()[0];
    let current = |name| {
        ac.currents[ac
            .branch_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .unwrap()]
    };
    [
        op.branch_current_named("vd").unwrap(),
        op.branch_current_named("vg").unwrap(),
        current("vd").re,
        current("vg").im,
    ]
}

#[test]
fn mesa_and_hfet_schottky_barriers_and_thermal_coefficients_match_ngspice46() {
    // Independent OP and 1 GHz AC. MESA uses TS for threshold, barrier
    // shift and generation rate even when the drain junction is colder.
    let mesa = "tvto=1m phib=.55 phib1=1m ggr=1e5 xchi=.025";
    let alias = "alphat=1m phib=.55 tphib=1m ggr=1e5 tggr=.025";
    let gate = 1.218334151e-4;
    for (level, params, expected) in [
        (2, mesa, [7.98935779e-5, gate, 4.75488391e-5]),
        (3, alias, [8.78896077e-4, gate, 1.15884746e-4]),
        (4, mesa, [1.16188730e-4, gate, 4.43791557e-5]),
        (
            5,
            "gatemod=1 phib=.5 a1=.1 a2=.01",
            [9.43064245e-4, 2.99818334e-7, 1.01822758e-4],
        ),
    ] {
        let (model, bias, temp) = if level == 5 {
            ("NHFET", 0.6, "")
        } else {
            ("NMF", 0.3, "ts=127 td=47")
        };
        let net = Netlist::parse(&format!(
            "* Barrier\n.options temp=77 tnom=67\nVd d 0 1\nVg g 0 {bias} AC 1\n\
             Z1 d g 0 H L=1u W=10u {temp}\n.model H {model}(level={level} vto=.13 {params})\n.end"
        ))
        .unwrap();
        let [id, ig, _, bg] = zfet_terminals(&net);
        for (got, want) in [-id, -ig, -bg].into_iter().zip(expected) {
            assert!(
                (got - want).abs() < want * 1e-5,
                "level {level}: {got} vs {want}"
            );
        }
    }
}

#[test]
fn mesa_mobility_ideality_and_modulation_match_ngspice46() {
    // ngspice 46, OP and 1 GHz AC, with TS = 400.15 K. Level 2 also
    // exercises the high-frequency side of the TLAMBDA adjustment.
    for (level, id, bg) in [
        (2, 1.95952382e-5, 4.49964860e-5),
        (3, 4.13443976e-4, 1.29273063e-4),
        (4, 3.07953097e-5, 4.11827308e-5),
    ] {
        let hf = if level == 2 {
            "lambdahf=.285 flo=1e8 delfo=1e7"
        } else {
            ""
        };
        let net = Netlist::parse(&format!(
            "* Mobility\nVd d 0 1\nVg g 0 .3 AC 1\nZ1 d g 0 H L=1u W=10u ts=127 td=47\n\
             .model H NMF(level={level} vto=.13 mu=.23 eta=1.73 lambda=.115 ggr=0 {hf}\n\
             + tmu=47 xtm0=-1.2 mu1=.18 mu2=.03 xtm1=.7 xtm2=.35 teta0=2000 teta1=-100 tlambda=1500)\n.end"
        )).unwrap();
        let [actual_id, _, gm, actual_bg] = zfet_terminals(&net);
        assert!((actual_id + id).abs() < id * 1e-5, "{level}: {actual_id}");
        assert!((actual_bg + bg).abs() < bg * 1e-5, "{level}: {actual_bg}");
        if level == 2 {
            assert!((gm + 1.77043252e-4).abs() < 2e-9, "{gm}");
        }
    }
}

#[test]
fn mesa_resistors_follow_their_local_junction_temperatures() {
    let net = |level, params: &str| {
        Netlist::parse(&format!(
            "* MESA resistance\n.options tnom=67\nVd d 0 1\nVg g 0 .3 AC 1\n\
             Z1 d g 0 H L=1u W=10u ts=127 td=47\n.model H NMF(level={level} vto=.13 {params})\n.end"
        ))
        .unwrap()
    };
    let thermal = "rd=20 rs=30 rdi=50 rsi=40 rtc1=.01 rtc2=.0001";
    // Drain delta = -20 K (factor .84), source delta = +60 K (1.96).
    for level in 2..=4 {
        let direct = net(level, "rd=16.8 rs=58.8 rdi=42 rsi=78.4");
        let actual = zfet_terminals(&net(level, thermal));
        for (got, want) in actual.into_iter().zip(zfet_terminals(&direct)) {
            assert!(
                (got - want).abs() < want.abs() * 1e-7,
                "level {level}: {got} vs {want}"
            );
        }
    }
    // ngspice-46 retains nominal RSI inside one level-4 saturation term.
    let ng = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Ngspice,
        ..Default::default()
    });
    let op = ng.run_dc_op(&net(4, thermal)).unwrap();
    assert!((op.branch_current_named("vd").unwrap() + 6.97689389e-5).abs() < 1e-9);
    for invalid in [
        "rsi=10 rtc1=-.1",
        "tmu=-273.15",
        "teta0=-273.15",
        "tlambda=-273.15",
    ] {
        assert!(engine().run_dc_op(&net(3, invalid)).is_err(), "{invalid}");
    }
}

#[test]
fn mesa_and_hfet_gate_leads_match_explicit_resistors_and_terminal_currents() {
    // ngspice 46: the MESA lead heats by 40 K, then both models divide
    // the gate resistance by the parallel device count.
    for (level, model, bias, lead, gate_current) in [
        (3, "NMF", 0.35, 700, 6.24304895e-5),
        (5, "NHFET", 0.6, 500, 5.05242182e-6),
    ] {
        let net = |gate, resistor: &str, rg| {
            Netlist::parse(&format!(
                "* Gate lead\n.options temp=67 tnom=27\nVd d 0 1\nVg g 0 {bias} AC 1\n{resistor}\n\
                 Z1 d {gate} 0 H L=1u W=10u M=2\n.model H {model}(level={level} vto=.13 rg={rg} rtc1=.01)\n.end"
            )).unwrap()
        };
        let internal = net("g", "", 1000);
        let direct = net("x", &format!("Rlead g x {lead}"), 0);
        let external = engine().build_circuit(&net("g", "", 0)).unwrap();
        assert_eq!(
            engine().build_circuit(&internal).unwrap().num_nodes(),
            external.num_nodes() + 1
        );
        for (got, want) in zfet_terminals(&internal)
            .into_iter()
            .zip(zfet_terminals(&direct))
        {
            assert!(
                (got - want).abs() < want.abs() * 1e-7,
                "{level}: {got} vs {want}"
            );
        }
        let (op, _) = engine().run_dc_op_with_report(&internal).unwrap();
        let ig = op.try_dc_observable_named("Z1:ig").unwrap();
        assert!(
            (ig + op.branch_current_named("Vg").unwrap()).abs() < 1e-10,
            "{ig}"
        );
        assert!(
            (ig - gate_current).abs() < gate_current * 1e-4,
            "{level}: {ig}"
        );
    }
}

#[test]
fn mesa_and_hfet_charge_leads_follow_the_series_rc_admittance() {
    for level in [2, 3, 4, 5] {
        let measure = |series| {
            let net = Netlist::parse(&format!(
                "* Charge leads\n.options tnom=67\nVd d 0 1\nVg g 0 .3 AC 1\nVs s 0 0\n\
                 Z1 d g s H L=1u W=10u M=2 ts=127 td=47\n\
                 .model H NMF(level={level} vto=.13 rtc1=.01 {series})\n.end"
            ))
            .unwrap();
            let ac = &engine().run_ac(&net, &[1e9]).unwrap()[0];
            ["Vs", "Vd"].map(|name| {
                ac.currents[ac
                    .branch_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                    .unwrap()]
            })
        };
        let bare = measure("");
        let split = measure("ri=5k rf=8k");
        // RI follows TS and RF follows TD on MESA. All divide by M.
        let resistances = if level == 5 {
            [2500.0, 4000.0]
        } else {
            [4000.0, 3200.0]
        };
        for ((y, actual), r) in bare.into_iter().zip(split).zip(resistances) {
            let x = r * y.im;
            let b = y.im / (1.0 + x * x);
            assert!(
                b > 0.0 && (actual.im - b).abs() < b * 1e-7,
                "{level}: {actual} vs {b}"
            );
            assert!(
                (actual.re - y.re - x * b).abs() < 1e-12,
                "{level}: {actual} vs {y}"
            );
        }
    }
}

#[test]
fn mesa_charge_leads_preserve_displacement_current_and_resume() {
    use rspice_core::engine::TransientStartupMode;
    use rspice_core::numerics::integration::IntegrationMethod;

    let input = |gate, series| {
        Netlist::parse(&format!(
        "* Charge returns\nVd d 0 1\nVg g 0 {gate}\nVs s 0 0\nZ1 d g s H L=1u W=10u\n\
         .model H NMF(level=3 vto=.13 {series})\n.print tran ID(Z1) IG(Z1) IS(Z1) I(Vd) I(Vg) I(Vs)\n.end"
    )).unwrap()
    };
    let bare = input(".3 AC 1", "");
    let ac = &engine().run_ac(&bare, &[1e9]).unwrap()[0];
    // The first backward-Euler gate step charges each branch through R.
    let mut ig = -engine()
        .run_dc_op(&bare)
        .unwrap()
        .branch_current_named("Vg")
        .unwrap();
    for (source, r) in [("Vs", 5000.0), ("Vd", 8000.0)] {
        let i = ac
            .branch_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(source))
            .unwrap();
        let c = ac.currents[i].im / (std::f64::consts::TAU * 1e9);
        ig += 0.05 * c / (1e-10 + r * c);
    }
    let net = input("PWL(0 .25 100p .3 300p .3)", "ri=5k rf=8k");
    let engine = Engine::new(SimulationConfig {
        integration_method: IntegrationMethod::BackwardEuler,
        locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 1e-10, 2e-10, 3e-10])),
        ..Default::default()
    });
    let (full, saved) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &net,
            3e-10,
            1e-10,
            TransientStartupMode::OperatingPoint,
            &[1e-10],
            &NoAbort,
        )
        .unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&net, &saved[0].checkpoint, 3e-10, 1e-10, &NoAbort)
        .unwrap();
    let gate = full.try_device_op_waveform_named("Z1", "IG").unwrap();
    assert!((gate[1] - ig).abs() < ig * 1e-5, "{gate:?} vs {ig}");
    for (pin, source) in [("ID", "Vd"), ("IG", "Vg"), ("IS", "Vs")] {
        let reported = full.try_device_op_waveform_named("Z1", pin).unwrap();
        let probe = full.try_branch_current_waveform_named(source).unwrap();
        for (i, v) in reported.iter().zip(probe) {
            assert!((i + v).abs() < 1e-10, "{pin}: {i} vs {v}");
        }
        assert_eq!(
            resumed.try_device_op_waveform_named("Z1", pin).unwrap(),
            &reported[1..]
        );
    }
}

#[test]
fn mesa_noise_honors_absolute_source_and_drain_temperatures() {
    let net = Netlist::parse(
        "* MESA noise\nVdd vdd 0 1\nRd vdd d 470 noiseless\nVg g 0 .3 AC 1\n\
         Z1 d g 0 H L=1u W=10u ts=127 td=47 dtemp=15\n\
         .model H NMF(level=3 vto=.13 rd=20 rs=30 rtc1=.01)\n.end",
    )
    .unwrap();
    let noise = |ambient| {
        engine()
            .run_noise_named_with_input_source_and_abort(
                &net,
                "d",
                None,
                "Vg",
                &[1e3],
                ambient,
                &NoAbort,
            )
            .unwrap()[0]
            .input_referred_density
    };
    let warm = noise(340.15);
    assert!(warm > 0.0 && (warm / noise(270.15) - 1.0).abs() < 1e-10);
}

#[test]
fn hfet1_channel_and_charge_use_the_temperature_coefficients() {
    let options = ".options temp=127 tnom=67";
    let params = "kvto=1m kmu=1m klambda=1m";
    assert_hfet1_channel(
        1.0,
        options,
        params,
        [-3.26997043e-4, -1.83619422e-3, -9.52827548e-5],
    );
    assert_hfet1_channel(
        -1.0,
        options,
        params,
        [2.72946637e-4, -1.40590942e-3, -9.49644256e-5],
    );
}

#[test]
fn hfet1_second_density_controls_current_and_gate_charge() {
    assert_hfet1_channel(
        1.0,
        "",
        "eta2=2 d2=.2u vt2=.16",
        [-1.22428229e-4, -1.65964861e-3, -1.16862121e-4],
    );
    assert_hfet1_channel(
        -1.0,
        "",
        "eta2=2 d2=.2u",
        [1.32246371e-4, -1.47236165e-3, -1.22697135e-4],
    );
}

#[test]
fn hfet_coupled_gate_shot_noise_uses_the_dc_gate_current() {
    // Both branches conduct forward. The noiseless 1-ohm gate drive refers
    // their summed shot noise to the input with unit transimpedance.
    let net = Netlist::parse(
        "* HFET gate shot noise\nVG input 0 .6 AC 1\nRG input g 1 noiseless\n\
         VD d 0 .05\nZ1 d g 0 ZM W=20u L=1u\n\
         .model ZM NMF(LEVEL=5 VTO=.1 GATEMOD=1)\n.options gmin=1e-20\n.end\n",
    )
    .unwrap();
    let engine = engine();
    let op = engine.run_dc_op(&net).unwrap();
    let source = op
        .branch_names
        .iter()
        .position(|b| b.eq_ignore_ascii_case("VG"))
        .unwrap();
    let expected = 2.0 * 1.602_176_634e-19 * op.branch_currents[source].abs();
    let noise = engine
        .run_noise_named_with_input_source_and_abort(
            &net,
            "g",
            None,
            "VG",
            &[1.0],
            300.15,
            &NoAbort,
        )
        .unwrap()[0]
        .input_referred_density;
    assert!(
        (noise / expected - 1.0).abs() < 1e-6,
        "{noise} vs {expected}"
    );
}

#[test]
fn mesa_and_hfet_generation_conductance_tracks_dc_gate_current() {
    let engine = engine();
    for (family, sign) in [("NMF", 1.0), ("PMF", -1.0)] {
        for level in [2, 5, 6] {
            let circuit = |step: f64| {
                Netlist::parse(&format!(
                    "* Reverse gate\nVG g 0 {} AC 1\nVD d 0 {}\nZ1 d g 0 ZM W=20u L=1u\n\
                 .model ZM {family}(LEVEL={level} VTO=.1 GGR=40 DEL=.04)\n.end\n",
                    -0.5 * sign + step,
                    0.8 * sign
                ))
                .unwrap()
            };
            let net = circuit(0.0);
            let ac = &engine.run_ac(&net, &[1.0]).unwrap()[0];
            let i = ac
                .branch_names
                .iter()
                .position(|b| b.eq_ignore_ascii_case("VG"))
                .unwrap();
            let dc = |step| engine.run_dc_op(&circuit(step)).unwrap().branch_currents[i];
            let slope = (dc(1e-6) - dc(-1e-6)) / 2e-6;
            let measured = ac.currents[i].re;
            assert!(
                (measured / slope - 1.0).abs() < 1e-6,
                "{family} {level}: {measured} vs {slope}"
            );
            if level == 2 {
                // ngspice 46 mesaload.c uses 1 - arg instead of 1 + arg.
                let ng = Engine::new(
                    SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
                );
                assert!(ng.run_ac(&net, &[1.0]).unwrap()[0].currents[i].re > 0.0);
            }
        }
    }
}

#[test]
fn hfet_coupled_ac_tracks_both_dc_controls_in_both_directions() {
    let engine = engine();
    for (family, sign) in [("NMF", 1.0), ("PMF", -1.0)] {
        for vd in [-0.8, 0.8] {
            for (dg, dd) in [(1.0, 0.0), (0.0, 1.0)] {
                let circuit = |h: f64| {
                    Netlist::parse(&format!(
                        "* Coupled gate\nVG g 0 {} AC {dg}\nVD d 0 {} AC {dd}\n\
                         Z1 d g 0 ZM W=20u L=1u\n\
                         .model ZM {family}(LEVEL=5 VTO=.1 GATEMOD=1 A1=.1 A2=.01)\n.end\n",
                        sign * 0.6 + h * dg,
                        sign * vd + h * dd
                    ))
                    .unwrap()
                };
                let ac = &engine.run_ac(&circuit(0.0), &[1.0]).unwrap()[0];
                let dc = |h| engine.run_dc_op(&circuit(h)).unwrap().branch_currents;
                let (plus, minus) = (dc(1e-6), dc(-1e-6));
                for (i, name) in ac.branch_names.iter().enumerate() {
                    let slope = (plus[i] - minus[i]) / 2e-6;
                    let measured = ac.currents[i].re;
                    assert!(
                        (measured - slope).abs() < 2e-14 + 1e-6 * slope.abs(),
                        "{family} Vd={vd} dVg={dg} {name}: {measured} vs {slope}"
                    );
                }
            }
        }
    }
}

#[test]
fn hfet_inverse_bias_is_local_to_one_instance() {
    let engine = engine();
    for level in [5, 6] {
        let current = |first: &str, second: &str| {
            let net = Netlist::parse(&format!(
                "* Independent drains\nVD d 0 .8\nVB b 0 -.25\nVG g 0 .2\n\
                 {first}\n{second}\n.model ZM NMF(LEVEL={level} VTO=.1)\n.end\n"
            ))
            .unwrap();
            let op = engine.run_dc_op(&net).unwrap();
            let i = op
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("VD"))
                .unwrap();
            op.branch_currents[i]
        };
        let a = "Z1 d g 0 ZM W=20u L=1u";
        let b = "Z2 b g 0 ZM W=20u L=1u";
        assert!((current(a, b) - current(b, a)).abs() < 1e-12);
    }
}

#[test]
fn jfet_level1_gate_slope_preserves_small_signed_drain_voltages() {
    let engine = engine();
    for (kind, p) in [("NJF", 1.), ("PJF", -1.)] {
        for vds in [1e-18, -1e-18] {
            let deck = Netlist::parse(&format!(
                "Small channel bias\nVD d 0 {vds}\nVG g 0 {} AC 1\nJ1 d g 0 jm\n\
                 .model jm {kind}(LEVEL=1 BETA=1m VTO=-2 IS=0)\n.options GMIN=0\n.end\n",
                -0.25 * p,
            ))
            .unwrap();
            let (_, report) = engine.run_dc_op_with_report(&deck).unwrap();
            let params = &report
                .entries
                .iter()
                .find(|e| e.name == "J1")
                .unwrap()
                .params;
            let get = |label: &str| params.iter().find(|(k, _)| *k == label).unwrap().1;
            assert_eq!(get("vds"), vds);
            let ac = engine.run_ac(&deck, &[1.]).unwrap();
            let vd = ac[0]
                .branch_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("VD"))
                .unwrap();
            let gm = 2e-3 * p * vds;
            for slope in [get("gm"), -ac[0].currents[vd].re] {
                assert!(
                    (slope / gm - 1.).abs() < 1e-9,
                    "{kind} {vds} V: {slope} vs {gm}"
                );
            }
        }
    }
}

#[test]
fn jfet_terminal_reports_include_gate_leakage_at_operating_point() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for level in [1, 2] {
            for (kind, polarity) in [("NJF", 1.0), ("PJF", -1.0)] {
                for series in ["", "RD=20 RS=10"] {
                    let netlist = Netlist::parse(&format!(
                        "JFET terminal report\nVD d 0 0\nVS s 0 0\nVG g 0 {}\nJ1 d g s jm\n.model jm {kind}(LEVEL={level} IS=1u {series})\n.end\n",
                        0.2 * polarity,
                    )).unwrap();
                    let (result, report) = Engine::new(SimulationConfig {
                        spice_dialect: dialect,
                        ..Default::default()
                    })
                    .run_dc_op_with_report(&netlist)
                    .unwrap();
                    let entry = report
                        .entries
                        .iter()
                        .find(|entry| entry.name == "J1")
                        .unwrap();
                    for (parameter, source) in [("id", "VD"), ("ig", "VG"), ("is", "VS")] {
                        let reported = entry
                            .params
                            .iter()
                            .find(|(name, _)| *name == parameter)
                            .unwrap_or_else(|| panic!("missing {parameter} in {entry:?}"))
                            .1;
                        let index = result
                            .branch_names
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case(source))
                            .unwrap();
                        let expected = -result.branch_currents[index];
                        assert!(
                            (reported - expected).abs() < 1e-12 + expected.abs() * 1e-9,
                            "{dialect:?} {kind} L{level} {series}, {parameter}: {reported} vs {expected}"
                        );
                        assert_eq!(
                            result.try_dc_observable_named(&format!("J1:{parameter}")),
                            Some(reported)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn jfet_terminal_reports_preserve_displacement_and_checkpoint_seams() {
    use rspice_core::engine::{
        SpiceDialect, TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };
    use rspice_core::numerics::integration::IntegrationMethod;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for level in [1, 2] {
            for (kind, polarity) in [("NJF", 1.0), ("PJF", -1.0)] {
                for series in ["", "RD=20 RS=10"] {
                    let netlist = Netlist::parse(&format!(
                        "JFET current output\nVD d 0 PWL(0 0 1u {} 2u 0)\nVS s 0 0\nVG g 0 DC {} PWL(0 {} 1u {} 2u {})\nJ1 d g s jm\n.model jm {kind}(LEVEL={level} IS=1p CGS=1n CGD=2n CAPDS=3n {series})\n.print tran ID(J1) IG(J1) IS(J1) @J1[IGS] @J1[IGD] I(VD) I(VG) I(VS)\n.end\n",
                        0.2 * polarity, -polarity, -polarity, -0.5 * polarity, -polarity,
                    )).unwrap();
                    let engine = Engine::new(SimulationConfig {
                        spice_dialect: dialect,
                        integration_method: IntegrationMethod::BackwardEuler,
                        locked_time_grid: Some(std::sync::Arc::new(vec![
                            0.0, 0.5e-6, 1e-6, 1.5e-6, 2e-6,
                        ])),
                        ..Default::default()
                    });
                    let (full, checkpoints) = engine
                        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                            &netlist,
                            2e-6,
                            0.5e-6,
                            TransientStartupMode::OperatingPoint,
                            &[0.5e-6, 1e-6],
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    for (parameter, source) in [("ID", "VD"), ("IG", "VG"), ("IS", "VS")] {
                        let reported = full
                            .try_device_op_waveform_named("J1", parameter)
                            .unwrap_or_else(|| panic!("missing {parameter}"));
                        let expected = full.try_branch_current_waveform_named(source).unwrap();
                        for (index, (actual, source_current)) in
                            reported.iter().zip(expected).enumerate()
                        {
                            assert!(
                                (actual + source_current).abs()
                                    < 1e-10 + source_current.abs() * 1e-6,
                                "{dialect:?} {kind} L{level} {series}, {parameter} at {}: {actual} vs {}",
                                full.time[index],
                                -source_current
                            );
                        }
                    }
                    for saved in checkpoints {
                        let checkpoint = TransientCheckpoint::from_bytes(
                            &saved
                                .checkpoint
                                .to_bytes(TransientCheckpointEncoding::Packed)
                                .unwrap(),
                        )
                        .unwrap();
                        let (resumed, _) = engine
                            .run_tran_resume_with_abort(
                                &netlist,
                                &checkpoint,
                                2e-6,
                                0.5e-6,
                                &rspice_core::NoAbort,
                            )
                            .unwrap();
                        let offset = full
                            .time
                            .iter()
                            .position(|time| time.to_bits() == checkpoint.time.to_bits())
                            .unwrap();
                        assert_eq!(resumed.time, full.time[offset..]);
                        for parameter in ["ID", "IG", "IS", "IGS", "IGD"] {
                            let expected =
                                full.try_device_op_waveform_named("J1", parameter).unwrap();
                            let actual = resumed
                                .try_device_op_waveform_named("J1", parameter)
                                .unwrap();
                            assert_eq!(actual.len(), expected[offset..].len());
                            for (a, b) in actual.iter().zip(&expected[offset..]) {
                                assert_eq!(
                                    a.to_bits(),
                                    b.to_bits(),
                                    "{dialect:?} {kind} L{level} {series}, {parameter} seam at {}",
                                    checkpoint.time
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn tied_jfet_reports_keep_each_pin_charge_current() {
    use rspice_core::numerics::integration::IntegrationMethod;
    for (nodes, terminal_waveforms) in [
        ("d g d", [0, 1, 0]),
        ("d d s", [0, 0, 1]),
        ("d s s", [0, 1, 1]),
        ("d d d", [0, 0, 0]),
    ] {
        let nodes = nodes.replace('g', "s");
        let netlist = Netlist::parse(&format!(
            "tied JFET pin currents\nVD d 0 PWL(0 0 1u 0.1 2u 0)\nVS s 0 DC -1 PWL(0 -1 1u -0.5 2u -1)\nJ1 {nodes} jm\n.model jm NJF(BETA=1e-30 IS=0 CGS=1n CGD=2n M=0)\n.print tran ID(J1) IG(J1) IS(J1)\n.end\n",
        )).unwrap();
        let result = Engine::new(SimulationConfig {
            integration_method: IntegrationMethod::BackwardEuler,
            locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 1e-6, 2e-6])),
            ..Default::default()
        })
        .run_tran(&netlist, 2e-6, 1e-6)
        .unwrap();
        let slopes = terminal_waveforms.map(|index| [0.1 / 1e-6, 0.5 / 1e-6][index]);
        let cqgs = 1e-9 * (slopes[1] - slopes[2]);
        let cqgd = 2e-9 * (slopes[1] - slopes[0]);
        for (parameter, expected) in [("ID", -cqgd), ("IG", cqgs + cqgd), ("IS", -cqgs)] {
            let current = result
                .try_device_op_waveform_named("J1", parameter)
                .unwrap();
            for (index, polarity) in [(1, 1.0), (2, -1.0)] {
                assert!(
                    (current[index] - polarity * expected).abs() < 2e-12,
                    "{nodes} {parameter} at {index}: {} vs {}",
                    current[index],
                    polarity * expected
                );
            }
        }
    }
}

// ngspice-46 const.h uses CODATA 2014. RSpice uses the SI constants
// regardless of how a deck spells its JFET parameters.
const NG46_K_OVER_Q: f64 = 1.380_648_52e-23 / 1.602_176_620_8e-19;
const SI_K_OVER_Q: f64 = 1.380_649e-23 / 1.602_176_634e-19;

/// Capacitance at -1 V and charge at -1 V and +0.75 V for the tied
/// junctions below. In jfettemp.c the bandgap terms cancel k/q, leaving
/// only the logarithmic correction dependent on the thermal constant.
fn jfet_junction_reference(temp_c: f64, nominal_c: f64, k_over_q: f64) -> (f64, f64, f64) {
    const REF: f64 = 300.15;
    let temp = temp_c + 273.15;
    let nominal = nominal_c + 273.15;
    let shift = |t: f64| {
        let gap = 1.16 - 7.02e-4 * t * t / (t + 1108.0);
        gap - 1.115_087_7 * t / REF - 3.0 * k_over_q * t * (t / REF).ln()
    };
    let phi_ref = (1.0 - shift(nominal)) * REF / nominal;
    let phi = phi_ref * temp / REF + shift(temp);
    let scale =
        |t: f64, potential: f64| 1.0 + 0.5 * (4e-4 * (t - REF) - (potential - phi_ref) / phi_ref);
    let c0 = 3e-9 * scale(temp, phi) / scale(nominal, 1.0);
    // Integrate C0 / sqrt(1 - V/phi) to FC=0.5. Above the knee the
    // capacitance follows its tangent, so its integral is quadratic.
    let root = (1.0 + 1.0 / phi).sqrt();
    let reverse = 2.0 * c0 * phi * (1.0 - root);
    let beyond = 0.75 - 0.5 * phi;
    assert!(beyond > 0.0);
    let forward = 2.0 * c0 * phi * (1.0 - std::f64::consts::FRAC_1_SQRT_2)
        + std::f64::consts::SQRT_2 * c0 * beyond * (1.0 + beyond / (2.0 * phi));
    (c0 / root, reverse, forward)
}

#[test]
fn classic_jfet_temperature_mapped_ac_and_charge_match_ngspice46() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::IntegrationMethod;
    // ngspice-46 AC current, divided by 2*pi*1 MHz: CGS+CGD at VGS=VGD=-1.
    // TNOM=50 exercises both sides of the nominal-to-reference mapping.
    for (temperature, nominal, measured_ng46) in [
        (-40.0, 27.0, 2.060_179_028_154_676e-9),
        (27.0, 27.0, 2.121_320_343_559_643e-9),
        (100.0, 27.0, 2.185_818_911_094_34e-9),
        (-40.0, 50.0, 2.044_034_522_607_255e-9),
        (100.0, 50.0, 2.163_254_513_623_347e-9),
    ] {
        let (ng46, ng_reverse, ng_forward) =
            jfet_junction_reference(temperature, nominal, NG46_K_OVER_Q);
        assert!((ng46 - measured_ng46).abs() < 1e-12 * measured_ng46);
        let (capacitance, reverse, forward) =
            jfet_junction_reference(temperature, nominal, SI_K_OVER_Q);
        for (kind, polarity) in [("NJF", 1.0), ("PJF", -1.0)] {
            for (ambient, instance) in [
                (temperature, String::new()),
                (27.0, format!("DTEMP={}", temperature - 27.0)),
                (27.0, format!("TEMP={temperature} DTEMP=10")),
            ] {
                let netlist = Netlist::parse(&format!(
                    "JFET temperature AC and charge\nVg gate 0 DC {} AC 1 PWL(0 {} 1u {} 2u {})\nJ1 0 gate 0 jm {instance}\n.model jm {kind}(BETA=1m VTO=-2 IS=1e-30 CGS=1n CGD=2n PB=1 FC=0.5 TNOM={nominal})\n.options TEMP={ambient}\n.end\n",
                    -polarity, -polarity, 0.75 * polarity, -polarity,
                )).unwrap();
                let engine = Engine::new(SimulationConfig {
                    spice_dialect: SpiceDialect::Ngspice,
                    integration_method: IntegrationMethod::BackwardEuler,
                    locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 1e-6, 2e-6])),
                    ..Default::default()
                });
                let ac = engine.run_ac(&netlist, &[1e6]).unwrap();
                let branch = ac[0]
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("vg"))
                    .unwrap();
                let measured = -ac[0].currents[branch].im / (std::f64::consts::TAU * 1e6);
                assert!(
                    (measured - capacitance).abs() < 1e-12 * capacitance,
                    "{kind}, TEMP={ambient}, {instance}, TNOM={nominal}: {measured} vs {capacitance}",
                );
                if temperature == 100.0 && nominal == 50.0 {
                    // Independently recorded ngspice qgs+qgd at these two biases.
                    assert!((ng_reverse + 2.546_756_015_540_890_2e-9).abs() < 2e-16);
                    assert!((ng_forward - 3.095_418_536_243_149e-9).abs() < 2e-16);
                    assert!((ng_forward - ng_reverse - 5.642_174_551_784_039e-9).abs() < 2e-16);
                    let tran = engine.run_tran(&netlist, 2e-6, 1e-6).unwrap();
                    let current = tran.try_branch_current_waveform_named("vg").unwrap();
                    let mut charge = 0.0;
                    let mut reached_peak = false;
                    for (time, current) in tran.time.windows(2).zip(&current[1..]) {
                        charge -= current * (time[1] - time[0]);
                        if time[1] == 1e-6 {
                            assert!((charge - polarity * (forward - reverse)).abs() < 2e-16);
                            reached_peak = true;
                        }
                    }
                    assert!(reached_peak);
                    assert!(charge.abs() < 1e-15);
                    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                }
            }
        }
    }
}

#[test]
fn jfet_capacitance_temperature_offsets_are_applied_once() {
    use rspice_core::device::Jfet;
    for mut device in [
        Jfet::njf("j1", 1, 2, 3),
        Jfet::njf("j1", 1, 2, 3).enable_xyce_jfet1_model(),
        Jfet::njf("j1", 1, 2, 3).enable_jfet2_model(),
        Jfet::njf("j1", 1, 2, 3).enable_xyce_jfet2_model(),
    ] {
        device.params.cgs = 1e-9;
        device.params.cgd = 2e-9;
        let reference = device.transient_capacitances(-0.1, -0.2, 323.15);
        for instance in [
            vec![("DTEMP".to_owned(), 23.0)],
            vec![("TEMP".to_owned(), 50.0), ("DTEMP".to_owned(), -70.0)],
        ] {
            let mapped = device.clone().with_instance_params(&instance);
            let actual = mapped.transient_capacitances(-0.1, -0.2, 300.15);
            assert_eq!(
                actual, reference,
                "{:?}: {instance:?}",
                device.params.channel_model
            );
        }
    }
}

#[test]
fn classic_jfet_capacitance_is_continuous_and_has_no_reverse_bias_floor() {
    let mut device = rspice_core::device::Jfet::njf("j1", 1, 2, 3);
    device.params.cgs = 1e-9;
    device.params.cgd = 2e-9;
    for grading in [0.0, 0.2, 0.5, 1.0, 1.5] {
        device.params.m = grading;
        for fc in [0.0, 0.3, 0.5, 0.9] {
            device.params.fc = fc;
            let knee = fc * device.params.pb;
            let below = device.capacitances(knee - 1e-9, knee - 1e-9);
            let above = device.capacitances(knee + 1e-9, knee + 1e-9);
            assert!((above.0 - below.0).abs() < 1e-7 * below.0);
            assert!((above.1 - below.1).abs() < 1e-7 * below.1);
        }
        let (actual, _) = device.capacitances(-1e8, -1e8);
        let expected = device.params.cgs * (1.0 + 1e8_f64).powf(-grading);
        assert!((actual - expected).abs() < 1e-13 * expected);
    }
}

#[test]
fn jfet_instance_temperature_survives_the_transient_handoff() {
    for instance in ["TEMP=87", "DTEMP=60"] {
        let netlist = Netlist::parse(&format!(
            "Static JFET bias\nVg g 0 -0.5\nVd d 0 3\nJ1 d g 0 jm {instance}\n\
             .model jm NJF(VTO=-2 BETA=1m VTOTC=0.01 IS=0)\n.end\n"
        ))
        .unwrap();
        let result = engine().run_tran(&netlist, 10e-6, 1e-6).unwrap();
        let drain = result.try_branch_current_waveform_named("Vd").unwrap();
        // At 87 C, VTO = -1.4 V and Id = BETA * (Vgs - VTO)^2.
        assert!(drain.len() > 1);
        for (&time, &current) in result.time.iter().zip(drain.iter()) {
            assert!(
                (current + 810e-6).abs() < 1e-10,
                "{instance} {time} {current}"
            );
        }
    }
}

#[test]
fn classic_jfet_transient_delivers_the_analytic_charge_on_every_step() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::IntegrationMethod;

    // ngspice-46 jfetload.c: integrate the depletion Q(V), rather than
    // accumulating C(V_new) * delta_V, including crossing the forward knee.
    let charge = |voltage: f64| {
        if voltage < 0.5 {
            6e-9 * (1.0 - (1.0 - voltage).sqrt())
        } else {
            6e-9 * (1.0 - 0.5_f64.sqrt())
                + 3e-9 / 0.5_f64.powf(1.5)
                    * (0.25 * (voltage - 0.5) + (voltage * voltage - 0.25) / 4.0)
        }
    };
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::BestAvailable] {
        for (kind, polarity) in [("NJF", 1.0), ("PJF", -1.0)] {
            for (area, multiplicity) in [(1.0, 1.0), (2.0, 3.0)] {
                let waveform = [-2.0, -0.1, 0.4, 0.7, -0.2, -2.0]
                    .iter()
                    .enumerate()
                    .map(|(i, v)| format!("{} {}", i as f64 * 1e-6, polarity * v))
                    .collect::<Vec<_>>()
                    .join(" ");
                let netlist = Netlist::parse(&format!(
                    "JFET charge cycle\nVg gate 0 DC {} PWL({waveform})\nJ1 0 gate 0 jm {area} M={multiplicity}\n.model jm {kind}(BETA=1m VTO=-2 IS=0 CGS=1n CGD=2n PB=1 FC=0.5)\n.end\n",
                    -2.0 * polarity,
                )).unwrap();
                let engine = Engine::new(SimulationConfig {
                    spice_dialect: dialect,
                    integration_method: IntegrationMethod::BackwardEuler,
                    locked_time_grid: Some(std::sync::Arc::new(
                        (0..=5).map(|i| f64::from(i) * 1e-6).collect(),
                    )),
                    ..Default::default()
                });
                let result = engine.run_tran(&netlist, 5e-6, 1e-6).unwrap();
                let voltage = result.try_voltage_waveform_named("gate").unwrap();
                let current = result.try_branch_current_waveform_named("Vg").unwrap();
                let mut delivered = 0.0;
                for i in 1..result.time.len() {
                    let step_charge = -current[i] * (result.time[i] - result.time[i - 1]);
                    let expected = polarity
                        * area
                        * multiplicity
                        * (charge(polarity * voltage[i]) - charge(polarity * voltage[i - 1]));
                    assert!(
                        (step_charge - expected).abs() < 2e-16 + 2e-7 * expected.abs(),
                        "{dialect:?}, {kind}, area={area}, M={multiplicity}, t={}: got {step_charge}, expected {expected}",
                        result.time[i],
                    );
                    delivered += step_charge;
                }
                assert!(
                    delivered.abs() < 1e-15,
                    "a closed bias cycle must return its charge: {delivered}"
                );
                assert_eq!(engine.convergence_quality().force_accepted_points, 0);
            }
        }
    }
}

#[test]
fn tied_jfet_terminals_preserve_dc_ac_and_transient_at_large_scale() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for kind in ["NJF", "PJF"] {
            for terminals in ["out out out", "0 0 0"] {
                let netlist = Netlist::parse(&format!(
                    "tied JFET\nI1 0 out DC 1 AC 1\nR1 out 0 1\nJ1 {terminals} jm\n.model jm {kind}(BETA=1e20 VTO=-1 IS=1e20 CGS=1e20 CGD=1e20)\n.end\n"
                )).unwrap();
                let dc = engine
                    .run_dc_op(&netlist)
                    .unwrap_or_else(|error| panic!("{dialect:?}, {kind}, {terminals}: {error}"));
                assert!((dc.try_voltage_named("out").unwrap() - 1.0).abs() < 1e-12);
                let ac = engine.run_ac(&netlist, &[1e6]).unwrap();
                assert!((ac[0].voltages[0] - rspice_core::Complex64::new(1.0, 0.0)).norm() < 1e-12);
                let tran = engine.run_tran(&netlist, 2e-9, 1e-9).unwrap();
                assert_eq!(tran.time.last().copied(), Some(2e-9));
                assert!(
                    tran.try_voltage_waveform_named("out")
                        .unwrap()
                        .iter()
                        .all(|v| (v - 1.0).abs() < 1e-12)
                );
                assert_eq!(engine.convergence_quality().force_accepted_points, 0);
            }
        }
    }
}

#[test]
fn tied_drain_source_preserves_gate_loading_independently_of_channel_scale() {
    use rspice_core::engine::SpiceDialect;
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            locked_time_grid: Some(std::sync::Arc::new(
                (0..=8).map(|i| f64::from(i) * 0.25e-9).collect(),
            )),
            ..Default::default()
        });
        let solve = |beta| {
            let netlist = Netlist::parse(&format!(
                "tied JFET channel\nI1 0 out DC 1 PWL(0 1 2n 2) AC 1\nR1 out 0 1\nJ1 out 0 out jm\n.model jm NJF(BETA={beta} VTO=-2 IS=1e-14 CGS=1n CGD=2n)\n.end\n"
            )).unwrap();
            (
                engine.run_ac(&netlist, &[1e6]).unwrap()[0].voltages[0],
                engine.run_tran(&netlist, 2e-9, 0.25e-9).unwrap(),
            )
        };
        let (expected_ac, expected_tran) = solve(1.0);
        assert!(
            expected_ac.im.abs() > 1e-3,
            "gate charge must load the circuit"
        );
        let (actual_ac, actual_tran) = solve(1e20);
        assert!((actual_ac - expected_ac).norm() < 1e-12, "{dialect:?}");
        assert_eq!(actual_tran.time, expected_tran.time);
        for (actual, expected) in actual_tran
            .try_voltage_waveform_named("out")
            .unwrap()
            .iter()
            .zip(expected_tran.try_voltage_waveform_named("out").unwrap())
        {
            assert!(
                (actual - expected).abs() < 1e-12,
                "{dialect:?}: {actual} vs {expected}"
            );
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

fn xyce_pjfet_switch_deck() -> &'static str {
    "\
2N5144 PJFET Switching Speed Characteristic
Vin 3 0 pulse(12 0 10n 5n 5n 1u 1m)
Vds 4 0 -15
Rout 3 2 50
Rterm 2 0 50
Rload 4 1 500
J1 1 2 0 2N5114
.MODEL 2N5114 PJF
+        VTO = -5.288
+       BETA = 2.1897M
+     LAMBDA = 9.946M
+         RD = 22.042
+         RS = 22.042
+        CGS = 14.6595P
+        CGD = 14.6595P
+         PB = 1.40863
+         IS = 39.24F
+         KF = 0
+         AF = 1
+         FC = 0.5
.TRAN 0.5n 1.07u 1u .1n
.PRINT TRAN V(1) V(2) V(3)
.END
"
}

fn node_series<'a>(names: &[String], voltages: &'a [Vec<f64>], want: &str) -> &'a [f64] {
    let idx = names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(want))
        .unwrap_or_else(|| panic!("missing {want} node in {:?}", names));
    &voltages[idx]
}

#[test]
fn xyce_pjfet_switch_transient_matches_xyce710() {
    let netlist = Netlist::parse(xyce_pjfet_switch_deck()).expect("deck parses");
    let result = engine()
        .run_tran(&netlist, 1.07e-6, 0.1e-9)
        .expect("classic PJFET switch transient runs");

    let v1 = node_series(&result.node_names, &result.voltages, "1");
    let v2 = node_series(&result.node_names, &result.voltages, "2");
    let v3 = node_series(&result.node_names, &result.voltages, "3");

    // Xyce 7.10 regression oracle:
    // `PJFET_SWITCH/pjfet_tran.cir.prn`, selected dynamic and settled rows.
    let reference = [
        (1.00000000e-6, -2.49656419, -6.43755897e-11, 0.0, 3.0e-2),
        (1.01622408e-6, -1.99684488, 1.05032316, 2.93778066, 5.0e-2),
        (1.02000000e-6, -6.22583251, 5.35491369, 12.0, 5.0e-2),
        (1.04006746e-6, -14.9992918, 5.99996130, 12.0, 3.0e-2),
        (1.07000000e-6, -15.0, 6.0, 12.0, 3.0e-2),
    ];

    for (time, v1_ref, v2_ref, v3_ref, tol) in reference {
        let got_v1 = interpolate(&result.time, v1, time);
        let got_v2 = interpolate(&result.time, v2, time);
        let got_v3 = interpolate(&result.time, v3, time);
        assert!(
            (got_v1 - v1_ref).abs() < tol,
            "V(1) at {time:.8e}s: rspice={got_v1:.9e} xyce={v1_ref:.9e}"
        );
        assert!(
            (got_v2 - v2_ref).abs() < tol,
            "V(2) at {time:.8e}s: rspice={got_v2:.9e} xyce={v2_ref:.9e}"
        );
        assert!(
            (got_v3 - v3_ref).abs() < tol,
            "V(3) at {time:.8e}s: rspice={got_v3:.9e} xyce={v3_ref:.9e}"
        );
    }
}

#[test]
fn classic_jfet_transient_preserves_charge_when_c_phi_overflows() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::numerics::integration::IntegrationMethod;
    for (kind, p) in [("NJF", 1.0), ("PJF", -1.0)] {
        // C*Phi overflows, but Q=C*V and the companion conductance C/dt
        // are representable. A round trip also checks accepted charge history.
        let deck = Netlist::parse(&format!(
            "Junction range\nVx x 0 DC 0 PWL(0 0 1e12 {} 2e12 0)\nJ1 0 x 0 jm\n.model jm {kind}(IS=0 CGS=1e12 CGD=2e12 PB=1e300)\n.print tran V(x) I(Vx) IG(J1)\n.end\n", -0.5 * p
        )).unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Ngspice,
            integration_method: IntegrationMethod::BackwardEuler,
            locked_time_grid: Some(std::sync::Arc::new(vec![0.0, 1e12, 2e12])),
            ..Default::default()
        });
        let result = engine.run_tran(&deck, 2e12, 1e12).unwrap();
        assert_eq!(result.time, [0.0, 1e12, 2e12]);
        let current = result.try_branch_current_waveform_named("Vx").unwrap();
        let report = result.try_device_op_waveform_named("J1", "IG").unwrap();
        assert_eq!(current.len(), result.time.len());
        assert_eq!(report.len(), result.time.len());
        for (i, expected) in [(1, 1.5 * p), (2, -1.5 * p)] {
            assert!(
                (current[i] - expected).abs() < 1e-9,
                "{kind}: {} vs {expected}",
                current[i]
            );
            assert!((report[i] + current[i]).abs() < 1e-9);
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

/// A JFET gate is a junction, and its leakage carries full shot noise
/// `2q|I_G|` in every dialect, a deliberate deviation from ngspice's
/// `jfetnoi.c` and from Xyce, which give a JFET no gate noise. Only the
/// junction's own current counts: the GMIN shunt the solver lays across each
/// junction is not a barrier and carries none.
///
/// The gate here sits 2 V below the source and 7 V below the held drain,
/// behind 1 MΩ. Both junctions leak `IS·(1 + (3·Vt/(e·V))³)`, essentially `IS`,
/// into the same gate node, so each shot contribution is `2q·IS·Z²`; counting
/// the GMIN currents (2 pA and 7 pA beside 10 fA of leakage) made them about
/// 200 and 700 times that.
#[test]
fn jfet_gate_shot_noise_is_the_junction_leakage_in_every_dialect() {
    use rspice_core::engine::SpiceDialect;
    let deck = "* JFET gate shot noise behind a large gate resistance\n\
                vdd d 0 dc 5\n\
                vg gb 0 dc -2 ac 1\n\
                rg gb g 1meg\n\
                j1 d g 0 jn\n\
                .model jn njf vto=-3 beta=1e-3 is=1e-14\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("JFET gate noise deck parses");
    const Q: f64 = 1.602_176_634e-19;
    let gmin = 1.0e-12;
    let gate_impedance = 1.0 / (1.0e-6 + 2.0 * gmin);
    let expected = 2.0 * Q * 1.0e-14 * gate_impedance * gate_impedance;
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::BestAvailable,
        SpiceDialect::Xyce,
    ] {
        let results = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            ..Default::default()
        })
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "g",
            None,
            "vg",
            &[1.0e3],
            300.15,
            &NoAbort,
        )
        .expect("JFET gate noise analysis runs");
        let mechanism = |name: &str| {
            results[0]
                .contributions
                .iter()
                .find(|contribution| {
                    contribution.identity.device.eq_ignore_ascii_case("j1")
                        && contribution.identity.mechanism.as_deref() == Some(name)
                })
                .unwrap_or_else(|| panic!("{dialect:?}: j1 exports {name}"))
                .output_contribution
        };
        for name in ["IGS", "IGD"] {
            let actual = mechanism(name);
            let relative = (actual - expected).abs() / expected;
            assert!(
                relative <= 1.0e-4,
                "{dialect:?} {name}: {actual:.6e} V^2/Hz against 2q*IS*Z^2 = {expected:.6e} \
                 (rel {relative:.3e})"
            );
        }
    }
}

/// Level-1 decks at 100 C and 90 C, which ngspice-46 and QSPICE read below.
const LEVEL1_AT_100: &str = "* JFET level-1 ngspice temperature and Sydney parameters\n\
                  .temp 100\n\
                  vg g 0 dc -1\n\
                  vd1 d1 0 dc 5\n\
                  j1 d1 g 0 jb\n\
                  vd2 d2 0 dc 5\n\
                  j2 d2 g 0 jt\n\
                  vd3 d3 0 dc 5\n\
                  j3 d3 g 0 jv\n\
                  vd4 d4 0 dc 0\n\
                  vg4 g4 0 dc -1\n\
                  j4 d4 g4 0 ji\n\
                  vd5 d5 0 dc 0\n\
                  vg5 g5 0 dc -1\n\
                  j5 d5 g5 0 je\n\
                  vd6 d6 0 dc 0.5\n\
                  j6 d6 g 0 jb\n\
                  vd7 d7 0 dc -0.5\n\
                  j7 d7 g 0 jb\n\
                  vd8 d8 0 dc -1\n\
                  vg8 g8 0 dc -2.5\n\
                  j8 d8 g8 0 jb\n\
                  .model jb njf(vto=-2 beta=1m b=0.5)\n\
                  .model jt njf(vto=-2 beta=1m tcv=2m bex=-1.5)\n\
                  .model jv njf(vto=-2 beta=1m vtotc=-2m betatce=-0.5 tcv=5m bex=3)\n\
                  .model ji njf(vto=-2 beta=1m is=1e-14)\n\
                  .model je njf(vto=-2 beta=1m is=1e-14 eg=1.2 xti=2 n=1.2)\n\
                  .op\n\
                  .end\n";
const LEVEL1_AT_90: &str = "* JFET gate current temperature\n\
                 .temp 90\n\
                 vd1 d1 0 dc 0\n\
                 vg1 g1 0 dc -1\n\
                 j1 d1 g1 0 ja\n\
                 vd2 d2 0 dc 0\n\
                 vg2 g2 0 dc -1\n\
                 j2 d2 g2 0 jd\n\
                 vd3 d3 0 dc 0\n\
                 vg3 g3 0 dc -1\n\
                 j3 d3 g3 0 jn\n\
                 vd4 d4 0 dc 5\n\
                 vg4 g4 0 dc -1\n\
                 j4 d4 g4 0 jb\n\
                 .model ja njf(vto=-2 beta=1m is=1e-14)\n\
                 .model jd njf(vto=-2 beta=1m is=1e-14 xti=3)\n\
                 .model jn njf(vto=-2 beta=1m is=1e-14 n=1.5)\n\
                 .model jb njf(vto=-2 b=0.9)\n\
                 .op\n\
                 .end\n";

/// Reverse gate-junction contribution to each supply current above, from
/// ngspice-46 jfettemp.c and jfetload.c. The gate probes see two identical
/// diodes at -1 V. Drain probes see only the gate-drain diode at VG - VD.
fn level1_junction_current(branch: &str, temp_c: f64, k_over_q: f64) -> f64 {
    let (bias, multiplier) = match branch {
        "vg1" | "vg2" | "vg3" | "vg4" | "vg5" => (-1.0, -2.0),
        "vd1" | "vd2" | "vd3" | "vd4" => (-6.0, 1.0),
        "vd6" | "vd8" => (-1.5, 1.0),
        "vd7" => (-0.5, 1.0),
        _ => panic!("missing gate bias for {branch}"),
    };
    let (eg, n, xti) = match branch {
        "vg2" => (1.11, 1.0, 3.0),
        "vg3" => (1.11, 1.5, 0.0),
        "vg5" => (1.2, 1.2, 2.0),
        _ => (1.11, 1.0, 0.0),
    };
    let temp = temp_c + 273.15;
    let ratio = temp / 300.15;
    let vt = n * k_over_q * temp;
    assert!(bias < -3.0 * vt);
    let saturation = 1e-14 * ((ratio - 1.0) * eg / vt).exp() * ratio.powf(xti);
    let tail = (3.0 * vt / (std::f64::consts::E * bias)).powi(3);
    multiplier * (1e-12 * bias - saturation * (1.0 + tail))
}

/// ngspice 46 (`set numdgt=12`, `op`) on the decks above. Level 1 is always
/// the Sydney University channel: B is the doping-tail parameter (default 1,
/// which is plain Shichman-Hodges), never BETA (jfetload.c:238-312).
/// jfettemp.c maps IS through EG, N and an authored XTI, VTO through
/// VTOTC or TCV, and BETA through BETATCE or BEX.
#[test]
fn level1_jfet_follows_ngspice_sydney_channel_and_temperature_laws() {
    use rspice_core::engine::SpiceDialect;
    type TemperatureCase<'a> = (&'a str, f64, &'a [(&'a str, f64)]);
    let cases: [TemperatureCase<'_>; 2] = [
        (
            LEVEL1_AT_100,
            100.0,
            &[
                ("vd1", -6.666_667_169_42e-4),
                ("vd2", -9.474_397_701_50e-4),
                ("vd3", -9.133_539_600_64e-4),
                ("vg4", 9.054_615_021_747e-11),
                ("vg5", 6.155_451_152_910e-11),
                ("vd6", -5.208_333_791_08e-4),
                ("vd7", 1.020_833_288_574e-3),
                ("vd8", 1.458_332_875_589e-4),
            ],
        ),
        (
            LEVEL1_AT_90,
            90.0,
            &[
                ("vg1", 3.622_528_649_066e-11),
                ("vg2", 6.261_640_760_604e-11),
                ("vg3", 4.861_055_399_207e-12),
                ("vd4", -9.333_335_644_67e-5),
            ],
        ),
    ];
    let mut config = SimulationConfig {
        spice_dialect: SpiceDialect::Ngspice,
        ..Default::default()
    };
    // Keep RSpice's 1e-15 S nodal conditioning floor off the picoamp
    // gate currents.
    config.convergence_config.gmin_target = 0.0;
    for (deck, temp_c, expected) in cases {
        let netlist = Netlist::parse(deck).expect("JFET deck parses");
        let result = Engine::new(config.clone())
            .run_dc_op(&netlist)
            .expect("JFET deck converges");
        for &(branch, measured_ng46) in expected {
            // Keep the measured channel current. Only the gate junctions
            // depend on k/q. Gate-only probes independently check that term.
            let ng46 = level1_junction_current(branch, temp_c, NG46_K_OVER_Q);
            if branch.starts_with("vg") {
                assert!((ng46 - measured_ng46).abs() <= 1e-6 * measured_ng46.abs());
            }
            let si = level1_junction_current(branch, temp_c, SI_K_OVER_Q);
            let expected = measured_ng46 + (si - ng46);
            let actual = result
                .branch_current_named(branch)
                .unwrap_or_else(|| panic!("missing {branch} in {:?}", result.branch_names));
            let relative = (actual - expected).abs() / expected.abs();
            assert!(
                relative <= 1.0e-6,
                "i({branch}): {actual:.12e} against SI-adjusted {expected:.12e} \
                 (ngspice {measured_ng46:.12e}, rel {relative:.3e})"
            );
        }
    }
}

/// The default dialect scales a level-1 JFET by QSPICE's temperature law: the
/// gate IS by `exp((T/TNOM - 1)*1.11/(N*Vt))*(T/TNOM)^(XTI/N)` with XTI 3
/// unless the card names one, VTO by VTOTC and BETA by BETATCE; QSPICE reads
/// no EG, TCV or BEX on a JFET. QSPICE batch on the decks above: the drain
/// currents, which RSpice holds to 1e-7 (RSpice loads GMIN across both gate
/// junctions where QSPICE loads GMIN/10 from gate to source, 6e-12 A at the
/// 90 C channel); and the gate drop at 1 mA into the gate, drain and source
/// grounded (TNOM 27), which reads the gate IS. ngspice-46 reads 0.479665 V
/// for the N=1 card at 127 C, where QSPICE reads 0.449919 V.
#[test]
fn level1_jfet_follows_qspice_temperature_law_in_the_default_dialect() {
    let config = SimulationConfig {
        spice_dialect: SpiceDialect::BestAvailable,
        ..Default::default()
    };
    for (deck, branch, qspice) in [
        (LEVEL1_AT_100, "vd1", -6.666_667_517_399e-4),
        (LEVEL1_AT_100, "vd2", -1.000_000_085_073e-3),
        (LEVEL1_AT_100, "vd3", -9.133_539_948_626e-4),
        (LEVEL1_AT_100, "vd6", -5.208_334_184_066e-4),
        (LEVEL1_AT_100, "vd7", 1.020_833_248_210e-3),
        (LEVEL1_AT_100, "vd8", 1.458_332_481_101e-4),
        (LEVEL1_AT_90, "vd4", -9.333_336_364_271e-5),
    ] {
        let actual = Engine::new(config.clone())
            .run_dc_op(&Netlist::parse(deck).expect("JFET deck parses"))
            .expect("JFET deck converges")
            .branch_current_named(branch)
            .expect("drain source");
        let relative = (actual - qspice).abs() / qspice.abs();
        assert!(
            relative <= 1.0e-7,
            "i({branch}): {actual:.12e} against QSPICE {qspice:.12e} (rel {relative:.3e})"
        );
    }
    let cards = [
        ("a", "N=1"),
        ("b", "N=2"),
        ("c", "N=1 XTI=0"),
        ("d", "N=2 XTI=5"),
        ("e", "N=1.5 XTI=2"),
        ("f", "N=1 EG=0.8"),
        ("g", "N=2 EG=0.8 XTI=1"),
    ];
    let mut deck = String::from("* JFET gate drop over temperature\n");
    for (node, card) in cards {
        deck.push_str(&format!(
            ".model j{node} njf(is=1e-14 {card} vto=-2 beta=1e-4)\n\
             i{node} 0 {node} dc 1m\nj{node} 0 {node} 0 j{node}\n"
        ));
    }
    for (temperature, qspice) in [
        (
            127,
            [
                0.449_918_535_435_32,
                1.299_398_873_138_212,
                0.479_665_350_536_747,
                1.279_567_634_592_341,
                0.884_574_288_173_556,
                0.449_918_535_435_32,
                1.319_230_111_721_777,
            ],
        ),
        (
            -40,
            [
                0.757_956_614_909_111,
                1.252_911_901_581_946,
                0.742_731_398_620_081,
                1.263_062_045_774_612,
                1.000_359_186_149_139,
                0.757_956_614_909_111,
                1.242_761_757_389_28,
            ],
        ),
    ] {
        let netlist = Netlist::parse(&format!("{deck}.temp {temperature}\n.op\n.end\n"))
            .expect("JFET gate deck parses");
        let result = Engine::new(config.clone())
            .run_dc_op(&netlist)
            .expect("JFET gate deck converges");
        for ((node, card), qspice) in cards.into_iter().zip(qspice) {
            let actual = result.try_voltage_named(node).expect("gate node");
            assert!(
                (actual - qspice).abs() <= 3.0e-10,
                "{card} at {temperature} C: {actual:.15} V against QSPICE {qspice:.15} V"
            );
        }
    }
}

/// QSPICE loads a level-1 gate's GMIN as GMIN/10 times M from the gate to
/// whichever of source and drain acts as the source, in DC and transient,
/// and none in AC. At gmin 1e-9 each gate sits 1 V below that terminal:
/// QSPICE draws 1.0e-10 A from the source of J1, from the drain of J3 (VDS
/// = -1 V) and 2.0e-10 A at M=2, and J1's AC gate admittance is its
/// junctions' 1.2516e-45 S. ngspice loads GMIN across each junction: 2.0e-9
/// A at J1's gate, half of it from the drain.
#[test]
fn level1_jfet_loads_qspice_gate_gmin_in_the_default_dialect() {
    let deck = Netlist::parse(
        "* JFET gate GMIN\n\
         .model jn njf(vto=-2 beta=1e-4 is=1e-30)\n\
         vg g 0 dc -1 ac 1\nvd d 0 dc 0\nvs s 0 dc 0\nj1 d g s jn\n\
         vg3 g3 0 dc -1\nvd3 d3 0 dc 0\nvs3 s3 0 dc 1\nj3 d3 g3 s3 jn\n\
         vg4 g4 0 dc -1\nj4 0 g4 0 jn m=2\n\
         .options gmin=1e-9\n.end\n",
    )
    .expect("JFET deck parses");
    for (dialect, expected) in [
        (
            SpiceDialect::BestAvailable,
            [
                ("vg", 1.0e-10),
                ("vd", -1.0e-30),
                ("vs", -1.0e-10),
                ("vg3", 1.0e-10),
                ("vd3", 9.999_99e-5),
                ("vs3", -1.0e-4),
                ("vg4", 2.0e-10),
            ],
        ),
        (
            SpiceDialect::Ngspice,
            [
                ("vg", 2.0e-9),
                ("vd", -1.0e-9),
                ("vs", -1.0e-9),
                ("vg3", 3.0e-9),
                ("vd3", 9.999_9e-5),
                ("vs3", -1.000_02e-4),
                ("vg4", 4.0e-9),
            ],
        ),
    ] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            ..Default::default()
        });
        let op = engine.run_dc_op(&deck).expect("JFET deck converges");
        // QSPICE's 1e-30 A at J1's drain comes from the junction alone.
        for (branch, current) in expected {
            let actual = op.branch_current_named(branch).expect("source current");
            assert!(
                (actual - current).abs() <= 1e-9 * current.abs() + 1e-24,
                "{dialect:?} i({branch}): {actual:.12e} against {current:.12e}"
            );
        }
        let ac = engine
            .run_ac(&deck, &[1e3])
            .expect("JFET deck solves in AC");
        let gate = ac[0]
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("vg"))
            .expect("gate source");
        let admittance = -ac[0].currents[gate].re;
        let expected = match dialect {
            SpiceDialect::BestAvailable => 1.251_565_473_291e-45,
            _ => 2.0e-9,
        };
        assert!(
            (admittance - expected).abs() <= 1e-6 * expected,
            "{dialect:?} AC gate admittance {admittance:.12e} against {expected:.12e}"
        );
    }
}

#[test]
fn native_jfet_reverse_gate_current_slope_and_shot_noise_share_the_exponential_law() {
    let engine = engine();
    let q = 1.602_176_634e-19;
    let vt: f64 = 1.380_649e-23 * 300.15 / q;
    let junctions = (-0.2 / vt).exp() + (-3.2 / vt).exp();
    let leakage = 1e-9 * (2. - junctions);
    for (kind, p) in [("NJF", 1.), ("PJF", -1.)] {
        for (d, s) in [(3., 0.), (0., 3.)] {
            let netlist = Netlist::parse(&format!(
                "Reverse gate junctions\nVg g 0 {} AC 1\nVd d 0 {}\nVs s 0 {}\n\
                 J1 d g s jm\n.model jm {kind}(BETA=1e-4 VTO=-2 IS=1e-9)\n\
                 H1 out 0 Vg 1\n.options gmin=1e-9\n.temp 27\n.end\n",
                -0.2 * p,
                d * p,
                s * p
            ))
            .unwrap();
            let op = engine.run_dc_op(&netlist).unwrap();
            let current = op.branch_current_named("Vg").unwrap();
            let noise = engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "out",
                    None,
                    "Vg",
                    &[1e3],
                    300.15,
                    &NoAbort,
                )
                .unwrap();
            // The unit transresistance senses the gate. Only DC includes GMIN/10.
            for (actual, expected) in [
                (current, p * (leakage + 0.2e-10)),
                (noise[0].input_gain_magnitude, 1e-9 * junctions / vt),
                (noise[0].output_noise_density, 2. * q * leakage),
            ] {
                assert!(
                    (actual / expected - 1.).abs() < 1e-8,
                    "{kind} Vd={d}, Vs={s}, got {actual:e} vs {expected:e}"
                );
            }
        }
    }
}

/// Xyce's `DEVICE VOLTLIM=0` drops the JFET and MESFET initJct seed and
/// gate-junction limiting (N_DEV_JFET.C:1031, 1077; N_DEV_MESFET.C:1010,
/// 1056). That changes the Newton path and nothing else: a self-biased stage
/// of each solves to the operating point the limited solve reaches.
#[test]
fn jfet_and_mesfet_solve_with_voltage_limiting_disabled() {
    for (dialect, device, model) in [
        (
            SpiceDialect::BestAvailable,
            "J1 d g s jm",
            "jm NJF(vto=-2 beta=1e-3 lambda=0.01 is=1e-14)",
        ),
        (
            SpiceDialect::Xyce,
            "J1 d g s jm",
            "jm NJF(level=2 vto=-2 beta=1e-3 lambda=0.01)",
        ),
        (
            SpiceDialect::Xyce,
            "Z1 d g s jm",
            "jm NMF(level=1 vto=-2 beta=1e-3 lambda=0.01)",
        ),
    ] {
        let deck = format!(
            "FET stage with and without voltage limiting\n\
             vdd vdd 0 15\nrd vdd d 2k\nrs s 0 500\nrg g 0 1meg\n{device}\n\
             .model {model}\n.op\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("FET deck parses");
        let output = |device_voltage_limiting: bool| {
            Engine::new(SimulationConfig {
                device_voltage_limiting,
                spice_dialect: dialect,
                ..SimulationConfig::default()
            })
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| {
                panic!("{model} with VOLTLIM={device_voltage_limiting} should run: {err}")
            })
            .try_voltage_named("d")
            .expect("V(d)")
        };
        let (limited, unlimited) = (output(true), output(false));
        assert!(
            (limited - unlimited).abs() <= 1.0e-6,
            "{model}: V(d) {limited} limited, {unlimited} unlimited"
        );
    }
}
