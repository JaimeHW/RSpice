//! Public PNOISE result-document and sampling-geometry integration.

use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::engine::{Engine, PeriodicNoiseResult};
use rspice_core::execution::{
    AnalysisInstanceId, AnalysisKind, AnalysisResultDocument, SignalUnit,
};
use rspice_core::{Netlist, NoAbort};
use std::f64::consts::TAU;

#[test]
fn pnoise_output_respects_ground_policy_for_either_leg_and_rejects_unknowns() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::netlist::NetlistParseOptions;
    for (dialect, preprocess, alias) in [
        (SpiceDialect::Ngspice, "", "gNd"),
        (
            SpiceDialect::Xyce,
            ".PREPROCESS REPLACEGROUND TRUE",
            "ground",
        ),
        (SpiceDialect::Xyce, ".PREPROCESS REPLACEGROUND TRUE", "GND!"),
        (SpiceDialect::Xyce, ".PREPROCESS REPLACEGROUND FALSE", "0"),
    ] {
        let netlist = Netlist::parse_with_options(
            &format!("noise references\n{preprocess}\nR1 out 0 50\n.end\n"),
            NetlistParseOptions {
                spice_dialect: Some(dialect),
                ..Default::default()
            },
        )
        .unwrap();
        let engine = Engine::default();
        let run = |node: &str, reference: Option<&str>| {
            engine.run_pnoise(&netlist, 1e6, &[1e3, 1e4], node, reference, None, 1)
        };
        let single = run("out", None).unwrap();
        for (node, reference) in [("out", "0"), ("out", alias), (alias, "out")] {
            assert_eq!(
                run(node, Some(reference)).unwrap().output_noise,
                single.output_noise
            );
        }
        for (node, reference) in [("missing", "out"), ("out", "missing")] {
            assert!(
                run(node, Some(reference))
                    .unwrap_err()
                    .to_string()
                    .contains("missing")
            );
        }
    }
}

#[test]
fn pnoise_delay_preserves_xyce_live_ground_name_across_renaming() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::netlist::NetlistParseOptions;
    let run = |name: &str| {
        let netlist = Netlist::parse_with_options(
            &format!(
                "reference delay
.PREPROCESS REPLACEGROUND FALSE
V1 in 0 SIN(0 1 1meg)
RS in out 50
RL out 0 50
Vss {name} 0 SIN(0 0.25 1meg)
Rss {name} 0 10k
.PNOISE DEC 2 1k 10k OUT=V(out,0) MAXSIDEBAND=1 SAMPLING=delay REFOUT=V(out,{name}) PERIODS=1
.end"
            ),
            NetlistParseOptions {
                spice_dialect: Some(SpiceDialect::Xyce),
                ..Default::default()
            },
        )
        .unwrap();
        let rspice_core::netlist::AnalysisCommand::Pnoise(card) = &netlist.analyses[0] else {
            panic!()
        };
        let engine = Engine::default();
        let carrier = engine
            .run_hb(&netlist, HbConfig::new(1e6).with_harmonics(4))
            .unwrap();
        let result = engine
            .run_pnoise_card_from_hb_with_abort(&netlist, card, &carrier.operating_point, &NoAbort)
            .unwrap();
        let PeriodicNoiseResult::Driven { result, .. } = result else {
            panic!()
        };
        let mut evidence = result.sampling.unwrap();
        evidence.validate().unwrap();
        let reference = evidence.reference.as_mut().unwrap();
        assert!(
            reference
                .reference
                .take()
                .unwrap()
                .eq_ignore_ascii_case(name)
        );
        assert!(evidence.validate().is_err());
        result.output_noise
    };
    let gnd = run("gnd");
    let renamed = run("vss");
    for (value, expected) in gnd.iter().zip(renamed) {
        assert!((value / expected - 1.0).abs() < 1e-11);
    }
}

#[test]
fn event_pnoise_delay_crosses_a_live_xyce_ground_name() {
    use rspice_core::analysis::PssConfig;
    use rspice_core::engine::SpiceDialect;
    use rspice_core::netlist::{AnalysisCommand, NetlistParseOptions};

    // The idle current switch puts this RC on the event shooting path.
    let run = |name: &str| {
        let netlist = Netlist::parse_with_options(
            &format!(
                "Event delay
.PREPROCESS REPLACEGROUND FALSE
V1 in 0 SIN(0 1 1meg)
RS in out 50
RL out 0 50
C1 out 0 10n
Vss {name} 0 SIN(0 0.25 1meg)
Rss {name} 0 10k
W9 x 0 VXC idle
RX x 0 1k
VXC xc 0 DC 0
.model idle csw it=0.5 ron=1 roff=1meg
.PNOISE DEC 2 1k 2k OUT=V(out,0) MAXSIDEBAND=1 SAMPLING=delay REFOUT=V({name},0) PERIODS=1
.end"
            ),
            NetlistParseOptions {
                spice_dialect: Some(SpiceDialect::Xyce),
                ..Default::default()
            },
        )
        .unwrap();
        let AnalysisCommand::Pnoise(card) = &netlist.analyses[0] else {
            panic!()
        };
        let engine = Engine::default();
        let config = PssConfig::new(1.0e6)
            .with_harmonics(4)
            .with_points_per_period(64)
            .with_tstab_periods(3);
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config, &NoAbort)
            .unwrap();
        let PeriodicNoiseResult::Driven { result, .. } = engine
            .run_pnoise_card_from_pss_with_abort(&netlist, card, &point, &NoAbort)
            .unwrap()
        else {
            panic!()
        };
        result.sampling.unwrap().validate().unwrap();
        result.output_noise[0]
    };
    let reference = run("vss");
    assert!(reference > 0.0 && (run("gnd") / reference - 1.0).abs() < 1e-10);
}

#[test]
fn sampled_pnoise_card_runs_and_publishes_timing_units_and_geometry() {
    let netlist = Netlist::parse(
        "Sampled card\nI1 0 out SIN(0 1m 1k) AC 1\nR1 out 0 1k\n.options temp=27\n\
         .pnoise lin 3 100 250 out=out input=I1 maxsideband=1 sampling=edge\n\
         + threshold=0 direction=rising occurrence=1 phasetol=1n minslew=1k integratednoise=yes\n.end\n",
    ).unwrap();
    let rspice_core::netlist::AnalysisCommand::Pnoise(card) = &netlist.analyses[0] else {
        panic!()
    };
    let engine = Engine::default();
    let carrier = engine
        .run_hb_with_abort(&netlist, HbConfig::new(1000.0).with_harmonics(4), &NoAbort)
        .unwrap();
    let result = engine
        .run_pnoise_card_from_hb_with_abort(&netlist, card, &carrier.operating_point, &NoAbort)
        .unwrap();
    let PeriodicNoiseResult::Driven { result: exact, .. } = &result else {
        panic!()
    };
    let thermal = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 * 1000.0;
    let density = thermal * 3.0 / (TAU * 1000.0).powi(2);
    assert!(
        (exact.integrated_output_noise.unwrap().powi(2) / (density * 150.0) - 1.0).abs() < 1e-8
    );
    exact.sampling.as_ref().unwrap().validate().unwrap();
    let document = AnalysisResultDocument::from_pnoise(
        AnalysisInstanceId::new(AnalysisKind::PNoise, 0),
        &result,
    )
    .unwrap()
    .build()
    .unwrap();
    let output = document
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == "output_noise")
        .unwrap();
    assert_eq!(
        output.descriptor().unit(),
        &SignalUnit::Custom("s^2/Hz".into())
    );
    assert!(
        document
            .scalars()
            .iter()
            .any(|scalar| scalar.unit() == Some(&SignalUnit::Second))
    );
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    let mut malformed = exact.clone();
    malformed
        .sampling
        .as_mut()
        .unwrap()
        .output
        .slew_volts_per_second *= -1.0;
    assert!(
        AnalysisResultDocument::from_pnoise(
            AnalysisInstanceId::new(AnalysisKind::PNoise, 0),
            &PeriodicNoiseResult::Driven {
                output: "V(out)".into(),
                result: malformed
            }
        )
        .is_err()
    );
}
