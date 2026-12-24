//! Where a compact BJT model's equations come from, and what happens when
//! this build does not carry them.
//!
//! HICUM and MEXTRAM are delivered by the Verilog-A model program: RSpice owns
//! the parser/routing, the result identity, and the analysis-capability
//! integration for them, and never a hand-written approximation of their
//! equations. A `.MODEL` card naming one of those families therefore has
//! exactly two outcomes — it routes to the compiled generated module, or it is
//! refused with a rejection that names the module and the feature that
//! supplies it. It must never fall back to the native Gummel-Poon or VBIC
//! equations, which are a different model.

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn bjt_deck(model_card: &str) -> String {
    format!(
        "* compact-model routing boundary\n\
         VCC c 0 DC 2\n\
         VB b 0 DC 0.7\n\
         RB b bx 1k\n\
         Q1 c bx 0 qmod\n\
         {model_card}\n\
         .end\n"
    )
}

/// Whether this build compiled one generated module, so a case that tests the
/// refusal can step aside when the module is actually present.
fn module_is_compiled(module: &str) -> bool {
    #[cfg(feature = "veriloga-builtins-base")]
    {
        rspice_core::device::veriloga_builtins::builtins::builtin_names()
            .iter()
            .any(|name| name.eq_ignore_ascii_case(module))
    }
    #[cfg(not(feature = "veriloga-builtins-base"))]
    {
        let _ = module;
        false
    }
}

fn build_error(model_card: &str) -> String {
    let netlist = Netlist::parse(&bjt_deck(model_card)).expect("routing fixture parses");
    engine()
        .build_circuit(&netlist)
        .expect_err("a model this build does not carry must be refused")
        .to_string()
}

/// Every Verilog-A-delivered BJT family this build does not compile is refused
/// by name, whichever alias the deck used for the model type, and one it
/// compiles takes the card.
#[test]
fn a_verilog_a_delivered_bjt_family_names_its_module_and_feature() {
    let cases = [
        (
            ".model qmod HICUML2 ()",
            "HICUM/L2",
            "hicumL2va",
            "veriloga-model-hicuml2va",
        ),
        (
            ".model qmod hicumL2va ()",
            "HICUM/L2",
            "hicumL2va",
            "veriloga-model-hicuml2va",
        ),
        (
            ".model qmod HICUML0 ()",
            "HICUM/L0",
            "hicumL0va",
            "veriloga-model-hicuml0va",
        ),
        (
            ".model qmod MEXTRAM505 ()",
            "MEXTRAM 505",
            "bjt505_va",
            "veriloga-model-bjt505-va",
        ),
        (
            ".model qmod BJT505T_VA ()",
            "MEXTRAM 505 self-heating",
            "bjt505t_va",
            "veriloga-model-bjt505t-va",
        ),
        (
            ".model qmod MEXTRAM504 ()",
            "MEXTRAM 504",
            "bjt504va",
            "veriloga-model-bjt504va",
        ),
        (
            ".model qmod BJT504TVA ()",
            "MEXTRAM 504 self-heating",
            "bjt504tva",
            "veriloga-model-bjt504tva",
        ),
    ];

    for (model_card, family, module, feature) in cases {
        // A build that compiled this module routes the card to it instead of
        // refusing it.
        if module_is_compiled(module) {
            let netlist = Netlist::parse(&bjt_deck(model_card)).expect("routing fixture parses");
            if let Err(error) = engine().build_circuit(&netlist) {
                panic!("{model_card}: a compiled {module} must take the card: {error}");
            }
            continue;
        }
        let message = build_error(model_card);
        assert!(
            message.contains(family),
            "{model_card}: the rejection must name the compact-model family: {message}"
        );
        assert!(
            message.contains(module),
            "{model_card}: the rejection must name the generated module: {message}"
        );
        assert!(
            message.contains(feature),
            "{model_card}: the rejection must name the feature that supplies it: {message}"
        );
        assert!(
            message.contains("Verilog-A model program")
                && message.contains("not compiled into this build"),
            "{model_card}: the rejection must say who owns the model and why it is absent: {message}"
        );
        assert!(
            message.contains("must not fall back"),
            "{model_card}: the rejection must forbid substituting another BJT model: {message}"
        );
        assert!(
            !message.contains("expected NPN, PNP, or LPNP"),
            "{model_card}: a delivered compact model is not a malformed type name: {message}"
        );
    }
}

/// A model type nobody delivers still reads as a malformed card, so the new
/// boundary did not swallow the ordinary diagnostic.
#[test]
fn an_unknown_bjt_model_type_still_reads_as_a_malformed_card() {
    let message = build_error(".model qmod NOTABJT ()");
    assert!(
        message.contains("incompatible type") && message.contains("expected NPN, PNP, or LPNP"),
        "an unrecognized type must keep its own diagnostic: {message}"
    );
}

/// The self-heating MEXTRAM variant is a separately compiled module, so it has
/// its own routing identity: `MEXTRAM505T` must select `bjt505t_va` and not
/// the isothermal `bjt505_va`.
#[cfg(feature = "veriloga-model-bjt505t-va")]
#[test]
fn the_self_heating_mextram_card_routes_to_its_own_module() {
    let deck = "\
* MEXTRAM 505 with self-heating
VCC c 0 DC 1
VB b 0 DC 0
RB b bx 10k
RC c cx 1k
Q1 cx bx 0 0 qmod
.model qmod MEXTRAM505T ()
.end
";
    let netlist = Netlist::parse(deck).expect("self-heating MEXTRAM deck parses");
    let circuit = engine()
        .build_circuit(&netlist)
        .expect("MEXTRAM505T builds through its own generated module");
    assert!(circuit.has_generated_veriloga_devices());
    let report = circuit.device_op_report();
    let entries = report
        .entries
        .iter()
        .filter(|entry| entry.name.eq_ignore_ascii_case("Q1"))
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].device_kind.to_ascii_uppercase(),
        "BJT505T_VA",
        "the self-heating card must not route to the isothermal module"
    );
}

/// A built-in self-heating model's thermal terminal sits on a net whose value
/// is a temperature, listed in kelvin as a runtime module's is.
#[cfg(feature = "veriloga-model-bjt505t-va")]
#[test]
fn a_built_in_thermal_net_is_listed_in_kelvin() {
    let deck = "\
* MEXTRAM 505 self-heating, thermal net on the card
VCC c 0 DC 1
VB b 0 DC 0
RB b bx 10k
RC c cx 1k
Q1 cx bx 0 0 dt qmod
RT dt 0 1G
.model qmod MEXTRAM505T ()
.op
.end
";
    let netlist = Netlist::parse(deck).expect("self-heating MEXTRAM deck parses");
    let result = engine()
        .run_dc_op(&netlist)
        .expect("operating point solves");
    let signals = rspice_core::execution::operating_point_projection_signals(&result)
        .expect("the operating point lists its values");
    let unit = |name: &str| {
        signals
            .iter()
            .find(|signal| {
                signal
                    .descriptor()
                    .display_name()
                    .eq_ignore_ascii_case(name)
            })
            .unwrap_or_else(|| panic!("{name} is not listed"))
            .descriptor()
            .unit()
            .symbol()
    };
    assert_eq!(unit("V(dt)"), "K");
    assert_eq!(unit("V(cx)"), "V");
}

/// Xyce registers Mextram 504.12.1 as Q LEVEL=504. Under the Xyce dialect a
/// LEVEL=504 card runs that release's own module, a PNP card as a PNP, and is
/// never handed to Mextram 505.
#[cfg(feature = "veriloga-model-bjt504va")]
#[test]
fn an_xyce_level_504_card_runs_mextram_504_with_the_card_polarity() {
    use rspice_core::engine::SpiceDialect;
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let mut collector_currents = Vec::new();
    for (polarity, vcc, vb) in [("NPN", 1.0, 0.75), ("PNP", -1.0, -0.75)] {
        let deck = format!(
            "* Xyce Mextram 504 by level
             VCC c 0 DC {vcc}
             VB b 0 DC {vb}
             Q1 c b 0 0 qmod
             .model qmod {polarity} LEVEL=504
             .end
"
        );
        let netlist = Netlist::parse(&deck).expect("Mextram 504 deck parses");
        let circuit = engine
            .build_circuit(&netlist)
            .expect("an Xyce LEVEL=504 card builds through the generated backend");
        let report = circuit.device_op_report();
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("Q1"))
            .expect("Q1 is reported");
        assert_eq!(entry.device_kind.to_ascii_uppercase(), "BJT504VA");
        let op = engine
            .run_dc_op(&netlist)
            .expect("the Mextram 504 operating point solves");
        let current = op
            .branch_currents
            .iter()
            .zip(&op.branch_names)
            .find(|(_, name)| name.eq_ignore_ascii_case("VCC"))
            .map(|(current, _)| *current)
            .expect("VCC branch current");
        collector_currents.push(current);
    }
    // A forward-biased NPN draws collector current out of VCC's positive
    // terminal and the mirrored PNP returns it: the two currents are equal and
    // opposite only if the PNP card ran with TYPE=-1.
    assert!(
        collector_currents[0].abs() > 1.0e-9,
        "{collector_currents:?}"
    );
    assert!(
        (collector_currents[0] + collector_currents[1]).abs()
            <= 1.0e-9 * collector_currents[0].abs(),
        "NPN and PNP Mextram 504 must mirror: {collector_currents:?}"
    );
}

/// A common-emitter stage, its base fed through 470 kOhm, for the
/// `DEVICE VOLTLIM=0` checks against Xyce 7.10.
#[cfg(any(
    feature = "veriloga-model-bjt504va",
    all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t"
    )
))]
fn voltlim_stage(card: &str) -> Netlist {
    Netlist::parse(&format!(
        "Generated BJT common emitter\nVCC vcc 0 5\nVBB vbb 0 5\nRC vcc c 1k\nRB vbb b 470k\n{card}\n.end\n"
    ))
    .expect("the common-emitter stage parses")
}

/// The stage's v(c) and v(b) in the Xyce dialect, with voltage limiting on
/// or off.
#[cfg(any(
    feature = "veriloga-model-bjt504va",
    all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t"
    )
))]
fn voltlim_stage_bias(card: &str, device_voltage_limiting: bool) -> [f64; 2] {
    let result = Engine::new(SimulationConfig {
        spice_dialect: rspice_core::engine::SpiceDialect::Xyce,
        device_voltage_limiting,
        ..SimulationConfig::default()
    })
    .run_dc_op(&voltlim_stage(card))
    .unwrap_or_else(|err| panic!("{card} with VOLTLIM={device_voltage_limiting}: {err}"));
    ["c", "b"].map(|node| result.try_voltage_named(node).expect("v(c) and v(b)"))
}

/// Each of RSpice's v(c) and v(b) with the option at 0 within 1e-5 of Xyce
/// 7.10's, which stops its unlimited Newton a few microvolts from where it
/// stops its limited one, and within 1e-5 V of RSpice's own limited solve.
#[cfg(any(
    feature = "veriloga-model-bjt504va",
    all(
        feature = "veriloga-model-vbic13",
        feature = "veriloga-model-vbic13-3t-et",
        feature = "veriloga-model-vbic13-4t"
    )
))]
fn assert_voltlim_stage_matches(card: &str, xyce: [f64; 2]) {
    let unlimited = voltlim_stage_bias(card, false);
    let limited = voltlim_stage_bias(card, true);
    for (index, node) in ["c", "b"].into_iter().enumerate() {
        assert!(
            (unlimited[index] - xyce[index]).abs() <= 1.0e-5 * xyce[index].abs(),
            "{card}: v({node}) {} with VOLTLIM=0, Xyce 7.10 {}",
            unlimited[index],
            xyce[index]
        );
        assert!(
            (unlimited[index] - limited[index]).abs() <= 1.0e-5,
            "{card}: v({node}) {} unlimited, {} limited",
            unlimited[index],
            limited[index]
        );
    }
}

/// Xyce's `DEVICE VOLTLIM=0` turns off every `$limit` its Mextram 504
/// evaluates (N_DEV_ADMSbjt504va.C:4623-4695): the stage solves to Xyce
/// 7.10's operating point with the option at 0.
#[cfg(feature = "veriloga-model-bjt504va")]
#[test]
fn an_xyce_level_504_card_solves_with_voltage_limiting_disabled() {
    // Xyce 7.10, `.options device voltlim=0`, v(c) and v(b).
    assert_voltlim_stage_matches(
        "Q1 c b 0 0 qm\n.model qm NPN LEVEL=504",
        [3.67748786, 0.828776069],
    );
}

/// Xyce's PSP LEVELs reach the PSP releases it registers them for, and a
/// PMOS card runs as a PMOS. PSP's defaults are not polarity-symmetric, so
/// the default NMOS at +1 V and PMOS at -1 V draw different currents; each
/// must be the one Xyce 7.10 draws for the same card.
#[cfg(all(
    feature = "veriloga-model-psp102va",
    feature = "veriloga-model-psp103va",
    feature = "veriloga-model-psp103tva"
))]
#[test]
fn xyce_psp_levels_run_their_release_with_the_card_polarity() {
    use rspice_core::engine::SpiceDialect;
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    for (level, module, xyce) in [
        ("102", "PSP102VA", [-5.58343334e-5, 5.33090534e-5]),
        ("103", "PSP103VA", [-1.11098110e-4, 1.05259187e-4]),
        ("1031", "PSP103TVA", [-1.11098110e-4, 1.05259187e-4]),
    ] {
        let mut drain_currents = Vec::new();
        // PSP103TVA has a fifth, thermal terminal.
        let thermal = if level == "1031" { " t" } else { "" };
        for (polarity, v) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            let deck = format!(
                "* Xyce PSP by level
                 VD d 0 DC {v}
                 VG g 0 DC {v}
                 M1 d g 0 0{thermal} mmod W=1u L=1u
                 .model mmod {polarity} LEVEL={level}
                 .end
"
            );
            let netlist = Netlist::parse(&deck).expect("PSP deck parses");
            let circuit = engine
                .build_circuit(&netlist)
                .expect("an Xyce PSP LEVEL card builds through the generated backend");
            let report = circuit.device_op_report();
            let entry = report
                .entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case("M1"))
                .expect("M1 is reported");
            assert_eq!(
                entry.device_kind.to_ascii_uppercase(),
                module,
                "LEVEL={level}"
            );
            let op = engine
                .run_dc_op(&netlist)
                .expect("the PSP operating point solves");
            let current = op
                .branch_currents
                .iter()
                .zip(&op.branch_names)
                .find(|(_, name)| name.eq_ignore_ascii_case("VD"))
                .map(|(current, _)| *current)
                .expect("VD branch current");
            drain_currents.push(current);
        }
        for (current, expected) in drain_currents.iter().zip(xyce) {
            assert!(
                (current - expected).abs() <= 1.0e-6 * expected.abs(),
                "LEVEL={level}: {drain_currents:?}, Xyce draws {xyce:?}"
            );
        }
    }
}

#[cfg(feature = "veriloga-model-bjt505-va")]
mod compiled_mextram {
    use super::*;
    use rspice_core::analysis::PssConfig;
    use rspice_core::analysis::harmonic_balance::HbConfig;
    use rspice_core::device::veriloga_builtins::builtins;

    const MEXTRAM_DECK: &str = "\
* MEXTRAM 505 routed to its compiled generated module
VCC c 0 DC 1
VB b 0 DC 0 AC 1 SIN(0 0.01 1meg)
RB b bx 10k
RC c cx 1k
Q1 cx bx 0 0 qmod
.model qmod MEXTRAM505 ()
.end
";

    fn netlist() -> Netlist {
        Netlist::parse(MEXTRAM_DECK).expect("MEXTRAM routing deck parses")
    }

    /// The card selects the compiled module and nothing else: no native BJT is
    /// created alongside it, and the operating-point report identifies the
    /// generated device by its module name.
    #[test]
    fn a_mextram_card_routes_to_the_compiled_generated_module() {
        assert!(
            builtins::builtin_names()
                .iter()
                .any(|name| name.eq_ignore_ascii_case("bjt505_va")),
            "the MEXTRAM 505 generated artifact must be compiled under its feature"
        );

        let circuit = engine()
            .build_circuit(&netlist())
            .expect("a MEXTRAM 505 card builds through the generated backend");
        assert!(circuit.has_generated_veriloga_devices());
        let report = circuit.device_op_report();
        let entries = report
            .entries
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case("Q1"))
            .collect::<Vec<_>>();
        assert_eq!(
            entries.len(),
            1,
            "MEXTRAM 505 must produce exactly one device report, not a generated model plus a \
             native BJT"
        );
        assert_eq!(
            entries[0].device_kind.to_ascii_uppercase(),
            "BJT505_VA",
            "the report must identify the generated module that owns the equations"
        );
    }

    #[test]
    fn op_ac_and_tran_results_retain_the_authored_signal_identity() {
        let netlist = netlist();
        let op = engine()
            .run_dc_op(&netlist)
            .expect("the routed MEXTRAM operating point solves");
        for node in ["C", "B", "BX", "CX"] {
            assert!(
                op.node_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(node)),
                "the operating point must retain node '{node}': {:?}",
                op.node_names
            );
        }
        assert!(op.node_voltages.iter().all(|value| value.is_finite()));

        let ac = engine()
            .run_ac(&netlist, &[1.0e3, 1.0e6])
            .expect("the routed MEXTRAM small-signal sweep solves");
        assert_eq!(ac.len(), 2);
        for point in &ac {
            assert!(
                point
                    .node_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case("CX")),
                "each AC point must retain the authored output node"
            );
            assert!(
                point
                    .voltages
                    .iter()
                    .all(|value| value.re.is_finite() && value.im.is_finite())
            );
        }

        let tran = engine()
            .run_tran(&netlist, 3.0e-6, 1.0e-8)
            .expect("the routed MEXTRAM transient solves");
        assert!(tran.time.len() > 10);
        assert!(
            tran.node_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case("CX")),
            "the transient result must retain the authored output node"
        );
    }

    /// The periodic analyses answer from the declared capability table:
    /// harmonic balance carries the `ddt` MEXTRAM scales by a bias-dependent
    /// quantity as an unknown of its own, and shooting integrates it as a
    /// charge; each solves the routed transistor at its authored nodes, and
    /// they agree on the carrier under the model walk's shooting allowance,
    /// the DC term and first three harmonics each within 1e-3 of the
    /// fundamental (1.2e-5 at worst, on the fundamental).
    #[test]
    fn the_periodic_analyses_answer_a_generated_compact_model_by_capability() {
        use num_complex::Complex64;
        let netlist = netlist();
        let hb = engine()
            .run_hb(
                &netlist,
                HbConfig::new(1.0e6).with_harmonics(8).with_tolerance(1e-9),
            )
            .unwrap_or_else(|error| panic!("harmonic balance solves MEXTRAM: {error}"));
        let balanced = &hb
            .result
            .spectral_voltages
            .iter()
            .find(|voltage| voltage.node_name.eq_ignore_ascii_case("CX"))
            .expect("harmonic balance must retain the authored output node")
            .coefficients;
        assert!(
            balanced
                .iter()
                .all(|value| value.re.is_finite() && value.im.is_finite())
                && balanced[1].norm() > 0.0,
            "the output carries the drive's fundamental: {balanced:?}"
        );

        const POINTS: usize = 512;
        let pss = engine()
            .run_pss(
                &netlist,
                PssConfig::new(1.0e6)
                    .with_points_per_period(POINTS)
                    .with_tstab_periods(0)
                    .with_tolerance(1.0e-9),
            )
            .unwrap_or_else(|error| panic!("shooting solves MEXTRAM: {error}"))
            .result;
        let index = pss
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("CX"))
            .expect("shooting must retain the authored output node");
        let (time, values) = (&pss.time, &pss.waveforms[index].values);
        let at = |t: f64| {
            let next = time.partition_point(|&s| s < t).clamp(1, time.len() - 1);
            let (t0, t1) = (time[next - 1], time[next]);
            values[next - 1] + (values[next] - values[next - 1]) * (t - t0) / (t1 - t0)
        };
        let start = time[time.len() - 1] - pss.period;
        let shot: Vec<Complex64> = (0..=3)
            .map(|k| {
                let sum: Complex64 = (0..POINTS)
                    .map(|n| {
                        let phase = n as f64 / POINTS as f64;
                        at(start + phase * pss.period)
                            * Complex64::from_polar(1.0, -std::f64::consts::TAU * k as f64 * phase)
                    })
                    .sum();
                sum * if k == 0 { 1.0 } else { 2.0 } / POINTS as f64
            })
            .collect();
        let fundamental = shot[1].norm();
        for (k, (s, b)) in shot.iter().zip(balanced).enumerate() {
            assert!(
                (s - b).norm() <= 1e-3 * fundamental,
                "harmonic {k}: shooting {s} against harmonic balance {b} \
                 (fundamental {fundamental})"
            );
        }
    }
}

#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-3t-et",
    feature = "veriloga-model-vbic13-4t"
))]
mod xyce_vbic_generated {
    use super::*;
    use rspice_core::config::NumericalPolicy;
    use rspice_core::engine::{ConvergenceConfig, SpiceDialect};

    #[test]
    fn multiplier_aliases_match_parallel_devices_in_dc_and_ac() {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            convergence_config: ConvergenceConfig {
                // A circuit-level shunt does not scale with device count.
                gmin_target: 0.0,
                ..Default::default()
            },
            ..Default::default()
        });
        for (level, extra) in [(11, ""), (11, " th"), (12, " 0"), (12, " 0 th")] {
            let deck = |parameters: &str| {
                Netlist::parse(&format!(
                "Generated VBIC multiplicity\nVc c 0 1.5\nVb b 0 DC 0.6 AC 1\nVth th 0 0\n\
                 .param scale_a=2 scale_m=3\n\
                 Q1 c b 0{extra} vm SW_ET=0 {parameters}\n\
                 .model vm NPN LEVEL={level} IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=10 RBX=10 RBI=10 RE=10 RBP=10 RS=10 CJE=1p CJC=1p\n.end\n"
            )).unwrap()
            };
            let solve = |parameters: &str| {
                let netlist = deck(parameters);
                (
                    engine.run_dc_op(&netlist).unwrap(),
                    engine.run_ac(&netlist, &[1e7]).unwrap(),
                )
            };
            // ngspice-46's VBIC takes area and m as instance parameters and
            // gives 6.000x the unit current for area=2 m=3 (positional area
            // too). MULT is another name for M.
            for (parameters, reference, factor) in [
                ("AREA=2 M=3", "M=1", 6.0),
                ("2 M=3", "M=1", 6.0),
                ("AREA={scale_a} M={scale_m}", "M=1", 6.0),
                ("MULT=4", "M=4", 1.0),
            ] {
                let (dc_unit, ac_unit) = solve(reference);
                let (dc, ac) = solve(parameters);
                for branch in ["VC", "VB"] {
                    let expected = factor * dc_unit.branch_current_named(branch).unwrap();
                    let actual = dc.branch_current_named(branch).unwrap();
                    assert!(
                        (actual - expected).abs() <= 1e-8 * expected.abs().max(1e-20),
                        "LEVEL={level}{extra}, {parameters}, DC {branch}: {actual:e} != {expected:e}"
                    );
                    let column = ac_unit[0]
                        .branch_names
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case(branch))
                        .unwrap();
                    let expected = ac_unit[0].currents[column] * factor;
                    let column = ac[0]
                        .branch_names
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case(branch))
                        .unwrap();
                    let actual = ac[0].currents[column];
                    assert!(
                        (actual - expected).norm() <= 1e-8 * expected.norm().max(1e-20),
                        "LEVEL={level}{extra}, {parameters}, AC {branch}: {actual:?} != {expected:?}"
                    );
                }
            }
        }
    }

    /// Xyce's `DEVICE VOLTLIM=0` turns off every `$limit` its VBIC 1.3
    /// evaluates and the initJct seed (N_DEV_ADMSvbic13.C:3575, 3588): the
    /// stage solves to Xyce 7.10's operating point with the option at 0 on
    /// the three-terminal module, the one with a thermal node, and the
    /// four-terminal one.
    #[test]
    fn generated_vbic_solves_with_voltage_limiting_disabled() {
        // Xyce 7.10, `.options device voltlim=0`, v(c) and v(b).
        for (card, xyce) in [
            (
                "Q1 c b 0 qm\n.model qm NPN LEVEL=11",
                [4.10031844, 0.771500654],
            ),
            (
                "Q1 c b 0 0 qm\n.model qm NPN LEVEL=11",
                [4.10031859, 0.771501363],
            ),
            (
                "Q1 c b 0 0 qm\n.model qm NPN LEVEL=12",
                [4.10031843, 0.771500654],
            ),
        ] {
            assert_voltlim_stage_matches(card, xyce);
        }
    }

    /// A VBIC 1.3 card's NPN or PNP flag sets its polarity whatever value it
    /// carries, NPN before PNP; without a flag the card's NPN or PNP keyword
    /// does, over any TYPE. Each row is Xyce 7.10's I(Vc), and the two
    /// polarities differ by three decades.
    #[test]
    fn the_polarity_flags_and_keyword_choose_as_xyce_does() {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        });
        const NPN: f64 = -3.855_417_235_580e-4;
        const PNP: f64 = -2.757_366_245_531e-1;
        for (keyword, flags, xyce) in [
            ("NPN", "", NPN),
            ("PNP", "", PNP),
            ("NPN", "PNP=1", PNP),
            ("PNP", "PNP=1", PNP),
            ("NPN", "TYPE=1 PNP=1", PNP),
            ("PNP", "NPN=1", NPN),
            ("NPN", "NPN=0", NPN),
            ("NPN", "PNP=0", PNP),
            ("NPN", "TYPE=-1", NPN),
            ("PNP", "TYPE=1", PNP),
            ("PNP", "NPN=1 PNP=1", NPN),
        ] {
            let netlist = Netlist::parse(&format!(
                "Generated VBIC polarity
VC c 0 5
VB b 0 0.75
Q1 c b 0 qm
                 .model qm {keyword} (LEVEL=11 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=2 RBX=5 RBI=3 RE=1 CJE=1p CJC=1p TNOM=27 {flags})
.end
"
            ))
            .unwrap();
            let actual = engine
                .run_dc_op(&netlist)
                .unwrap()
                .branch_current_named("VC")
                .unwrap();
            assert!(
                (actual - xyce).abs() <= 1e-6 * xyce.abs(),
                "{keyword} {flags}: I(VC) {actual:e} != Xyce {xyce:e}"
            );
        }
    }

    /// M is the multiplicity factor Xyce's VBIC 1.3 itself declares, so a
    /// card that sets it answers with Xyce's currents, in every dialect.
    #[test]
    fn the_multiplicity_factor_matches_xyce() {
        // Xyce 7.10, `.DC Vc 1.5 1.5 1`, printing I(Vc) and I(Vb).
        for (dialect, multiplicity, xyce) in [
            SpiceDialect::Xyce,
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
        ]
        .into_iter()
        .flat_map(|dialect| {
            [
                (dialect, 1, [-1.18658207e-06, -1.18642938e-08]),
                (dialect, 3, [-3.55974621e-06, -3.55928813e-08]),
            ]
        }) {
            let engine = Engine::new(SimulationConfig {
                spice_dialect: dialect,
                ..Default::default()
            });
            let netlist = Netlist::parse(&format!(
                "Generated VBIC multiplicity\nVc c 0 1.5\nVb b 0 0.6\n\
                 Q1 c b 0 vm SW_ET=0 M={multiplicity}\n\
                 .model vm NPN LEVEL=11 IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=10 RBX=10 RBI=10 RE=10 RBP=10 RS=10 CJE=1p CJC=1p\n.end\n"
            ))
            .unwrap();
            let dc = engine.run_dc_op(&netlist).unwrap();
            for (branch, expected) in ["VC", "VB"].into_iter().zip(xyce) {
                let actual = dc.branch_current_named(branch).unwrap();
                assert!(
                    (actual - expected).abs() <= 1e-6 * expected.abs(),
                    "{dialect:?} M={multiplicity}, {branch}: {actual:e} != Xyce {expected:e}"
                );
            }
        }
    }

    /// Q LEVEL=11 and 12 run on the generated VBIC 1.3 in the default and
    /// ngspice dialects too, where an instance's M is that many devices in
    /// parallel: M=2 gives two M=1 instances' operating point and AC currents
    /// within 1e-9, and their output noise within 1e-6. Xyce and the native
    /// VBIC scale the noise power by the square of M, so neither is the
    /// reference.
    #[test]
    fn an_instance_m_is_that_many_vbic_devices_in_every_dialect() {
        const CARD: &str = "is=1e-16 ibei=1e-18 nei=1 ibci=1e-17 iben=1e-15 rbx=10 rbi=40 \
                            re=2 rcx=10 rci=20 cje=1e-13 cjc=5e-14 tf=2e-11 vef=20 ikf=5e-3 \
                            kfn=1e-12 afn=1 bfn=1";
        const SUBSTRATE: &str = "rbp=30 rs=20 isp=1e-17 cjcp=4e-14";
        let close = |label: &str, got: f64, expected: f64, tolerance: f64| {
            assert!(
                (got - expected).abs() <= tolerance * expected.abs(),
                "{label}: M=2 {got:e} against two instances {expected:e}"
            );
        };
        for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
            let engine = Engine::new(SimulationConfig {
                spice_dialect: dialect,
                ..Default::default()
            });
            for (level, substrate, card) in [
                (11, "", CARD.to_owned()),
                (12, " 0", format!("{CARD} {SUBSTRATE}")),
            ] {
                let deck = |devices: &str| {
                    Netlist::parse(&format!(
                        "VBIC multiplicity\nVCC vcc 0 2.5\nVIN in 0 DC 0.85 AC 1\nRB in b 2k\n\
                         RC vcc c 1k\n{devices}.model qn npn (level={level} {card})\n.end\n"
                    ))
                    .unwrap()
                };
                let multiple = deck(&format!("Q1 c b 0{substrate} qn M=2\n"));
                let pair = deck(&format!("Q1 c b 0{substrate} qn\nQ2 c b 0{substrate} qn\n"));
                let label = format!("{dialect:?} LEVEL={level}");
                let (dc_multiple, dc_pair) = (
                    engine.run_dc_op(&multiple).unwrap(),
                    engine.run_dc_op(&pair).unwrap(),
                );
                for branch in ["VCC", "VIN"] {
                    close(
                        &format!("{label} DC I({branch})"),
                        dc_multiple.branch_current_named(branch).unwrap(),
                        dc_pair.branch_current_named(branch).unwrap(),
                        1e-9,
                    );
                }
                let frequencies = [1e3, 1e6, 1e9];
                let (ac_multiple, ac_pair) = (
                    engine.run_ac(&multiple, &frequencies).unwrap(),
                    engine.run_ac(&pair, &frequencies).unwrap(),
                );
                for (point, (multiple, pair)) in ac_multiple.iter().zip(&ac_pair).enumerate() {
                    for branch in ["VCC", "VIN"] {
                        let column = |names: &[String]| {
                            names
                                .iter()
                                .position(|name| name.eq_ignore_ascii_case(branch))
                                .unwrap()
                        };
                        let got = multiple.currents[column(&multiple.branch_names)];
                        let expected = pair.currents[column(&pair.branch_names)];
                        assert!(
                            (got - expected).norm() <= 1e-9 * expected.norm(),
                            "{label} AC I({branch}) at {} Hz: M=2 {got} against two \
                             instances {expected}",
                            frequencies[point]
                        );
                    }
                }
                #[cfg(feature = "veriloga-builtins-noise")]
                {
                    let noise = |netlist: &Netlist| {
                        engine
                            .run_noise_named_with_input_source_and_abort(
                                netlist,
                                "c",
                                None,
                                "VIN",
                                &[1.0, 1e3, 1e6, 1e9],
                                300.15,
                                &rspice_core::NoAbort,
                            )
                            .unwrap()
                    };
                    for (multiple, pair) in noise(&multiple).iter().zip(&noise(&pair)) {
                        close(
                            &format!("{label} output noise at {} Hz", pair.frequency),
                            multiple.output_noise_density,
                            pair.output_noise_density,
                            1e-6,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_optional_node_connects_to_the_generated_equations() {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            convergence_config: ConvergenceConfig {
                // The final GMIN floor shunts a circuit node but not a net the
                // instance owns, and neither Xyce nor ngspice adds that floor.
                gmin_target: 0.0,
                ..Default::default()
            },
            ..Default::default()
        });
        let exposed_name = |index| {
            if index == 1 {
                "0:1".to_string()
            } else {
                format!("exposed_{index}")
            }
        };
        let optional = [
            ("dt", 20.0),
            ("cx", 1.4),
            ("ci", 1.3),
            ("bx", 0.58),
            ("bi", 0.55),
            ("ei", 0.01),
        ];
        for level in [11, 12] {
            let substrate = if level == 12 { " 0" } else { "" };
            for count in 0..=optional.len() {
                // Independently attach the same voltage sources to the
                // canonical internal names and to the optional Q terminals.
                let deck = |exposed: bool| {
                    let connections = if exposed {
                        (0..count)
                            .map(|index| format!(" {}", exposed_name(index)))
                            .collect::<String>()
                    } else {
                        String::new()
                    };
                    let mut deck = format!(
                        "VBIC optional connections\nVc c 0 1.5\nVb b 0 0.6\nQ1 c b 0{substrate}{connections} vm SW_ET=0\n\
                         .model vm NPN LEVEL={level} IS=1e-16 IBEI=1e-18 IBCI=1e-18 RCX=10 RCI=10 RBX=10 RBI=10 RE=10 RBP=10 RS=10 RTH=1000\n"
                    );
                    for (index, (name, value)) in optional[..count].iter().enumerate() {
                        let node = if exposed {
                            exposed_name(index)
                        } else {
                            format!("Q1.__{name}.internal")
                        };
                        deck.push_str(&format!("Vdrive{index} {node} 0 {value}\n"));
                    }
                    deck.push_str(".end\n");
                    let mut netlist = Netlist::parse(&deck).unwrap();
                    if !exposed {
                        // Authored labels are normalized by the parser; use
                        // the generated adapter's exact internal spelling.
                        for element in &mut netlist.elements {
                            for node in &mut element.nodes {
                                for (name, _) in &optional[..count] {
                                    let internal = format!("Q1.__{name}.internal");
                                    if node.eq_ignore_ascii_case(&internal) {
                                        *node = internal;
                                    }
                                }
                            }
                        }
                    }
                    netlist
                };
                let reference = engine.run_dc_op(&deck(false)).unwrap();
                let actual = engine.run_dc_op(&deck(true)).unwrap();
                for branch in &reference.branch_names {
                    let expected = reference.branch_current_named(branch).unwrap();
                    let value = actual.branch_current_named(branch).unwrap();
                    assert!(
                        (expected - value).abs() <= 1e-10 * expected.abs().max(1e-10),
                        "LEVEL={level}, {count} optional nodes, {branch}: {expected:e} != {value:e}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "veriloga-builtins-noise")]
    #[test]
    fn default_card_common_emitter_stages_reach_xyce_noise() {
        // A default-card VBIC 1.3 stage reaches its operating point only when
        // the model's own pnjlim limiting owns the Newton steps.
        // Xyce 7.10, OutputData/VANOISE/<deck>.cir.NOISE.prn: frequency,
        // sqrt(ONOISE) and sqrt(INOISE) at the first and last rows.
        let rows = [
            (1.0e-2, 1.10013248e-07, 8.27098679e-05),
            (9.93340009e+02, 1.26368536e-08, 3.20339250e-09),
        ];
        for (name, source) in [
            (
                "commonEmitterBjt_vbic13",
                include_str!("../../../../tests/xyce/Netlists/VANOISE/commonEmitterBjt_vbic13.cir"),
            ),
            (
                "commonEmitterBjt_vbic13_3T",
                include_str!(
                    "../../../../tests/xyce/Netlists/VANOISE/commonEmitterBjt_vbic13_3T.cir"
                ),
            ),
        ] {
            let netlist = Netlist::parse_with_options(
                source,
                rspice_core::netlist::NetlistParseOptions {
                    expression_dialect: rspice_core::config::ExpressionDialect::Xyce,
                    ..Default::default()
                },
            )
            .unwrap_or_else(|error| panic!("{name} parses: {error}"));
            // The Xyce suite's solver settings: device RELTOL=1e-4.
            let mut convergence_config = ConvergenceConfig::robust();
            convergence_config.voltage_reltol = 1.0e-4;
            let engine = Engine::new(SimulationConfig {
                spice_dialect: SpiceDialect::Xyce,
                convergence_config,
                max_iterations: SimulationConfig::default().max_iterations.max(1200),
                temperature: 300.15,
                ..Default::default()
            });
            let frequencies = rows.map(|(frequency, _, _)| frequency);
            let points = engine
                .run_noise_named_with_input_source_and_abort(
                    &netlist,
                    "OUT",
                    None,
                    "V1",
                    &frequencies,
                    300.15,
                    &rspice_core::NoAbort,
                )
                .unwrap_or_else(|error| panic!("{name} noise runs: {error}"));
            for (point, (frequency, onoise, inoise)) in points.iter().zip(rows) {
                for (label, got, expected) in [
                    ("sqrt(ONOISE)", point.output_noise_density.sqrt(), onoise),
                    ("sqrt(INOISE)", point.input_referred_density.sqrt(), inoise),
                ] {
                    assert!(
                        ((got - expected) / expected).abs() <= 1e-3,
                        "{name} {label} at {frequency} Hz: {got:e}, Xyce 7.10 gives {expected:e}"
                    );
                }
            }
        }
    }

    /// vbicNand's subcircuit supplies float on picoampere junction and GMIN
    /// currents (~1e-12 S), while each VBIC 1.3's RBP=1e-9 sits on its 1 mOhm
    /// floor (1e3 S). The generated module's companion J*x-I rounded that
    /// branch's picoamperes by ~1e-13 A. The OneStep order-2 history
    /// 0.5*(F_prev-B_prev) carried the rounding into every step, and with no
    /// charge to damp it the static first 2 us rang with growing amplitude
    /// until LTE recovery was exhausted at 0.39 us. With the history taken
    /// physically, the companion operating point still sat 4.3e-4 V off, and
    /// the plateau rang +-6e-6 V around it. Xyce 7.10 sums F from device
    /// loads and runs the same VBIC 1.3 source at LEVEL=11; it holds V(OUT2)
    /// at 0.8175760 there.
    #[test]
    fn a_floating_vbic_nand_supply_holds_its_static_interval() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/xyce/Netlists/Certification_Tests/BUG_1007_SON/vbicNand0.cir");
        let netlist = Netlist::parse_file(&path).expect("the VBIC NAND deck parses");
        // Exercise OneStep at its original ceiling. Native stepping can
        // cross this flat 1.4 us interval in two steps, so sample it with
        // a 200 ns ceiling to check for ringing under both controllers.
        for (policy, max_step) in [
            (NumericalPolicy::XYCE, 1.0e-6),
            (NumericalPolicy::NATIVE, 2.0e-7),
        ] {
            let engine = Engine::new(rspice_core::engine::resolve_simulation_config(
                &SimulationConfig {
                    spice_dialect: SpiceDialect::Xyce,
                    numerical_policy: Some(policy),
                    ..Default::default()
                },
                Some(&netlist.options),
                &Default::default(),
            ));
            let circuit = engine.build_circuit(&netlist).unwrap();
            assert!(
                circuit
                    .device_op_report()
                    .entries
                    .iter()
                    .any(|entry| entry.device_kind.eq_ignore_ascii_case("vbic13_3t_et")),
                "a four-node LEVEL=11 card runs the generated electrothermal VBIC 1.3"
            );
            let result = engine
                .run_tran(&netlist, 10.0e-6, max_step)
                .expect("the VBIC NAND transient holds its static interval");
            let out2 = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out2"))
                .map(|index| &result.voltages[index])
                .expect("V(OUT2) is recorded");
            let plateau = result
                .time
                .iter()
                .zip(out2)
                .filter(|(time, _)| (0.5e-6..1.9e-6).contains(*time))
                .collect::<Vec<_>>();
            assert!(
                plateau.len() >= 5,
                "{policy:?}: the static interval has {} points",
                plateau.len()
            );
            for (time, voltage) in plateau {
                assert!(
                    (voltage - 0.817_576_0).abs() < 1.0e-7,
                    "{policy:?}: V(OUT2) at {time:e} s is {voltage}, Xyce 0.8175760"
                );
            }
        }
    }

    #[test]
    fn too_many_optional_q_terminals_are_rejected() {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        });
        for (level, maximum) in [(11, 9), (12, 10)] {
            let nodes = (0..=maximum)
                .map(|index| format!(" n{index}"))
                .collect::<String>();
            let netlist = Netlist::parse(&format!(
                "VBIC terminal count\nQ1{nodes} vm\n.model vm NPN LEVEL={level}\n.end\n"
            ))
            .unwrap();
            let error = engine.build_circuit(&netlist).unwrap_err().to_string();
            assert!(
                error.contains(&format!("at most {maximum} terminals")),
                "{error}"
            );
        }
    }
}

/// A generated model reports the operating-point outputs its module
/// describes, read from the module at the solution and under the module's own
/// names: BSIM-CMG 107's `IDS`, `GM`, `VTH` and `VDSSAT` at one point of
/// Xyce's own outputs deck, against what Xyce 7.10 prints there, and
/// `N(M1:GM)` reads the same value the report lists.
#[cfg(feature = "veriloga-model-bsimcmg107")]
#[test]
fn a_generated_model_reports_the_outputs_its_module_describes() {
    use rspice_core::engine::SpiceDialect;
    const CARD: &str = include_str!("../../../../tests/xyce/Netlists/BSIMCMG/modelcard.nmos_xyce");
    // gummel_n_outvars.cir at V(drain) = 0.097 V, V(gate) = 0.2 V, with the
    // source at -V(drain).
    let deck = format!(
        "* BSIM-CMG 107 operating-point outputs\n\
         .temp 25\n\
         {CARD}\n\
         VD d 0 DC 0.097\n\
         VS s 0 DC -0.097\n\
         VG g 0 DC 0.2\n\
         M1 d g s 0 nmos1 TFIN=15n L=30n NFIN=10 NRS=1 NRD=1\n\
         .end\n"
    );
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let netlist = Netlist::parse(&deck).expect("the BSIM-CMG deck parses");
    let (result, report) = engine
        .run_dc_op_with_report(&netlist)
        .expect("the BSIM-CMG operating point solves");
    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("M1"))
        .expect("M1 is reported");
    assert!(
        entry.params.iter().any(|(label, _)| *label == "id"),
        "the terminal currents stay beside the outputs: {entry:?}"
    );
    let module = entry
        .module
        .as_ref()
        .expect("a generated instance lists its module's outputs");
    for (name, xyce) in [
        ("IDS", 1.29114885e-05),
        ("GM", 2.31037805e-04),
        ("VTH", 2.91453482e-01),
        ("VDSSAT", 1.05599033e-01),
    ] {
        let value = module
            .quantity(name)
            .unwrap_or_else(|| panic!("{name} is reported: {module:?}"))
            .value;
        assert!(
            (value - xyce).abs() <= 1.0e-6 * xyce.abs(),
            "{name} = {value:e}, Xyce prints {xyce:e}"
        );
    }
    let gm = module
        .quantity("gm")
        .expect("names compare as a deck compares them");
    assert_eq!(result.try_dc_observable_named("M1:GM"), Some(gm.value));
}

/// `.PRINT TRAN N(M1:GM)` reads the output at every accepted time point, from
/// the load that point converged from: where the gate has settled at 0.2 V,
/// what Xyce 7.10 prints at that bias; where it has settled at 0.4 V, what
/// the operating point there reports.
#[cfg(feature = "veriloga-model-bsimcmg107")]
#[test]
fn a_generated_model_output_is_read_at_every_accepted_time_point() {
    use rspice_core::engine::SpiceDialect;
    const CARD: &str = include_str!("../../../../tests/xyce/Netlists/BSIMCMG/modelcard.nmos_xyce");
    let deck = |gate: &str, print: &str| {
        format!(
            "* BSIM-CMG 107 output over time\n\
             .temp 25\n\
             {CARD}\n\
             VD d 0 DC 0.097\n\
             VS s 0 DC -0.097\n\
             VG g 0 {gate}\n\
             M1 d g s 0 nmos1 TFIN=15n L=30n NFIN=10 NRS=1 NRD=1\n\
             {print}\n\
             .end\n"
        )
    };
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let ramp = Netlist::parse(&deck(
        "PWL(0 0 1u 0.2 2u 0.2 3u 0.4 4u 0.4)",
        ".PRINT TRAN N(M1:GM)",
    ))
    .expect("the BSIM-CMG ramp parses");
    let result = engine
        .run_tran(&ramp, 4e-6, 20e-9)
        .expect("the BSIM-CMG ramp solves");
    let gm = result
        .try_device_op_waveform_named("M1", "GM")
        .expect("N(M1:GM) is recorded over time");
    assert_eq!(gm.len(), result.time.len(), "one value per accepted point");

    let settled = |from: f64, to: f64| {
        result
            .time
            .iter()
            .zip(gm)
            .filter(move |(time, _)| (from..=to).contains(*time))
            .map(|(_, gm)| *gm)
    };
    let xyce = 2.31037805e-04;
    assert!(settled(1.5e-6, 2e-6).count() > 0);
    for value in settled(1.5e-6, 2e-6) {
        assert!(
            (value - xyce).abs() <= 1.0e-6 * xyce,
            "GM = {value:e} at 0.2 V, Xyce prints {xyce:e}"
        );
    }
    assert!(
        gm[0] < 0.1 * xyce,
        "at 0 V the device is off: GM = {:e}",
        gm[0]
    );

    let (_, report) = engine
        .run_dc_op_with_report(
            &Netlist::parse(&deck("DC 0.4", "")).expect("the 0.4 V point parses"),
        )
        .expect("the 0.4 V point solves");
    let operating_point = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("M1"))
        .and_then(|entry| entry.module.as_ref())
        .and_then(|module| module.quantity("GM"))
        .expect("the operating point reports GM")
        .value;
    assert!(
        operating_point > xyce,
        "GM grows with the gate: {operating_point:e}"
    );
    for value in settled(3.5e-6, 4e-6) {
        assert!(
            (value - operating_point).abs() <= 1.0e-6 * operating_point,
            "GM = {value:e} settled at 0.4 V, the operating point reports {operating_point:e}"
        );
    }
}

/// Every compact model the catalog README documents has one of two outcomes
/// on an X line that names it by its registry name: a build that compiles it
/// in binds it, and any other build, the browser's without the catalog
/// among them, refuses the instance by that name as a model this build was
/// made without, never "Subcircuit ... has not been defined".
#[test]
fn every_shipped_model_binds_or_is_refused_by_its_name() {
    let readme = include_str!("../../../rspice-veriloga-models/README.md");
    let shipped: Vec<(&str, &str)> = readme
        .lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            let name = cells.get(1)?.strip_prefix('`')?.strip_suffix('`')?;
            let feature = cells.get(3)?.strip_prefix('`')?.strip_suffix('`')?;
            feature
                .starts_with("veriloga-model-")
                .then_some((name, feature))
        })
        .filter(|(_, feature)| *feature != "veriloga-model-<name>")
        .collect();
    assert_eq!(
        shipped.len(),
        60,
        "the catalog README lists every shipped model"
    );
    let mut failures = Vec::new();
    for (name, _) in shipped {
        let compiled = module_is_compiled(name);
        #[cfg(feature = "veriloga-builtins-base")]
        let terminals = if compiled {
            rspice_core::device::veriloga_builtins::builtins::descriptor(name)
                .map_or(2, |descriptor| descriptor.terminals.len())
        } else {
            2
        };
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let terminals = 2;
        let nodes = (0..terminals)
            .map(|terminal| format!("n{terminal}"))
            .collect::<Vec<_>>()
            .join(" ");
        let netlist = Netlist::parse(&format!("* {name}\nV1 n0 0 1\nX1 {nodes} {name}\n.end\n"))
            .expect("the deck parses");
        let built = engine().build_circuit(&netlist).map(drop);
        match (compiled, built) {
            (true, Ok(())) => {}
            (true, Err(error)) => failures.push(format!("{name} is compiled in: {error}")),
            (false, Ok(())) => failures.push(format!("{name} bound though not compiled in")),
            (false, Err(error)) => {
                let typed = matches!(
                    &error,
                    rspice_core::SimulationError::Elaboration(refusal)
                        if refusal.kind == rspice_core::ElaborationErrorKind::UnknownModule
                            && refusal.instance.as_deref() == Some("X1")
                            // The X line, which is how a user finds it.
                            && refusal.span.as_ref().map(|span| span.line) == Some(3)
                );
                let message = error.to_string();
                if !typed
                    || !message.contains(&format!(
                        "{name} is a compact model RSpice ships, but this build was made without \
                         it; a release build includes it"
                    ))
                {
                    failures.push(format!("{name}: {message}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A generated VBIC 1.3 keeps its card's safe-operating-area ratings for the
/// SOA checks, under the native VBIC's convention, and the four-terminal
/// module says which terminal is the substrate.
#[cfg(all(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-vbic13-4t"
))]
#[test]
fn a_generated_vbic_keeps_its_ratings_for_the_soa_checks() {
    use rspice_core::circuit::{BjtModelSafetyFamily, ModelSafetyValue};
    let netlist = Netlist::parse(
        "Generated VBIC ratings\nVc c 0 1\nVb b 0 0.6\nVs s 0 -1\n\
         Q3 c b 0 q3\nQ4 c b 0 s q4\n\
         .model q3 NPN LEVEL=11 BVBE=0.5 VCE_MAX=1.1\n\
         .model q4 NPN LEVEL=12 BVBE=0.5 VSUB_MAX=0.15\n.end\n",
    )
    .expect("ratings fixture parses");
    let circuit = engine()
        .build_circuit(&netlist)
        .expect("a rating on the card does not stop the build");
    for (device, substrate) in [("Q3", None), ("Q4", Some(3))] {
        let safety = circuit
            .device_model_safety(device)
            .expect("the ratings are recorded");
        assert!(safety.generated, "{device}");
        assert_eq!(
            safety.bjt_family,
            Some(BjtModelSafetyFamily::Vbic),
            "{device}"
        );
        assert_eq!(
            safety.parameters.get("BVBE"),
            Some(&ModelSafetyValue::Numeric(0.5)),
            "{device}"
        );
        assert_eq!(
            circuit
                .bjt_terminal_layout(device)
                .map(|layout| layout.substrate),
            Some(substrate),
            "{device}"
        );
    }
}
