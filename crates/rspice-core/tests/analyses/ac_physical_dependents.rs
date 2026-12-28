//! Dependent small-signal analyses must use the physical device-stamped operator.
//!
//! These public-API regressions deliberately use impedances above the former
//! blanket AC diagonal's equivalent resistance. A solver may diagnose a truly
//! singular operator, but it must not make these nonsingular circuits easier by
//! changing their transfer, noise, sensitivity, or pole locations.

use rspice_core::NoAbort;
use rspice_core::constants::K_BOLTZMANN;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

const TEMPERATURE_K: f64 = 300.15;
const HIGH_RESISTANCE_OHM: f64 = 1.0e18;
// This resistor value is high enough that a 1e-15 S blanket shunt would
// introduce a readily detectable ~2e-4 relative error in the output PSD.
const HIGH_NOISE_RESISTANCE_OHM: f64 = 1.0e11;

fn physical_engine() -> Engine {
    let mut config = SimulationConfig::default();
    // These tests qualify the authored circuit, not an explicitly requested
    // simulator shunt. Junction gmin is irrelevant to the linear fixtures but
    // is also cleared so the test contract is unambiguous.
    config.convergence_config.gmin_target = 0.0;
    config.convergence_config.junction_gmin_target = 0.0;
    Engine::try_new(config).expect("physical test configuration is valid")
}

fn node_id(engine: &Engine, netlist: &Netlist, name: &str) -> usize {
    engine
        .build_circuit(netlist)
        .expect("circuit builds")
        .get_node_by_name(name)
        .unwrap_or_else(|| panic!("node {name} exists"))
}

#[test]
fn linear_sensitivity_work_is_independent_of_the_number_of_passive_targets() {
    use rspice_core::{analysis::AcSensitivityOutput, config::PhaseTimings};
    use std::fmt::Write;
    use std::sync::Arc;

    let ladder = |changed: usize, value: f64| {
        let mut deck = String::from("ladder\nV1 x0 0 DC 1 AC 1\n");
        for i in 1..=64 {
            let r = if changed == i { value } else { 1000. };
            writeln!(deck, "R{i} x{} x{i} {r}\nC{i} x{i} 0 1n", i - 1).unwrap();
        }
        Netlist::parse(&(deck + "RL x64 0 10k\n.end\n")).unwrap()
    };
    let timings = Arc::new(PhaseTimings::default());
    let engine = Engine::new(SimulationConfig {
        phase_timings: Some(timings.clone()),
        ..Default::default()
    });
    let deck = ladder(0, 0.);
    let out = node_id(&engine, &deck, "x64");
    let output = AcSensitivityOutput::Voltage {
        positive: out,
        negative: None,
    };
    let frequencies = [1., 100., 1000.];
    let mut builds = None;
    for n in [1, 8, 32, 64] {
        let filters: Vec<_> = (1..=n).map(|i| format!("R{i}")).collect();
        timings.take();
        let ac = engine
            .run_sensitivity_ac_complete(&deck, output.clone(), &frequencies, &filters)
            .unwrap();
        let work = timings.take();
        assert_eq!(ac.sensitivities.len(), n);
        assert_eq!(work.linear_sensitivity_forward_solves, 3);
        assert_eq!(work.linear_sensitivity_transpose_solves, 3);
        let dc = engine
            .run_sensitivity_dc_complete_with_abort(&deck, output.clone(), &filters, &NoAbort)
            .unwrap();
        let dc_work = timings.take();
        assert_eq!(dc.sensitivities.len(), n);
        assert_eq!(dc_work.linear_sensitivity_forward_solves, 0);
        assert_eq!(dc_work.linear_sensitivity_transpose_solves, 1);
        let counts = (work.circuit_builds, dc_work.circuit_builds);
        assert_eq!(*builds.get_or_insert(counts), counts);

        let trace = ac.get(&format!("R{n}")).unwrap();
        let perturbed = |delta| {
            engine
                .run_ac(&ladder(n, 1000. + delta), &frequencies)
                .unwrap()
        };
        let (plus, minus) = (perturbed(0.1), perturbed(-0.1));
        for (i, derivative) in trace.absolute.iter().enumerate() {
            let high = plus[i].voltages[out - 1];
            let low = minus[i].voltages[out - 1];
            let expected = (high - low) / 0.2;
            assert!((*derivative - expected).norm() <= expected.norm() * 1e-6);
        }
        assert_relative(
            dc.get(&format!("R{n}")).unwrap().absolute,
            -10000. / 74000_f64.powi(2),
            1e-9,
            "DC divider",
        );
    }
}

fn assert_relative(actual: f64, expected: f64, relative_tolerance: f64, quantity: &str) {
    assert!(actual.is_finite(), "{quantity} is non-finite: {actual}");
    assert_ne!(expected, 0.0, "relative oracle must be nonzero");
    let relative_error = ((actual - expected) / expected).abs();
    assert!(
        relative_error <= relative_tolerance,
        "{quantity}: actual={actual:.17e}, expected={expected:.17e}, relative error={relative_error:.3e}"
    );
}

#[test]
fn projected_capacitor_currents_use_the_actual_ac_drive() {
    use rspice_core::analysis::AcSensitivityOutput;

    // V1 fixes one volt across the plates, below one ULP of V2.
    let deck = Netlist::parse(
        "Plate and shunt\nV1 c d 0 AC 1\nV2 d 0 0 AC 1e18\nC4 c d 1p Rpar=1e9\n.end\n",
    )
    .unwrap();
    let engine = physical_engine();
    let frequencies = [1., 1e3];
    let ac = engine.run_ac(&deck, &frequencies).unwrap();
    let noise = engine
        .run_noise_ports_with_abort(
            &deck,
            node_id(&engine, &deck, "c"),
            None,
            &frequencies,
            TEMPERATURE_K,
            &NoAbort,
        )
        .unwrap();
    let sensitivity = engine
        .run_sensitivity_ac_complete(
            &deck,
            AcSensitivityOutput::BranchCurrent("C4".into()),
            &frequencies,
            &["V1_AC_MAG".into()],
        )
        .unwrap();
    let index = |names: &[String]| {
        names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("c4"))
            .unwrap()
    };
    for (i, f) in frequencies.into_iter().enumerate() {
        for current in [
            ac[i].currents[index(&ac[i].branch_names)],
            noise[i].currents[index(&noise[i].branch_names)],
            sensitivity.output_values[i],
            sensitivity.get("V1_AC_MAG").unwrap().absolute[i],
        ] {
            assert_relative(current.re, 1e-9, 1e-8, "shunt");
            assert_relative(
                current.im,
                std::f64::consts::TAU * f * 1e-12,
                1e-8,
                "plates",
            );
        }
    }
}

#[test]
fn controlled_plate_and_shunt_currents_keep_the_terminal_orientation() {
    let engine = physical_engine();
    for (control, gain) in [
        ("B1 d c V={1e-18*V(x)*V(x)}", -2e-18),
        ("E1 c d x 0 0.5", 0.5),
        // No shared equation. Use the representable node difference.
        ("E1 c 0 x 0 1.000000001", 1.000000001_f64 - 1.),
    ] {
        let deck = Netlist::parse(&format!(
            "Controlled capacitor\nV1 x 0 1 AC 1\nE2 d 0 x 0 1\n{control}\n\
             C4 c d {{1p*(1+V(x))}} Rpar=1e9\n.end\n"
        ))
        .unwrap();
        let ac = &engine.run_ac(&deck, &[1.]).unwrap()[0];
        let index = ac
            .branch_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("C4"))
            .unwrap();
        let tf = engine
            .run_transfer_function_with_abort(&deck, "C4", None, true, "V1", &NoAbort)
            .unwrap();
        assert_relative(tf.gain, gain * 1e-9, 1e-9, "DC shunt");
        assert_relative(ac.currents[index].re, gain * 1e-9, 1e-9, "AC shunt");
        assert_relative(
            ac.currents[index].im,
            gain * std::f64::consts::TAU * 2e-12,
            1e-9,
            "AC plates",
        );
    }
}

#[test]
fn ac_parameter_sensitivity_with_transient_sources_matches_rc_reference() {
    // H = 1/(1+j*w*R*C). A transient waveform must not force this linear
    // derivative onto a finite-difference path that loses its low-frequency
    // resistance dependence in rounded output phasors.
    let frequencies = [1.0, 100.0, 1.0e4, 1.0e6];
    let engine = physical_engine();
    for hierarchical in [false, true] {
        for source in [
            "SIN({offset} 1 1meg) AC {drive} 30",
            "DC {offset} SIN(0 1 1meg) AC {drive} 30",
        ] {
            let network = format!("V1 in 0 {source}\nR1 in out {{rval}}\nC1 out 0 1n\n");
            let network = if hierarchical {
                format!(".subckt filter out\n{network}.ends filter\nX1 out filter\n")
            } else {
                network
            };
            let netlist = Netlist::parse(&format!(
                "AC and transient parameter directions\n\
                 .param rval=1k drive=2 offset=0.25\n{network}.end\n"
            ))
            .unwrap();
            let output = node_id(&engine, &netlist, "out");
            for (parameter, nominal) in [("rval", 1.0e3), ("drive", 2.0)] {
                let derivatives = engine
                    .run_sensitivity_ac(&netlist, output, parameter, nominal, &frequencies, None)
                    .unwrap_or_else(|error| {
                        panic!("{source}, hierarchical={hierarchical}, {parameter}: {error}")
                    });
                assert_eq!(derivatives.len(), frequencies.len());
                for (&frequency, derivative) in frequencies.iter().zip(derivatives) {
                    let omega_c = 2.0 * std::f64::consts::PI * frequency * 1.0e-9;
                    let norm_squared = 1.0 + (omega_c * 1.0e3).powi(2);
                    let expected = if parameter == "rval" {
                        -2.0 * omega_c.powi(2) * 1.0e3 / norm_squared.powf(1.5)
                    } else {
                        1.0 / norm_squared.sqrt()
                    };
                    if parameter == "rval" {
                        // The adjoint forcing uses Vin-Vout. Near DC its
                        // roundoff contributes O(epsilon*|Vin|/R) to the
                        // magnitude derivative, even as the true derivative
                        // falls with frequency squared. Bound that absolute
                        // error separately from the resolved relative error.
                        let tolerance =
                            expected.abs() * 1.0e-10 + 16.0 * f64::EPSILON * 2.0 / 1.0e3;
                        assert!(
                            derivative.is_finite() && (derivative - expected).abs() <= tolerance,
                            "{source}, hierarchical={hierarchical}, f={frequency}: \
                             d|Vout|/dR={derivative:.17e}, expected={expected:.17e}, \
                             tolerance={tolerance:.3e}"
                        );
                    } else {
                        assert_relative(derivative, expected, 1.0e-10, parameter);
                    }
                }
            }
            // AC qualification must not erase the waveform's implicit DC bias.
            assert_relative(
                engine
                    .run_sensitivity(&netlist, output, "offset", 0.25, None)
                    .unwrap(),
                1.0,
                1.0e-8,
                "DC offset sensitivity with a transient source",
            );
        }
    }
}

#[test]
fn ac_transient_source_phase_directions_match_phasor_interference() {
    let engine = physical_engine();
    for dc in ["", "DC 0.25 "] {
        for (source, reference) in [
            ("V1 a 0", "V2 out a AC 1 90"),
            ("I1 0 out", "I2 0 out AC 1 90\nR1 out 0 1"),
        ] {
            let netlist = Netlist::parse(&format!(
                "Source phase direction\n.param phase=0\n\
                 {source} {dc}SIN(0 1 1meg) AC 1 {{phase}}\n{reference}\n.end\n"
            ))
            .unwrap();
            let output = node_id(&engine, &netlist, "out");
            let derivative = engine
                .run_sensitivity_ac(&netlist, output, "phase", 0.0, &[1.0], None)
                .unwrap()[0];
            // |exp(j*phase)+j| = sqrt(2+2*sin(phase)), with source phase
            // authored in degrees and differentiated at zero.
            assert_relative(
                derivative,
                std::f64::consts::PI / 180.0 / 2.0_f64.sqrt(),
                1.0e-10,
                "AC phase sensitivity with a transient source",
            );
        }
    }
}

#[test]
fn parameter_ac_magnitude_sensitivity_reports_the_null_cusp() {
    let netlist =
        Netlist::parse("AC output null\n.param gain=1\nV1 in 0 AC 1\nE1 out 0 in 0 {gain}\n.end\n")
            .unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    // The API's nominal override is zero even though the authored value is one.
    // Vout=gain, so |Vout| has opposing one-sided derivatives at this point.
    let error = engine
        .run_sensitivity_ac(&netlist, output, "gain", 0.0, &[1.0], None)
        .expect_err("a cusp cannot be reported as zero sensitivity")
        .to_string();
    assert!(error.contains("gain"), "{error}");
    assert!(error.contains("nondifferentiable-magnitude"), "{error}");
}

#[test]
fn parameter_ac_magnitude_sensitivity_respects_the_run_budget() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::analysis::AcSensitivityOutput;
    let netlist = Netlist::parse(
        "AC study budget\n.param gain=1\nV1 in 0 AC 1\nE1 out 0 in 0 {gain}\n.end\n",
    )
    .unwrap();
    let mut config = SimulationConfig::default();
    config.resource_limits.max_batch_runs = 2;
    let engine = Engine::try_new(config).unwrap();
    let output = node_id(&engine, &netlist, "out");
    // Since 6e36744f3 ("Propagate root parameter derivatives through linear DC
    // and AC equations") this linear circuit is differentiated by one adjoint
    // solve instead of a replayed finite-difference stencil, so a two-run
    // budget no longer bounds it. That solve is still charged to the budget: a
    // study that has already spent both runs cannot buy the sensitivity run.
    assert!(matches!(
        engine.run_output_sensitivity_ac_with_abort(
            &netlist,
            AcSensitivityOutput::Voltage {
                positive: output,
                negative: None,
            },
            "gain",
            1.0,
            &[1.0],
            None,
            &mut 2,
            &NoAbort,
        ),
        Err(rspice_core::SimulationError::ResourceLimit(_))
    ));
    // Vout=gain*Vin with |Vin|=1, so d|Vout|/dgain is exactly one run's worth.
    assert_relative(
        engine
            .run_sensitivity_ac(&netlist, output, "gain", 1.0, &[1.0], None)
            .unwrap()[0],
        1.0,
        1e-12,
        "unit-gain AC magnitude sensitivity",
    );
}

#[test]
fn sensitivity_refinement_rejects_a_hidden_parameter_kink() {
    let netlist = Netlist::parse(
        "Parameter kink\n.param gain=0\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {abs(gain)}\n.end\n",
    )
    .unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    for result in [
        engine.run_sensitivity(&netlist, output, "gain", 0.0, None),
        engine
            .run_sensitivity_ac(&netlist, output, "gain", 0.0, &[1.0], None)
            .map(|values| values[0]),
    ] {
        let error = result.expect_err("opposing one-sided slopes must not masquerade as zero");
        // Since 97e921d4f ("Retain complex parameter directions through
        // definition-time bindings") the cusp is refused at the binding site
        // instead of by a disagreeing finite-difference stencil, and the
        // replayed override names the parameter in its canonical upper case.
        let message = error.to_string();
        assert!(message.to_ascii_lowercase().contains("gain"), "{message}");
        assert!(message.contains("no two-sided derivative"), "{message}");
    }
}

#[test]
fn sensitivity_expansion_preserves_the_nearby_expression_branch() {
    let deck = |gain: &str| {
        format!(
            "Nearby branch\n.param gain={gain}\nV1 in 0 DC 1 AC 1\n\
             E1 out 0 in 0 {{1+if(abs(gain)<=1e-12,gain,2*gain)}}\n.end\n"
        )
    };
    let netlist = Netlist::parse(&deck("0")).unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    // Within |gain| <= 1e-12 the authored gain is exactly 1+gain, so the local
    // slope is one; the distant branch's two must never replace it. The kink
    // in the discarded condition belongs to a selection that does not switch
    // here, so it leaves that slope defined. A central difference taken inside
    // the nearby branch is the oracle.
    let probe = |gain: &str| {
        engine
            .run_dc_op(&Netlist::parse(&deck(gain)).unwrap())
            .expect("the nearby branch solves")
            .try_voltage_named("out")
            .expect("out is solved")
    };
    assert_relative(
        (probe("1e-13") - probe("-1e-13")) / 2e-13,
        1.0,
        1e-2,
        "nearby branch finite-difference oracle",
    );
    for (derivative, quantity) in [
        (
            engine
                .run_sensitivity(&netlist, output, "gain", 0.0, None)
                .expect("the nearby branch has a local slope"),
            "nearby branch DC sensitivity",
        ),
        (
            engine
                .run_sensitivity_ac(&netlist, output, "gain", 0.0, &[1.0], None)
                .expect("the nearby branch has a local slope")[0],
            "nearby branch AC magnitude sensitivity",
        ),
    ] {
        assert_relative(derivative, 1.0, 1e-12, quantity);
    }
}

#[test]
fn sensitivity_preserves_a_dependency_kink_no_value_consumes() {
    let deck = |gain: &str| {
        format!(
            "Unconsumed dependency kink\n.param gain={gain}\n.param kink={{abs(gain)}}\n\
             V1 in 0 DC 1 AC 1\nE1 out 0 in 0 {{1+gain+if(kink>1,10,0)}}\n.end\n"
        )
    };
    let netlist = Netlist::parse(&deck("0")).unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    // `kink` is |gain|, so its own derivative at zero is undefined. The gain
    // reads it only through a comparison that is false throughout |gain| < 1,
    // which leaves the authored gain exactly 1+gain here: one definition's
    // kink cannot refuse a later binding that never consumes it. A central
    // difference inside that region is the oracle.
    let probe = |gain: &str| {
        engine
            .run_dc_op(&Netlist::parse(&deck(gain)).unwrap())
            .expect("the unswitched comparison solves")
            .try_voltage_named("out")
            .expect("out is solved")
    };
    assert_relative(
        (probe("1e-13") - probe("-1e-13")) / 2e-13,
        1.0,
        1e-2,
        "unconsumed dependency finite-difference oracle",
    );
    for (derivative, quantity) in [
        (
            engine
                .run_sensitivity(&netlist, output, "gain", 0.0, None)
                .expect("an unconsumed dependency kink leaves the slope defined"),
            "unconsumed dependency DC sensitivity",
        ),
        (
            engine
                .run_sensitivity_ac(&netlist, output, "gain", 0.0, &[1.0], None)
                .expect("an unconsumed dependency kink leaves the slope defined")[0],
            "unconsumed dependency AC magnitude sensitivity",
        ),
    ] {
        assert_relative(derivative, 1.0, 1e-12, quantity);
    }
}

#[test]
fn sensitivity_refuses_a_dependency_kink_that_reaches_the_value() {
    let netlist = Netlist::parse(
        "Consumed dependency kink\n.param gain=0\n.param kink={abs(gain)}\n\
         V1 in 0 DC 1 AC 1\nE1 out 0 in 0 {1+gain+kink}\n.end\n",
    )
    .unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    // The same two-level chain, with the kink reaching the authored gain: the
    // opposing one-sided slopes are the value's own, so the typed refusal
    // naming the dependency's cusp stands.
    for result in [
        engine.run_sensitivity(&netlist, output, "gain", 0.0, None),
        engine
            .run_sensitivity_ac(&netlist, output, "gain", 0.0, &[1.0], None)
            .map(|values| values[0]),
    ] {
        let message = result
            .expect_err("a consumed cusp must not masquerade as a defined slope")
            .to_string();
        assert!(message.to_ascii_lowercase().contains("gain"), "{message}");
        assert!(message.contains("no two-sided derivative"), "{message}");
    }
}

#[test]
fn sensitivity_replays_same_card_and_included_parameter_dependencies() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::netlist::{NetlistParseOptions, SealedSourceBundle, SealedSourceEdge};
    let parameters = ".param base=2 derived={3*base}\n";
    let circuit = "V1 in 0 DC 1 AC 1\nE1 out 0 in 0 {base+derived}\n.end\n";
    use std::io::Write;
    struct ParameterFile(std::path::PathBuf);
    impl Drop for ParameterFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let directory = std::env::temp_dir();
    let filename = format!(
        "rspice-parameter-replay-{}-{}.inc",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let path = directory.join(&filename);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let _cleanup = ParameterFile(path);
    file.write_all(parameters.as_bytes()).unwrap();
    drop(file);
    let included = Netlist::parse_with_path(
        &format!("Included dependencies\n.include {filename}\n{circuit}"),
        &directory.join("main.cir"),
    )
    .unwrap();
    let inline = Netlist::parse(&format!("Same-card dependencies\n{parameters}{circuit}")).unwrap();
    let root = directory.join("sealed.cir");
    let child = directory.join("sealed.inc");
    let source = "Sealed dependencies\n.include sealed.inc\n.end\n".to_owned();
    let bundle = SealedSourceBundle::try_new_with_edges(
        [
            (root.clone(), source.clone()),
            (
                child.clone(),
                format!("{parameters}{}", circuit.trim_end_matches(".end\n")),
            ),
        ],
        [SealedSourceEdge {
            owner: root.clone(),
            requested_path: "sealed.inc".into(),
            target: child,
        }],
    )
    .unwrap();
    let sealed = Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
        &source,
        &root,
        bundle,
        NetlistParseOptions::default(),
        &NoAbort,
    )
    .unwrap();
    let engine = physical_engine();
    for netlist in [&inline, &included, &sealed] {
        let output = node_id(&engine, netlist, "out");
        let dc = engine
            .run_sensitivity(netlist, output, "base", 2.0, None)
            .unwrap();
        let ac = engine
            .run_sensitivity_ac(netlist, output, "base", 2.0, &[1.0], None)
            .unwrap();
        assert_relative(dc, 4.0, 1e-8, "dependent parameter DC sensitivity");
        assert_relative(ac[0], 4.0, 1e-8, "dependent parameter AC sensitivity");
    }
}

#[test]
fn sensitivity_retains_the_zero_resistor_flicker_domain_boundary() {
    use rspice_core::analysis::AcSensitivityOutput;
    let netlist = Netlist::parse(
        "Zero flicker parameter\n.param noise=0\nI1 0 out DC 1 AC 1\n\
         R1 out 0 RM 1\n.model RM R(KF={noise})\n.end\n",
    )
    .unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    let probe = AcSensitivityOutput::Voltage {
        positive: output,
        negative: None,
    };
    let filters = ["RM:KF".to_owned()];
    // KF changes resistor noise, so both deterministic transfer derivatives
    // are zero, including at the nonnegative coefficient's domain boundary.
    let dc = engine
        .run_sensitivity_dc_complete_with_abort(&netlist, probe.clone(), &filters, &NoAbort)
        .unwrap();
    let ac = engine
        .run_sensitivity_ac_complete(&netlist, probe, &[1.0], &filters)
        .unwrap();
    assert_eq!(dc.get("RM:KF").unwrap().absolute, 0.0);
    assert_eq!(
        ac.get("RM:KF").unwrap().absolute,
        [rspice_core::Complex64::new(0.0, 0.0)]
    );
    assert_eq!(
        engine
            .run_sensitivity(&netlist, output, "noise", 0.0, None)
            .unwrap(),
        0.0
    );
    assert_eq!(
        engine
            .run_sensitivity_ac(&netlist, output, "noise", 0.0, &[1.0], None)
            .unwrap(),
        [0.0]
    );
}

#[test]
fn sensitivity_refinement_retains_a_level1_mos_domain_boundary() {
    let netlist = Netlist::parse(
        "MOS boundary\nVG gate 0 2\nVD drain 0 2\nVB body 0 -1\n\
         M1 drain gate 0 body NM W=1u L=1u\n.model NM NMOS(LEVEL=1 VTO=1 KP=0 GAMMA=0 PHI=0.6)\n.end\n",
    ).unwrap();
    let result = physical_engine()
        .run_sensitivity_dc_complete_with_abort(
            &netlist,
            rspice_core::analysis::AcSensitivityOutput::BranchCurrent("VD".into()),
            &["NM:KP".into()],
            &NoAbort,
        )
        .unwrap();
    // The source supplies Id = KP/2 * (Vgs - Vto)^2 at gamma=0.
    let expected = -0.5;
    assert_relative(
        result.get("NM:KP").unwrap().absolute,
        expected,
        1e-9,
        "MOS boundary derivative",
    );
}

#[test]
fn sensitivity_refinement_resolves_zero_mos_body_effect() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::analysis::AcSensitivityOutput;
    let source = "MOS body effect\n.param effect=0\nVG gate 0 DC 2 AC 1\nVD drain 0 2\nVB body 0 -1\n\
         M1 drain gate 0 body NM W=1u L=1u\n.model NM NMOS(LEVEL=1 VTO=1 KP=1m GAMMA=0 PHI=0.6)\n.end\n";
    let netlist = Netlist::parse(source).unwrap();
    let engine = physical_engine();
    let output = AcSensitivityOutput::BranchCurrent("VD".into());
    let filters = ["NM:GAMMA".to_owned()];
    let dc = engine
        .run_sensitivity_dc_complete_with_abort(&netlist, output.clone(), &filters, &NoAbort)
        .unwrap();
    let ac = engine
        .run_sensitivity_ac_complete(&netlist, output.clone(), &[1.0, 1e9], &filters)
        .unwrap();
    // In saturation Id = KP/2*(Vgs-Vto-gamma*body_shift)^2 and gm = KP*(Vgs-Vth).
    // Vgs-Vto=1, so these two source-current derivatives have the same value.
    let expected = 1e-3 * (1.6_f64.sqrt() - 0.6_f64.sqrt());
    assert_relative(
        dc.get("NM:GAMMA").unwrap().absolute,
        expected,
        1e-5,
        "DC body effect sensitivity",
    );
    for derivative in &ac.get("NM:GAMMA").unwrap().absolute {
        assert_relative(derivative.re, expected, 1e-5, "AC body effect sensitivity");
        assert_eq!(derivative.im, 0.0);
    }
    let parameterized = Netlist::parse(&source.replace("GAMMA=0", "GAMMA={effect}")).unwrap();
    for delta in [None, Some(1e-3)] {
        let mut runs = 0;
        let dc = engine
            .run_output_sensitivity_with_abort(
                &parameterized,
                output.clone(),
                "effect",
                0.0,
                delta,
                &mut runs,
                &NoAbort,
            )
            .unwrap();
        let ac = engine
            .run_output_sensitivity_ac_with_abort(
                &parameterized,
                output.clone(),
                "effect",
                0.0,
                &[1.0, 1e9],
                delta,
                &mut runs,
                &NoAbort,
            )
            .unwrap();
        assert_relative(dc, expected, 1e-5, "authored DC body effect sensitivity");
        for derivative in ac {
            assert_relative(
                derivative.value().unwrap(),
                -expected,
                1e-5,
                "authored AC magnitude body effect sensitivity",
            );
        }
    }
}

#[test]
fn sensitivity_refinement_rejects_unclassified_circuit_failures() {
    let netlist = Netlist::parse(
        "Invalid trial\n.param gain=0\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {1+gain}\n\
         VFAIL conflict 0 1\nRFAIL conflict 0 {if(gain<0,0,1)}\n.end\n",
    )
    .unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    for result in [
        engine.run_sensitivity(&netlist, output, "gain", 0.0, None),
        engine
            .run_sensitivity_ac(&netlist, output, "gain", 0.0, &[1.0], None)
            .map(|values| values[0]),
    ] {
        let error = result.expect_err("an inconsistent circuit does not establish a domain bound");
        let message = error.to_string();
        // RFAIL steps from 0 to 1 exactly at gain=0, so its value has no
        // two-sided derivative there. Since 97e921d4f ("Retain complex
        // parameter directions through definition-time bindings") that is
        // refused at the owning card instead of being inferred from a replayed
        // trial that fails to build; the refinement driver's own reading of an
        // unclassified trial failure is covered by
        // `refinement_does_not_treat_failed_trials_as_parameter_boundaries`.
        assert!(message.contains("RFAIL"), "{message}");
        assert!(
            message.contains("no two-sided parameter derivative"),
            "{message}"
        );
    }
}

#[test]
fn sensitivity_refinement_resolves_curvature_and_smooth_stationary_points() {
    let engine = physical_engine();
    for (expression, nominal, expected) in [
        ("exp(100*gain)", 1.0, 100.0 * 100.0_f64.exp()),
        ("gain*gain", 0.0, 0.0),
    ] {
        let netlist = Netlist::parse(&format!(
            "Parameter curvature\n.param gain={nominal}\nV1 in 0 DC 1 AC 1\nE1 out 0 in 0 {{{expression}}}\n.end\n"
        )).unwrap();
        let output = node_id(&engine, &netlist, "out");
        for derivative in [
            engine
                .run_sensitivity(&netlist, output, "gain", nominal, None)
                .unwrap(),
            engine
                .run_sensitivity_ac(&netlist, output, "gain", nominal, &[1.0], None)
                .unwrap()[0],
        ] {
            if expected == 0.0 {
                assert_eq!(derivative, 0.0);
            } else {
                assert_relative(derivative, expected, 1e-5, "refined sensitivity");
            }
        }
    }
}

#[test]
fn sensitivity_refinement_uses_finite_stencils_at_the_binary64_boundary() {
    let engine = physical_engine();
    let netlist = Netlist::parse(&format!(
        "Finite parameter boundary\n.param drive={}\nV1 out 0 {{drive}}\n.end\n",
        f64::MAX
    ))
    .unwrap();
    let output = node_id(&engine, &netlist, "out");
    assert_relative(
        engine
            .run_sensitivity(&netlist, output, "drive", f64::MAX, None)
            .unwrap(),
        1.0,
        2e-12,
        "boundary sensitivity",
    );
    let complete = engine
        .run_sensitivity_dc_complete_with_abort(
            &netlist,
            rspice_core::analysis::AcSensitivityOutput::Voltage {
                positive: output,
                negative: None,
            },
            &["V1".to_owned()],
            &NoAbort,
        )
        .unwrap();
    assert_relative(
        complete.get("V1").unwrap().absolute,
        1.0,
        2e-12,
        "complete boundary sensitivity",
    );
}

#[test]
fn parameter_ac_magnitude_sensitivity_projects_at_the_nominal_point() {
    let netlist = Netlist::parse(
        "AC near an output null\n.param gain=1\nV1 in 0 AC 1 60\nE1 out 0 in 0 {gain}\n.end\n",
    )
    .unwrap();
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");
    for nominal in [-1e-4_f64, 1e-4] {
        // The complex transfer is exactly linear even when the stencil crosses
        // its null. Differencing magnitudes gives +/-0.1 instead of +/-1.
        let derivative = engine
            .run_sensitivity_ac(&netlist, output, "gain", nominal, &[1.0], Some(1e-3))
            .unwrap()[0];
        assert_relative(derivative, nominal.signum(), 2e-12, "magnitude derivative");
    }

    let stationary = Netlist::parse(
        "Smooth zero magnitude\n.param gain=1\nV1 in 0 AC 1\nE1 out 0 in 0 {gain*gain}\n.end\n",
    )
    .unwrap();
    let derivative = engine
        .run_sensitivity_ac(&stationary, output, "gain", 0.0, &[1.0], None)
        .unwrap();
    assert_eq!(derivative, [0.0], "|gain squared| has a zero derivative");
}

#[test]
fn ideal_voltage_short_has_exactly_zero_output_noise() {
    let netlist = Netlist::parse(
        "* an ideal voltage source shorts every parallel noise source\n\
         VCLAMP out 0 DC 0\n\
         RNOISE out 0 1k\n\
         .end\n",
    )
    .expect("noise deck parses");
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");

    let result = engine
        .run_noise_ports_with_abort(&netlist, output, None, &[1.0e3], TEMPERATURE_K, &NoAbort)
        .expect("noise analysis solves");

    assert_eq!(result.len(), 1);
    // V(out)=0 is an exact ideal-source branch equation. Therefore every
    // parallel current-noise transfer is exactly zero and S_v,out = 0 V²/Hz.
    assert_eq!(result[0].output_noise_density, 0.0);
}

#[test]
fn high_impedance_resistor_noise_is_four_k_t_r() {
    let netlist = Netlist::parse(
        "* open-circuit resistor thermal-noise voltage\n\
         RNOISE out 0 1e11\n\
         .end\n",
    )
    .expect("noise deck parses");
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");

    let result = engine
        .run_noise_ports_with_abort(&netlist, output, None, &[1.0e3], TEMPERATURE_K, &NoAbort)
        .expect("noise analysis solves");
    let expected_psd = 4.0 * K_BOLTZMANN * TEMPERATURE_K * HIGH_NOISE_RESISTANCE_OHM;

    assert_eq!(result.len(), 1);
    // A resistor has Norton PSD 4kT/R A²/Hz and transfer R V/A, hence
    // S_v,out = (4kT/R) R² = 4kTR V²/Hz.
    assert_relative(
        result[0].output_noise_density,
        expected_psd,
        1.0e-12,
        "high-Z resistor output-noise PSD",
    );
}

#[test]
fn adjoint_sensitivity_preserves_extreme_resistors_and_small_outputs() {
    let engine = physical_engine();
    for (resistance, current) in [
        (1e-200, 1e200),
        (1e-20, 1e20),
        (1.0, 1e-200),
        (1e200, 1e-200),
    ] {
        let netlist = Netlist::parse(&format!(
            "Scaled resistor sensitivity\nI1 0 out {current:e}\nR1 out 0 {resistance:e}\n.end\n"
        ))
        .unwrap();
        let result = engine
            .run_sensitivity_linearized(&netlist, 1, None)
            .unwrap();
        assert_relative(result.output_value, current * resistance, 2e-12, "V=IR");
        let resistor = result
            .get("R1")
            .expect("finite nonzero conductance must remain eligible");
        assert_relative(resistor.absolute, current, 2e-12, "dV/dR=I");
        assert_relative(
            resistor.normalized.value().unwrap(),
            1.0,
            2e-12,
            "normalized resistance derivative",
        );
        let source = result.get("I1").unwrap();
        assert_relative(source.absolute, resistance, 2e-12, "dV/dI=R");
        assert_relative(
            source.normalized.value().unwrap(),
            1.0,
            2e-12,
            "normalized source derivative",
        );
    }
}

#[test]
fn high_impedance_adjoint_sensitivity_matches_closed_form() {
    let netlist = Netlist::parse(
        "* one-node high-Z adjoint oracle\n\
         IBIAS 0 out DC 1e-18\n\
         RLOAD out 0 1e18\n\
         .end\n",
    )
    .expect("sensitivity deck parses");
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");

    let result = engine
        .run_sensitivity_linearized(&netlist, output, None)
        .expect("linearized adjoint sensitivity solves");

    // V = I R = 1 V, so dV/dR = I and dV/dI = R. The corresponding
    // dimensionless normalized sensitivities are both exactly one.
    assert_relative(result.output_value, 1.0, 1.0e-12, "DC output voltage");
    let resistor = result.get("RLOAD").expect("resistor sensitivity");
    assert_relative(resistor.absolute, 1.0e-18, 1.0e-10, "dV(out)/dRLOAD");
    assert_relative(
        resistor.normalized.value().unwrap(),
        1.0,
        1.0e-10,
        "normalized RLOAD sensitivity",
    );
    let source = result.get("IBIAS").expect("source sensitivity");
    assert_relative(
        source.absolute,
        HIGH_RESISTANCE_OHM,
        1.0e-10,
        "dV(out)/dIBIAS",
    );
    assert_relative(
        source.normalized.value().unwrap(),
        1.0,
        1.0e-10,
        "normalized IBIAS sensitivity",
    );
}

#[test]
fn high_impedance_transfer_function_is_unperturbed() {
    let netlist = Netlist::parse(
        "* one-node high-Z transimpedance\n\
         IIN 0 out DC 0\n\
         RLOAD out 0 1e18\n\
         .end\n",
    )
    .expect("transfer-function deck parses");
    let engine = physical_engine();

    let result = engine
        .run_transfer_function_with_abort(&netlist, "out", None, false, "iin", &NoAbort)
        .expect("transfer-function analysis solves");

    // A unit input current develops Vout = Iin R. The same lone resistor is
    // both the input impedance seen by IIN and the output impedance seen by
    // the independent output test current.
    assert_relative(
        result.gain,
        HIGH_RESISTANCE_OHM,
        1.0e-12,
        "transimpedance gain",
    );
    assert_relative(
        result.input_impedance,
        HIGH_RESISTANCE_OHM,
        1.0e-12,
        "input impedance",
    );
    assert_relative(
        result.output_impedance,
        HIGH_RESISTANCE_OHM,
        1.0e-12,
        "output impedance",
    );
}

#[test]
fn high_impedance_rc_pole_remains_at_minus_one_over_rc() {
    let netlist = Netlist::parse(
        "* one-state high-Z RC pole\n\
         IIN 0 out DC 0 AC 1\n\
         RLOAD out 0 1e18\n\
         CLOAD out 0 1\n\
         .end\n",
    )
    .expect("pole-zero deck parses");
    let engine = physical_engine();
    let output = node_id(&engine, &netlist, "out");

    let result = engine
        .run_pz(&netlist, output, output)
        .expect("pole-zero analysis solves");

    assert_eq!(result.poles.len(), 1, "poles={:?}", result.poles);
    let pole = result.poles[0];
    // For Y(s)=1/R+sC, the natural root is s=-1/(RC)=-1e-18 rad/s.
    assert_relative(pole.re, -1.0e-18, 1.0e-10, "RC pole real part");
    assert_eq!(pole.im, 0.0, "the first-order passive pole must be real");
}
