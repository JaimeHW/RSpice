//! A trial kept as a corner replays: run alone, the corner solves exactly as
//! the trial did in its Monte Carlo run, to the bit, whatever the plan's own
//! Monte Carlo setup has become since.

use super::*;
use rspice_simulation_contract::run_set::{
    MonteCarloSample, RunMode, RunSetAction, RunSetState, dispatch, resolve_space,
};

/// The two diodes and `rt` of the trial deck, a resistor drawn by the deck's
/// own random function, and the operating point it runs.
const RANDOM_FUNCTION_DECK: &str = "mc replay\n\
I1 0 a 1m\n\
D1 a 0 dmod\n\
I2 0 b 1m\n\
D2 b 0 dmod\n\
.param rt=1k\n\
I3 0 c 1m\n\
R3 c 0 {rt}\n\
.param rg={agauss(1k, 100, 1)}\n\
I4 0 g 1m\n\
R4 g 0 {rg}\n\
.model dmod d is=1e-14\n\
.op\n\
.end\n";

/// Every point `state` runs over `deck`, in run order: its label, its trial,
/// and the voltage at each of `nodes` as raw bits.
fn solved(deck: &str, state: RunSetState, nodes: &[&str]) -> Vec<(String, Option<u64>, Vec<u64>)> {
    let run =
        crate::runner::pvt_point_evidence::run_run_set_op(deck, state).expect("the run set runs");
    run.analyses
        .iter()
        .map(|analysis| {
            assert!(
                analysis.success,
                "{} failed: {:?}",
                analysis.label, analysis.error_message
            );
            let point = analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .expect("every point is attributed");
            let values =
                crate::sweeps::point_quantities(analysis, &crate::sweeps::CornerBaseMode::Op)
                    .expect("an operating point reads its node voltages")
                    .expect("each point solved its node voltages");
            let bits = nodes
                .iter()
                .map(|node| {
                    values
                        .iter()
                        .find(|quantity| quantity.name.eq_ignore_ascii_case(&format!("V({node})")))
                        .map(|quantity| quantity.value.to_bits())
                        .unwrap_or_else(|| panic!("V({node}) at {}", analysis.label))
                })
                .collect();
            (
                point.corner().unwrap_or_default().to_owned(),
                point.trial().map(|trial| trial.number),
                bits,
            )
        })
        .collect()
}

/// A Monte Carlo campaign of `setup` over the nominal point alone.
fn campaign(setup: &MonteCarloSetup) -> RunSetState {
    let mut state = RunSetState::pvt_fixture_off();
    state.mode = RunMode::MonteCarlo;
    state.monte_carlo = setup.clone();
    state
}

/// A sweep holding trial `trial` of `setup` as its one corner, run alone:
/// the nominal point is switched off. The plan's own Monte Carlo setup has
/// moved on to another seed, which the corner does not follow.
fn replay(
    setup: &MonteCarloSetup,
    trial: u64,
    prepare: impl FnOnce(&mut RunSetState),
) -> RunSetState {
    let mut state = RunSetState::pvt_fixture_off();
    state.monte_carlo = MonteCarloSetup {
        seed: setup.seed + 1,
        ..setup.clone()
    };
    let sample = MonteCarloSample::of(
        setup,
        trial,
        rspice_vocabulary::product::RunId::new(),
        "Run 1",
        None,
    );
    let added = dispatch(
        &mut state,
        RunSetAction::AddTrialCorner {
            sample: Box::new(sample),
        },
    );
    assert!(added.was_adopted(), "{:?}", added.refusal);
    prepare(&mut state);
    let swept: Vec<String> = resolve_space(&state)
        .expect("the space resolves")
        .iter()
        .filter(|point| point.corner.is_none())
        .map(|point| point.space_key())
        .collect();
    for key in swept {
        let off = dispatch(
            &mut state,
            RunSetAction::SwitchPoints {
                keys: vec![key],
                on: false,
            },
        );
        assert!(off.was_adopted(), "{:?}", off.refusal);
    }
    state
}

/// Process, mismatch and the parameters' own tolerances, alone and together:
/// trial 3 of a campaign, kept as a corner and run alone, solves to the bit
/// as it did in the campaign. The rows draw a model card's `is` per die and
/// per diode and the deck's `rt` by a uniform 5 % tolerance, and the deck's
/// own `agauss` draws `rg`.
#[test]
fn monte_carlo_a_trial_kept_as_a_corner_replays_every_variation_exactly() {
    let nodes = ["a", "b", "c", "g"];
    for variation in Variation::ALL {
        let setup = MonteCarloSetup {
            trials: 4,
            nominal_first: false,
            ..super::setup(variation)
        };
        let trials = solved(RANDOM_FUNCTION_DECK, campaign(&setup), &nodes);
        assert_eq!(
            trials
                .iter()
                .map(|(_, trial, _)| *trial)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3), Some(4)]
        );
        let drawn = &trials[2].2;
        assert_ne!(drawn, &trials[1].2, "{variation:?}: trials differ");

        let replayed = solved(RANDOM_FUNCTION_DECK, replay(&setup, 3, |_| {}), &nodes);
        assert_eq!(
            replayed,
            [("Trial 3 of Run 1".to_owned(), None, drawn.clone())],
            "{variation:?}: the corner draws trial 3 to the bit"
        );
    }
}

/// A Spectre statistics block, lowered into the deck as the include
/// expander lowers a model file's, draws the same trial again in the
/// corner, at the corner's own temperature as at the campaign's: a trial is
/// drawn by its number alone.
#[test]
fn monte_carlo_a_trial_kept_as_a_corner_replays_a_spectre_statistics_deck_exactly() {
    let library = rspice_core::library::adapt_spectre_model_library(
        std::path::Path::new("process.scs"),
        "simulator lang=spectre\n\
         statistics {\n\
         process {\n\
         vary rtop dist=gauss std=100\n\
         }\n\
         }\n",
    )
    .expect("the statistics library lowers to executable SPICE");
    let deck = format!(
        "Spectre statistics kept as a corner\n\
         .param rtop=1k\n\
         {library}\
         V1 in 0 1\n\
         R1 in out {{rtop}}\n\
         R2 out 0 1k\n\
         .op\n\
         .end\n"
    );
    let setup = MonteCarloSetup {
        variation: Variation::Process,
        trials: 3,
        nominal_first: false,
        ..MonteCarloSetup::default()
    };
    let nodes = ["out"];
    let trials = solved(&deck, campaign(&setup), &nodes);
    let drawn = trials[1].2.clone();
    assert_ne!(drawn, trials[0].2, "the statistics block draws per trial");
    assert_ne!(
        f64::from_bits(drawn[0]),
        0.5,
        "the trial is not the nominal divider"
    );

    // The corner runs at 125 °C where the campaign ran at 27 °C; neither
    // resistor has a temperature coefficient, so only the draw could move
    // V(out).
    let hot = replay(&setup, 2, |state| {
        let temperature = state
            .dimensions
            .iter()
            .find(|dimension| {
                dimension.kind()
                    == rspice_simulation_contract::run_set::RunSetDimensionKind::Temperature
            })
            .expect("the run set declares a temperature axis")
            .id
            .clone();
        for action in [
            RunSetAction::SetValues {
                id: temperature.clone(),
                text: "125".to_owned(),
            },
            RunSetAction::SetEnabled {
                id: temperature,
                enabled: true,
            },
        ] {
            let edited = dispatch(state, action);
            assert!(edited.was_adopted(), "{:?}", edited.refusal);
        }
    });
    let replayed = solved(&deck, hot, &nodes);
    assert_eq!(replayed.len(), 1, "{replayed:?}");
    assert_eq!(replayed[0].2, drawn, "the corner draws trial 2 to the bit");
}

/// A Spectre statistics file the deck includes, expanded as a run prepares
/// its deck: the run's trials draw from its block, and its nominal point
/// reads the parameter as written.
#[test]
fn monte_carlo_draws_the_statistics_of_an_included_spectre_file() {
    let directory = std::env::temp_dir().join(format!(
        "rspice_simulation_included_statistics_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("create the deck's folder");
    std::fs::write(
        directory.join("process.scs"),
        "simulator lang=spectre\n\
         statistics {\n\
         process {\n\
         vary rtop dist=gauss std=100\n\
         }\n\
         }\n",
    )
    .expect("write the statistics file");
    let deck = "Spectre statistics from an included file\n\
                .param rtop=1k\n\
                .include \"process.scs\"\n\
                V1 in 0 1\n\
                R1 in out {rtop}\n\
                R2 out 0 1k\n\
                .op\n\
                .end\n";
    let expanded =
        crate::netlist_preparation::dependencies::expand_generated_dependencies_with_sealed_sources(
            deck,
            Some(&directory.join("divider.cir")),
            &crate::netlist_preparation::IncludeSearchChain::default(),
            None,
        );
    std::fs::remove_dir_all(&directory).ok();
    let (expanded, read) = expanded.expect("the deck's include expands");
    assert_eq!(read.len(), 1, "the deck reads its statistics file");

    let setup = MonteCarloSetup {
        variation: Variation::Process,
        trials: 3,
        nominal_first: true,
        ..MonteCarloSetup::default()
    };
    let points = solved(&expanded, campaign(&setup), &["out"]);
    let volts: Vec<u64> = points.iter().map(|(_, _, bits)| bits[0]).collect();
    assert_eq!(volts.len(), 4, "{points:?}");
    assert!(
        (f64::from_bits(volts[0]) - 0.5).abs() < 1e-12,
        "the nominal point is the divider as written: {points:?}"
    );
    for trial in &volts[1..] {
        assert_ne!(*trial, volts[0], "each trial draws rtop: {points:?}");
    }
    assert!(
        volts[1] != volts[2] && volts[2] != volts[3] && volts[1] != volts[3],
        "the trials differ from one another: {points:?}"
    );
}
