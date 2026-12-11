//! A Best-dialect EKV 2.6 card numbered as LTspice and QSPICE number it (MOS
//! LEVEL 5, 12, 44 and 55) takes their defaults where it is silent, and runs
//! within 1e-3 of QSPICE; a LEVEL=260 card, Xyce's number, keeps the
//! Verilog-A's.

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;

/// The drain current of one L=1u W=10u device on `card`, source and bulk at
/// ground, under `options`.
fn drain_current(dialect: SpiceDialect, options: &str, card: &str, (vg, vd): (f64, f64)) -> f64 {
    let deck = format!(
        "* EKV 2.6 defaults\n\
         {options}\n\
         .model mek {card}\n\
         VG g 0 {vg}\n\
         VD d 0 {vd}\n\
         M1 d g 0 0 mek L=1u W=10u\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("EKV 2.6 defaults deck parses");
    -Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("{card} at VG={vg} VD={vd}: {error}"))
        .branch_current_named("vd")
        .expect("drain supply current")
}

const NMOS_CARD: &str = "NMOS(LEVEL=12 VTO=0.5 KP=100u GAMMA=0.6 PHI=0.7)";
const PMOS_CARD: &str = "PMOS(LEVEL=12 VTO=-0.5 KP=100u GAMMA=0.6 PHI=0.7)";

/// QSPICE's drain currents, by `.op`, at a subthreshold, a linear and a
/// saturation bias, for a card that gives four parameters, one that gives
/// none, a deck whose TNOM is 50 C, a PMOS card at 75 C and an NMOS card
/// with impact ionization at high drain bias. LTspice 26.1.1 agrees to
/// 3e-5 at 27 C and to 1.5e-3 in subthreshold at 75 C.
#[test]
fn a_best_dialect_ekv26_card_takes_qspice_defaults_and_runs_within_1e_3_of_it() {
    /// A deck's options, its card, three (VG, VD) biases and QSPICE's drain
    /// current at each.
    struct Case {
        options: &'static str,
        card: String,
        biases: [(f64, f64); 3],
        qspice: [f64; 3],
    }
    let sub_lin_sat = |polarity: f64| {
        [
            (0.35 * polarity, polarity),
            (1.5 * polarity, 0.1 * polarity),
            (polarity, polarity),
        ]
    };
    let cases = [
        Case {
            options: "",
            card: NMOS_CARD.to_string(),
            biases: sub_lin_sat(1.0),
            qspice: [4.827398296e-08, 8.262529874e-05, 8.806732164e-05],
        },
        Case {
            options: "",
            card: PMOS_CARD.to_string(),
            biases: sub_lin_sat(-1.0),
            qspice: [-4.827398301e-08, -8.262537658e-05, -8.806735024e-05],
        },
        Case {
            options: "",
            card: "NMOS(LEVEL=12)".to_string(),
            biases: sub_lin_sat(1.0),
            qspice: [4.704731955e-08, 3.981549237e-05, 3.738542172e-05],
        },
        Case {
            options: "",
            card: "PMOS(LEVEL=12)".to_string(),
            biases: sub_lin_sat(-1.0),
            qspice: [-4.704731964e-08, -3.981552869e-05, -3.738543359e-05],
        },
        Case {
            options: ".options tnom=50",
            card: NMOS_CARD.to_string(),
            biases: sub_lin_sat(1.0),
            qspice: [2.807003579e-08, 9.025901599e-05, 9.085253159e-05],
        },
        Case {
            options: ".temp 75",
            card: PMOS_CARD.to_string(),
            biases: sub_lin_sat(-1.0),
            qspice: [-2.622941870e-07, -6.845326348e-05, -8.235702080e-05],
        },
        Case {
            options: "",
            card: NMOS_CARD.replace(")", " IBA=5e8)"),
            biases: [(1.5, 3.0), (2.0, 5.0), (1.0, 4.0)],
            qspice: [3.555959930e-04, 8.204360306e-04, 9.389111831e-05],
        },
    ];
    for Case {
        options,
        card,
        biases,
        qspice,
    } in cases
    {
        for (bias, expected) in biases.into_iter().zip(qspice) {
            let got = drain_current(SpiceDialect::BestAvailable, options, &card, bias);
            let error = (got - expected).abs() / expected.abs();
            assert!(
                error <= 1.0e-3,
                "'{options}' {card} at VG={} VD={}: {got:.9e} against QSPICE's {expected:.9e} \
                 ({error:.2e})",
                bias.0,
                bias.1
            );
        }
    }
}

/// LEVEL 5, 44 and 55 are the same EKV 2.6 as LEVEL=12, with the same
/// defaults.
#[test]
fn every_ltspice_and_qspice_ekv26_level_takes_the_same_defaults() {
    let at = |level: i32| {
        drain_current(
            SpiceDialect::BestAvailable,
            "",
            &NMOS_CARD.replace("LEVEL=12", &format!("LEVEL={level}")),
            (1.0, 1.0),
        )
    };
    let level12 = at(12);
    for level in [5, 44, 55] {
        assert_eq!(at(level).to_bits(), level12.to_bits(), "LEVEL={level}");
    }
}

/// LEVEL=260 is Xyce's number, so the card keeps the Verilog-A's defaults,
/// which are Xyce's, in the Best dialect as in the Xyce dialect. The two
/// differ only in the k/q the module's `$vt(T)` reads: Xyce's own pair in
/// the Xyce dialect, as its ADMS build of EKV 2.6 reads it, 2.9e-5 below the
/// Best dialect's CODATA 2018, which moves this current by 1.04e-6.
#[test]
fn a_level_260_card_keeps_the_verilog_a_defaults() {
    let card = NMOS_CARD.replace("LEVEL=12", "LEVEL=260");
    let best = drain_current(SpiceDialect::BestAvailable, "", &card, (1.0, 1.0));
    let xyce = drain_current(SpiceDialect::Xyce, "", &card, (1.0, 1.0));
    assert!(
        (best - xyce).abs() <= 2.0e-6 * xyce.abs(),
        "Best {best:.12e} against Xyce {xyce:.12e}"
    );
    let level12 = drain_current(SpiceDialect::BestAvailable, "", NMOS_CARD, (1.0, 1.0));
    assert!(
        (best - level12).abs() > 0.1 * level12.abs(),
        "LEVEL=260 {best:e} against LEVEL=12 {level12:e}"
    );
}

/// QSPICE's CAPOP chooses among its capacitance models. EKV 2.6 has only its
/// own charge model, so a card that sets CAPOP is refused in plain words
/// rather than run on a capacitance model it did not ask for.
#[test]
fn a_card_with_qspice_capop_is_refused_naming_what_capop_is() {
    let deck = "* EKV 2.6 with CAPOP\n\
                .model nek NMOS(LEVEL=55 VTO=0.5 KP=100u CAPOP=1)\n\
                VG g 0 1\n\
                VD d 0 1\n\
                M1 d g 0 0 nek L=1u W=10u\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("CAPOP deck parses");
    let message = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("EKV 2.6 has no CAPOP")
        .to_string();
    assert!(
        message.contains("'NEK' sets CAPOP, which chooses among QSPICE's capacitance models")
            && message.contains("has only the EKV charge model"),
        "{message}"
    );
}
