//! Every directive the studio writes must be one the engine can read back.
//!
//! An analysis reaches the solver as two things: a typed `AnalysisSpec` the
//! runner dispatches on, and a SPICE directive spliced into the executable
//! deck. Preparation parses that deck before any of it runs, so a directive
//! the parser refuses does not degrade the run — it refuses the whole plan,
//! every analysis in it, before a single solve starts.
//!
//! Each emitter is read back through the real parser rather than asserted
//! against its own expected string. A string assertion passes for a key no
//! parser knows (the same blind spot `dialog::options::model` names): a `.hb`
//! card carrying `harmonics=` and `oversample=` passes one, while the `.HB` arm
//! of the netlist parser reads a `.HB` card as frequencies and nothing else
//! (Xyce's spelling, and the only dialect that spells `.HB` at all), so every
//! plan holding an HB instance would fail preparation.
//!
//! This walks the whole catalogue rather than harmonic balance alone, because
//! any emitter can drift from the parser, and the next one to do it is found
//! here rather than by a user whose plan will not start.

use crate::simulation::multi_run::AnalysisSpec;
use crate::simulation::plan::AnalysisKind;

use super::projection_ratchet::{engine_facing_state, fixture_draft};
use super::{SimulationController, analysis_inputs};

/// A deck with the nodes and sources the fixture drafts name.
///
/// `VSRC` and `V(n_out)` are what [`projection_ratchet`]'s design-named
/// fixture fills in, so a directive that carries a source or an output names
/// something this circuit actually has. The probe inductor is here for the
/// loop-stability kinds, which designate a series element rather than a node.
///
/// [`projection_ratchet`]: super::projection_ratchet
const FIXTURE_DECK: &str = "\
directive parse ratchet
VSRC in 0 SIN(0 1 1k)
R1 in mid 1k
LPRB mid n_out 1n
C1 n_out 0 1n
R2 n_out 0 10k
";

/// How many kinds reach a directive from their default draft on this fixture.
///
/// A floor, not a census: it may rise freely, and a change that lowers it has
/// narrowed what this ratchet watches and should say so out loud rather than
/// quietly re-baseline. The kinds below it either carry an execution blocker
/// or ask for something no default can invent — and which ones those are is
/// [`KINDS_THAT_STATE_NO_DIRECTIVE`], not something the reader has to work out
/// from the gap.
const KINDS_THAT_EMIT_A_DIRECTIVE: usize = 31;

/// The kinds whose default draft reaches no directive, and what they are
/// waiting for.
///
/// Naming them makes the exemption a decision: a bare
/// `let Ok(..) else { continue }` would let an emitter that *started* failing
/// lower the count and name nothing. A kind added here has to state what a
/// default draft cannot invent for it; a kind that stops emitting without being
/// added fails this test.
///
/// Each entry is `{label} — {the refusal the emitter returned}`, so the
/// exemption is the emitter's own words rather than a second account of them.
///
const KINDS_THAT_STATE_NO_DIRECTIVE: &[&str] = &[];

/// The directive `kind` writes from its default draft, or why it writes none.
///
/// Deliberately no local expansion of the three-step build: this calls the same
/// [`SimulationController::analysis_draft_directive`] the Analyses page shows
/// its operator, so what this ratchet proves parses is exactly the string that
/// surface displays. Inlining the steps here again would let the two drift and
/// leave the page claiming a directive the engine had never been offered.
fn directive_for(kind: AnalysisKind) -> Result<String, String> {
    let controller = SimulationController::new();
    let draft = fixture_draft(kind);
    let state = engine_facing_state();
    controller.analysis_draft_directive(&state.model, &draft)
}

#[test]
fn every_emitted_analysis_directive_parses_as_the_engine_reads_it() {
    let mut refused: Vec<String> = Vec::new();
    let mut silent: Vec<String> = Vec::new();
    let mut emitted = 0_usize;

    for kind in AnalysisKind::ALL {
        // A draft that needs an authored output or source never reaches a
        // directive at all. That is the editor's contract, not the parser's —
        // but it is recorded rather than skipped, so the set of kinds this
        // ratchet does not cover is stated instead of inferred.
        let directive = match directive_for(kind) {
            Ok(directive) => directive,
            Err(reason) => {
                silent.push(format!("{} — {reason}", kind.label()));
                continue;
            }
        };
        emitted += 1;

        let deck = format!("{FIXTURE_DECK}{directive}\n.end\n");
        if let Err(error) = rspice_core::netlist::parse_netlist(&deck) {
            refused.push(format!(
                "{} emits `{directive}`, which the engine refuses: {error}",
                kind.label()
            ));
        }
    }

    assert!(
        refused.is_empty(),
        "directives the studio writes and the engine cannot read — a plan holding any of these \
         analyses fails preparation outright:\n  {}",
        refused.join("\n  ")
    );
    assert!(
        emitted >= KINDS_THAT_EMIT_A_DIRECTIVE,
        "only {emitted} kinds reached a directive; this ratchet is only worth what it covers"
    );
    assert_eq!(
        silent, KINDS_THAT_STATE_NO_DIRECTIVE,
        "the kinds this ratchet does not cover are declared, not discovered: update \
         KINDS_THAT_STATE_NO_DIRECTIVE, or fix the emitter that stopped writing a card"
    );
}

/// The catalogue names each kind's card before any draft exists, so it
/// states the word rather than emitting it; this holds that word to the card
/// the kind actually writes, so the catalogue cannot name a card the deck
/// never carries. A kind that writes no card of its own writes a comment.
#[test]
fn every_directive_opens_with_the_card_the_catalogue_names() {
    let mut wrong = Vec::new();
    for kind in AnalysisKind::ALL {
        let Ok(directive) = directive_for(kind) else {
            continue;
        };
        let first = directive.split_whitespace().next().unwrap_or_default();
        let matches = match kind.card() {
            Some(card) => first.eq_ignore_ascii_case(card),
            None => first == "*",
        };
        if !matches {
            wrong.push(format!(
                "{} names {:?} and writes `{directive}`",
                kind.label(),
                kind.card()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_harmonic_balance_directive_carries_the_tones_it_was_given() {
    // The specific case that was broken, pinned end to end: what the dialog
    // writes is what the parser hands the engine back.
    let directive =
        directive_for(AnalysisKind::HarmonicBalance).expect("a default HB draft emits a card");
    let deck = format!("{FIXTURE_DECK}{directive}\n.end\n");
    let netlist = rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the HB directive must parse: {error}\n{deck}"));

    let [rspice_core::netlist::AnalysisCommand::Hb(card)] = netlist.analyses.as_slice() else {
        panic!(
            "an HB plan writes exactly one .HB card: {:?}",
            netlist.analyses
        );
    };
    assert_eq!(
        &card.frequencies,
        &[rspice_simulation_contract::hb_draft::HbConfig::default().fundamental_freq]
    );
}

#[test]
fn transient_drafts_preserve_start_maximum_step_and_uic_in_the_engine_card() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_core::netlist::{AnalysisCommand, parse_netlist};

    let controller = SimulationController::new();
    for start_time in [0.0, 2.0e-7] {
        for max_timestep in [None, Some(2.5e-10)] {
            for uic in [false, true] {
                let mut draft = fixture_draft(AnalysisKind::Transient);
                let AnalysisDraft::Transient(tran) = &mut draft else {
                    panic!("expected a transient draft");
                };
                tran.step = "1n".to_owned();
                tran.stop = "1u".to_owned();
                tran.start = start_time.to_string();
                tran.max_step =
                    max_timestep.map_or_else(String::new, |value: f64| value.to_string());
                tran.uic = uic;
                let state = engine_facing_state();
                let directive = controller
                    .analysis_draft_directive(&state.model, &draft)
                    .unwrap();
                let parsed = parse_netlist(&format!("{FIXTURE_DECK}{directive}\n.end\n")).unwrap();
                let [
                    AnalysisCommand::Tran {
                        step,
                        stop,
                        start,
                        max_step,
                        uic: parsed_uic,
                    },
                ] = parsed.analyses.as_slice()
                else {
                    panic!("expected one transient command: {directive}");
                };
                assert_eq!(*step, 1.0e-9, "{directive}");
                assert_eq!(*stop, 1.0e-6, "{directive}");
                assert_eq!(start.unwrap_or(0.0), start_time, "{directive}");
                assert_eq!(*max_step, max_timestep, "{directive}");
                assert_eq!(*parsed_uic, uic, "{directive}");
            }
        }
    }
}

/// A transient's stop at steady state, its four settings and its WAV files
/// reach the deck under its `.tran` card, and the engine reads back each as
/// the form set it: `nodiscard` while the start-up is kept, and none once it
/// is not.
#[test]
fn a_transients_steady_state_and_wav_files_read_back_as_the_form_set_them() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_core::netlist::parse_netlist;
    use rspice_simulation_contract::drafts::TranWaveFile;

    let controller = SimulationController::new();
    for keep_startup in [true, false] {
        let mut draft = fixture_draft(AnalysisKind::Transient);
        let AnalysisDraft::Transient(tran) = &mut draft else {
            panic!("expected a transient draft");
        };
        tran.steady.enabled = true;
        tran.steady.keep_startup = keep_startup;
        tran.steady.tolerance = "2m".to_owned();
        tran.steady.delay = "10u".to_owned();
        tran.steady.cycles = "4".to_owned();
        tran.steady.node = "mid".to_owned();
        let mut out = TranWaveFile::named("out.wav");
        out.signals = vec!["V(n_out)".to_owned(), "V(mid)-V(n_out)".to_owned()];
        let mut stereo = TranWaveFile::named("sub/in put.wav");
        stereo.bits = "24".to_owned();
        stereo.rate = "48k".to_owned();
        stereo.signals = vec!["V(in, mid)".to_owned()];
        tran.wave_files = vec![out, stereo];

        let state = engine_facing_state();
        let directive = controller
            .analysis_draft_directive(&state.model, &draft)
            .unwrap();
        let parsed = parse_netlist(&format!("{FIXTURE_DECK}{directive}\n.end\n"))
            .unwrap_or_else(|error| panic!("`{directive}` is refused: {error}"));
        let steady = &parsed.options.steady_state;
        assert!(steady.requested, "{directive}");
        assert_eq!(steady.keep_startup, keep_startup, "{directive}");
        let near = |value: Option<f64>, expected: f64| {
            value.is_some_and(|value| (value - expected).abs() <= expected * 1e-12)
        };
        assert!(near(steady.tolerance, 2e-3), "{directive}");
        assert!(near(steady.delay, 10e-6), "{directive}");
        assert_eq!(steady.cycles, Some(4), "{directive}");
        assert_eq!(steady.node.as_deref(), Some("mid"), "{directive}");
        let files = parsed
            .wave_files
            .iter()
            .map(|file| {
                (
                    file.file.to_string(),
                    file.bits,
                    file.sample_rate,
                    file.channels.clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            files,
            [
                (
                    "out.wav".to_owned(),
                    16,
                    44_100,
                    vec!["V(n_out)".to_owned(), "V(mid)-V(n_out)".to_owned()]
                ),
                (
                    "sub/in put.wav".to_owned(),
                    24,
                    48_000,
                    vec!["V(in, mid)".to_owned()]
                ),
            ],
            "{directive}"
        );
    }
}

/// The periodic small-signal options reach the deck and read back as
/// themselves.
///
/// The third setting the parse walk cannot see: the drive amplitude, the
/// sideband-zero choice and the three noise-reporting selections each have a
/// field on the engine's cards, so a `.pac` or `.pnoise` line states what
/// configures the run behind it, and a deck handed to a colleague produces the
/// numbers the studio session did.
///
/// So each is set away from its default, written, and read back through the
/// same `manual_deck` reader a hand-written deck goes through.
#[test]
fn the_periodic_small_signal_options_round_trip_through_the_deck_reader() {
    use crate::simulation::plan::AnalysisDraft;

    let mut pac_draft = fixture_draft(AnalysisKind::Pac);
    let AnalysisDraft::Pac(pac) = &mut pac_draft else {
        panic!("the PAC kind carries a PAC draft");
    };
    pac.initialized = true;
    pac.pac_magnitude = "0.05".to_owned();
    pac.include_dc = false;

    let mut pnoise_draft = fixture_draft(AnalysisKind::Pnoise);
    let AnalysisDraft::Pnoise(pnoise) = &mut pnoise_draft else {
        panic!("the PNoise kind carries a PNoise draft");
    };
    pnoise.initialized = true;
    pnoise.noise_ref_idx = 0; // Output-referred; the input source stays unnamed.
    pnoise.integrated_noise = true;
    pnoise.noise_summary = false;

    let controller = SimulationController::new();
    let pac_state = engine_facing_state();
    let pac_directive = controller
        .analysis_draft_directive(&pac_state.model, &pac_draft)
        .expect("a PAC draft emits a card");
    let pnoise_state = engine_facing_state();
    let pnoise_directive = controller
        .analysis_draft_directive(&pnoise_state.model, &pnoise_draft)
        .expect("a PNoise draft emits a card");

    // A dependent card binds to the deck's one `.PSS`, so the seed is written
    // by the same emitter rather than spelled here.
    let pss_draft = fixture_draft(AnalysisKind::Pss);
    let pss_state = engine_facing_state();
    let pss_directive = controller
        .analysis_draft_directive(&pss_state.model, &pss_draft)
        .expect("a PSS draft emits a card");

    let deck =
        format!("{FIXTURE_DECK}{pss_directive}\n{pac_directive}\n{pnoise_directive}\n.end\n");
    rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the engine must read the deck back: {error}\n{deck}"));
    let queue = super::manual_deck::build_manual_deck_queue(
        pac_state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));

    let pac = queue
        .iter()
        .find_map(|queued| queued.spec_options.pac.as_ref())
        .expect("the deck reader recovers the PAC configuration");
    assert!(
        (pac.pac_magnitude - 0.05).abs() <= 1.0e-18,
        "the drive amplitude the card stated is {}",
        pac.pac_magnitude
    );
    assert!(
        !pac.include_dc,
        "a card that withheld sideband zero read back as one that publishes it"
    );

    let pnoise = queue
        .iter()
        .find_map(|queued| queued.spec_options.pnoise.as_ref())
        .expect("the deck reader recovers the PNoise configuration");
    assert!(pnoise.integrated_noise);
    assert!(!pnoise.noise_summary);
    assert_eq!(
        pnoise.noise_ref,
        rspice_simulation::periodic::PnoiseReference::Output
    );
}

/// Harmonic-balance AC writes PAC's card carried by the `.HB`, and a relative
/// sweep reaches that card and reads back through the deck reader as the
/// analysis that wrote it: harmonic-balance AC, on the harmonic balance,
/// counting from the harmonic the form named.
///
/// The draft's stored carrier is set to the shooting position first, because
/// that is PAC's field: nothing stored in it may rebind this analysis.
#[test]
fn a_harmonic_balance_ac_relative_sweep_round_trips_through_the_deck_reader() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_simulation_contract::periodic_carrier::PeriodicCarrier;

    let mut hbac_draft = fixture_draft(AnalysisKind::Hbac);
    let AnalysisDraft::Hbac(hbac) = &mut hbac_draft else {
        panic!("the HBAC kind carries a PAC draft");
    };
    hbac.initialized = true;
    hbac.sweep_relative = true;
    hbac.relative_harmonic = "2".to_owned();
    hbac.carrier_idx = PeriodicCarrier::Pss.index();

    let controller = SimulationController::new();
    let state = engine_facing_state();
    let hbac_directive = controller
        .analysis_draft_directive(&state.model, &hbac_draft)
        .expect("an HBAC draft emits a card");
    assert!(hbac_directive.starts_with(".pac "), "{hbac_directive}");
    assert!(
        hbac_directive.contains(" sweeptype=relative relharmnum=2"),
        "{hbac_directive}"
    );
    assert!(hbac_directive.ends_with(" from=hb"), "{hbac_directive}");

    let hb_directive = controller
        .analysis_draft_directive(
            &engine_facing_state().model,
            &fixture_draft(AnalysisKind::HarmonicBalance),
        )
        .expect("an HB draft emits a card");
    let deck = format!("{FIXTURE_DECK}{hb_directive}\n{hbac_directive}\n.end\n");
    rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the engine must read the deck back: {error}\n{deck}"));
    let queue = super::manual_deck::build_manual_deck_queue(
        state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
    let queued = queue
        .iter()
        .find(|queued| queued.spec_options.pac.is_some())
        .expect("the deck reader recovers the PAC configuration");
    assert!(
        matches!(queued.spec, AnalysisSpec::Hbac),
        "{:?}",
        queued.spec
    );
    let pac = queued
        .spec_options
        .pac
        .as_ref()
        .expect("the configuration was found above");
    assert_eq!(pac.relative_harmonic, Some(2));
    assert_eq!(pac.carrier, PeriodicCarrier::Hb);
}

/// The loop gain around the harmonic balance writes `.STB`'s card carried by
/// the `.HB`, and the deck reader reads that card back as the analysis that
/// wrote it, broken at the probe and swept over the band the form named.
#[test]
fn a_harmonic_balance_loop_gain_round_trips_through_the_deck_reader() {
    use crate::simulation::plan::AnalysisDraft;

    let mut hbstb_draft = fixture_draft(AnalysisKind::Hbstb);
    let AnalysisDraft::Hbstb(hbstb) = &mut hbstb_draft else {
        panic!("the harmonic-balance loop-gain kind carries a loop-stability draft");
    };
    hbstb.initialized = true;
    hbstb.probe_source = "LPRB".to_owned();
    hbstb.start_freq = "10".to_owned();
    hbstb.stop_freq = "1Meg".to_owned();
    hbstb.num_points = "5".to_owned();

    let controller = SimulationController::new();
    let state = engine_facing_state();
    let hbstb_directive = controller
        .analysis_draft_directive(&state.model, &hbstb_draft)
        .expect("a harmonic-balance loop-gain draft emits a card");
    assert_eq!(
        hbstb_directive, ".stb dec 5 10 1000000 probe=LPRB NYQUIST=yes FROM=HB",
        "the card is .STB's, carried by the harmonic balance"
    );

    let hb_directive = controller
        .analysis_draft_directive(
            &engine_facing_state().model,
            &fixture_draft(AnalysisKind::HarmonicBalance),
        )
        .expect("an HB draft emits a card");
    let deck = format!("{FIXTURE_DECK}{hb_directive}\n{hbstb_directive}\n.end\n");
    rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the engine must read the deck back: {error}\n{deck}"));
    let queue = super::manual_deck::build_manual_deck_queue(
        state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
    assert!(
        !queue
            .iter()
            .any(|queued| matches!(queued.spec, AnalysisSpec::Stb { .. })),
        "the card does not read back as a loop measured at the operating point"
    );
    let queued = queue
        .iter()
        .find(|queued| matches!(queued.spec, AnalysisSpec::Hbstb { .. }))
        .unwrap_or_else(|| panic!("the deck reader recovers the loop gain: {queue:?}"));
    let AnalysisSpec::Hbstb {
        probe_node,
        start_freq,
        stop_freq,
        points_per_decade,
        ..
    } = &queued.spec
    else {
        unreachable!("found by its variant above");
    };
    assert!(probe_node.eq_ignore_ascii_case("LPRB"), "{probe_node}");
    assert_eq!((*start_freq, *stop_freq), (10.0, 1.0e6));
    assert_eq!(*points_per_decade, 5);
    assert!(
        queued.analysis_line.ends_with(" FROM=HB"),
        "{}",
        queued.analysis_line
    );
}

/// The loop gain around the PSS writes the `.PSTB` card, and the deck reader
/// reads that card back as the analysis that wrote it, broken at the probe
/// and swept over the band the form named.
#[test]
fn a_periodic_loop_gain_round_trips_through_the_deck_reader() {
    use crate::simulation::plan::AnalysisDraft;

    let mut pstb_draft = fixture_draft(AnalysisKind::Pstb);
    let AnalysisDraft::Pstb(pstb) = &mut pstb_draft else {
        panic!("the periodic loop-gain kind carries a loop-stability draft");
    };
    pstb.initialized = true;
    pstb.probe_source = "LPRB".to_owned();
    pstb.start_freq = "10".to_owned();
    pstb.stop_freq = "1Meg".to_owned();
    pstb.num_points = "5".to_owned();

    let controller = SimulationController::new();
    let state = engine_facing_state();
    let pstb_directive = controller
        .analysis_draft_directive(&state.model, &pstb_draft)
        .expect("a periodic loop-gain draft emits a card");
    assert_eq!(
        pstb_directive,
        ".pstb dec 5 10 1000000 probe=LPRB NYQUIST=yes"
    );

    let pss_directive = controller
        .analysis_draft_directive(
            &engine_facing_state().model,
            &fixture_draft(AnalysisKind::Pss),
        )
        .expect("a PSS draft emits a card");
    let deck = format!("{FIXTURE_DECK}{pss_directive}\n{pstb_directive}\n.end\n");
    rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the engine must read the deck back: {error}\n{deck}"));
    let queue = super::manual_deck::build_manual_deck_queue(
        state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
    assert!(
        !queue
            .iter()
            .any(|queued| matches!(queued.spec, AnalysisSpec::Stb { .. })),
        "the card does not read back as a loop measured at the operating point"
    );
    let queued = queue
        .iter()
        .find(|queued| matches!(queued.spec, AnalysisSpec::Pstb { .. }))
        .unwrap_or_else(|| panic!("the deck reader recovers the loop gain: {queue:?}"));
    let AnalysisSpec::Pstb {
        probe_node,
        start_freq,
        stop_freq,
        points_per_decade,
        ..
    } = &queued.spec
    else {
        unreachable!("found by its variant above");
    };
    assert!(probe_node.eq_ignore_ascii_case("LPRB"), "{probe_node}");
    assert_eq!((*start_freq, *stop_freq), (10.0, 1.0e6));
    assert_eq!(*points_per_decade, 5);
    assert!(
        queued.analysis_line.starts_with(".pstb "),
        "{}",
        queued.analysis_line
    );
}

/// Every `.PXF` control the form holds reaches the engine's own card, valued
/// as it was authored.
///
/// The fourth setting the parse walk cannot see. `PxfConfig` had no input
/// sideband to write, and the run configuration pinned it to a literal `1`.
/// It showed up nowhere, because the emitter was asserted against its own
/// expected string — the exact blind spot this module was opened for, one
/// layer further in: a string assertion cannot see a key that was never
/// written.
///
/// So the assertion is not a string. Every field is set away from its default,
/// the directive is written by the surface that writes it, the deck is read by
/// the engine's real parser, and the values are recovered from the
/// `AnalysisCommand` the engine will actually run — then again from the
/// manual-deck reader a hand-written deck goes through, because the two are
/// separate routes to the same run and only one of them existed before today.
#[test]
fn the_periodic_transfer_controls_reach_the_engines_own_card() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_core::netlist::{AnalysisCommand, FreqVariation, PeriodicSourceSelector};

    let mut pxf_draft = fixture_draft(AnalysisKind::Pxf);
    let AnalysisDraft::Pxf(pxf) = &mut pxf_draft else {
        panic!("the PXF kind carries a PXF draft");
    };
    pxf.initialized = true;
    pxf.sweep_type_idx = 2; // Linear.
    pxf.num_points = "7".to_owned();
    pxf.start_freq = "2k".to_owned();
    pxf.stop_freq = "20Meg".to_owned();
    pxf.output_node = "n_out".to_owned();
    // `FIXTURE_DECK` carries `mid`, so the differential probe names two nodes
    // the circuit actually has.
    pxf.output_ref = "mid".to_owned();
    pxf.output_sideband = "-2".to_owned();
    pxf.input_source = "VSRC".to_owned();
    // Sideband zero on the input: the baseband drive of a down-conversion path,
    // which the run configuration must not overwrite with 1.
    pxf.input_sideband = "0".to_owned();
    pxf.max_sideband = "3".to_owned();

    let controller = SimulationController::new();
    let pxf_state = engine_facing_state();
    let pxf_directive = controller
        .analysis_draft_directive(&pxf_state.model, &pxf_draft)
        .expect("a PXF draft emits a card");
    // A dependent card, so the deck carries the `.PSS` it binds to, written
    // by the same emitter rather than spelled here.
    let pss_draft = fixture_draft(AnalysisKind::Pss);
    let pss_directive = controller
        .analysis_draft_directive(&engine_facing_state().model, &pss_draft)
        .expect("a PSS draft emits a card");

    let deck = format!("{FIXTURE_DECK}{pss_directive}\n{pxf_directive}\n.end\n");
    let netlist = rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the engine must read the deck back: {error}\n{deck}"));

    let pxf_card = netlist
        .analyses
        .iter()
        .find_map(|command| match command {
            AnalysisCommand::Pxf(card) => Some(card),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the deck carries one .PXF card: {:?}", netlist.analyses));
    assert_eq!(pxf_card.sweep.variation, FreqVariation::Lin);
    assert_eq!(pxf_card.sweep.points, 7);
    assert_eq!(pxf_card.sweep.start_freq, 2.0e3);
    assert_eq!(pxf_card.sweep.stop_freq, 20.0e6);
    assert_eq!(pxf_card.input_source, "VSRC");
    assert_eq!(
        pxf_card.input_sideband, 0,
        "the input end of the transfer is the card's, not a constant the \
         run-configuration builder supplies"
    );
    assert_eq!(pxf_card.output_node, "N_OUT");
    assert_eq!(pxf_card.output_ref.as_deref(), Some("MID"));
    assert_eq!(pxf_card.output_sideband, -2);
    assert_eq!(pxf_card.max_sideband, 3);
    // The two keys the form deliberately does not write, at the card's own
    // defaults. If the form ever grows controls for them, this is where the
    // omission stops being silent.
    assert_eq!(pxf_card.reltol, 1.0e-3);
    assert_eq!(pxf_card.abstol, 1.0e-12);
    assert_eq!(pxf_card.source, PeriodicSourceSelector::Preceding);

    // The same deck through the Studio's own reader, which is the route a
    // hand-written deck takes and the one that builds the typed run.
    let queue = super::manual_deck::build_manual_deck_queue(
        pxf_state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
    let pxf_run = queue
        .iter()
        .find_map(|queued| queued.spec_options.pxf.as_ref())
        .expect("the deck reader recovers the PXF configuration");
    assert_eq!(pxf_run.input_sideband, 0);
    assert_eq!(pxf_run.output_sideband, -2);
    assert_eq!(pxf_run.max_sideband, 3);
    assert_eq!(pxf_run.points_per_unit, 7);
    assert_eq!(pxf_run.output_ref.as_deref(), Some("mid"));
}

/// A periodic small-signal card names the carrier it linearizes around, and
/// the engine reads that name back as the same carrier.
///
/// `FROM=` was the last keyword of this family no form could author. The
/// engine's three cards all carry it, the plan binds a card that states it to
/// the family it names, and the Studio wrote none of them — so every generated
/// deck said "whichever periodic solve comes first", whatever the session had
/// selected, and a deck with both a `.PSS` and an `.HB` in it meant something
/// the studio had no way to state.
///
/// Asserted against the `AnalysisCommand` the engine builds rather than
/// against the emitted string, because `from=pss` is a well-formed card
/// whatever the parser does with the keyword, and then through the Studio's own
/// deck reader, which is the route a hand-written deck takes.
#[test]
fn a_periodic_small_signal_card_names_the_carrier_it_linearizes_around() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_core::netlist::{AnalysisCommand, PeriodicSourceSelector};

    // The one position the Studio runs that is not the card's absent key.
    let pss_carrier = rspice_simulation_contract::periodic_carrier::PeriodicCarrier::Pss.index();

    let mut pac_draft = fixture_draft(AnalysisKind::Pac);
    let AnalysisDraft::Pac(pac) = &mut pac_draft else {
        panic!("the PAC kind carries a PAC draft");
    };
    pac.initialized = true;
    pac.carrier_idx = pss_carrier;

    let mut pxf_draft = fixture_draft(AnalysisKind::Pxf);
    let AnalysisDraft::Pxf(pxf) = &mut pxf_draft else {
        panic!("the PXF kind carries a PXF draft");
    };
    pxf.initialized = true;
    pxf.carrier_idx = pss_carrier;

    let mut pnoise_draft = fixture_draft(AnalysisKind::Pnoise);
    let AnalysisDraft::Pnoise(pnoise) = &mut pnoise_draft else {
        panic!("the PNoise kind carries a PNoise draft");
    };
    pnoise.initialized = true;
    pnoise.noise_ref_idx = 0; // Output-referred; the input source stays unnamed.
    pnoise.carrier_idx = pss_carrier;

    // A dependent card binds to the deck's one `.PSS`, so the seed is written
    // by the same emitter rather than spelled here.
    let pss_draft = fixture_draft(AnalysisKind::Pss);

    let controller = SimulationController::new();
    let pac_state = engine_facing_state();
    let mut deck = FIXTURE_DECK.to_owned();
    for draft in [&pss_draft, &pac_draft, &pxf_draft, &pnoise_draft] {
        let directive = controller
            .analysis_draft_directive(&engine_facing_state().model, draft)
            .unwrap_or_else(|error| panic!("the draft emits a card: {error}"));
        deck.push_str(&directive);
        deck.push('\n');
    }
    deck.push_str(".end\n");

    let netlist = rspice_core::netlist::parse_netlist(&deck)
        .unwrap_or_else(|error| panic!("the engine must read the deck back: {error}\n{deck}"));
    let mut named = 0usize;
    for command in &netlist.analyses {
        let (card, source) = match command {
            AnalysisCommand::Pac(card) => (".PAC", card.source),
            AnalysisCommand::Pxf(card) => (".PXF", card.source),
            AnalysisCommand::Pnoise(card) => (".PNOISE", card.source),
            _ => continue,
        };
        assert_eq!(
            source,
            PeriodicSourceSelector::Pss,
            "{card} named the periodic steady state and the engine read {source:?}"
        );
        named += 1;
    }
    assert_eq!(named, 3, "the deck carries one card of each of the three");

    // The same deck through the Studio's own reader: a named `.PSS` carrier is
    // the binding this pipeline already makes, so the deck queues.
    let queue = super::manual_deck::build_manual_deck_queue(
        pac_state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
    assert!(queue.iter().any(|queued| queued.spec_options.pac.is_some()));
}

/// Every shooting control the form holds reaches the engine's own card field.
///
/// The card is written from a draft with nothing at its default, parsed by the
/// *core* netlist parser, and compared field by field against the `PssCard`
/// the engine builds from it. That is the half a string assertion cannot give:
/// `.pss … damping=0.75` is a well-formed card whatever the engine does with
/// the keyword, and the studio hardcoded a Newton limit of 100 for as long as
/// the form had no field for one.
#[test]
fn the_pss_directive_carries_every_shooting_control_it_was_given() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_core::netlist::{AnalysisCommand, Netlist};
    use rspice_simulation_contract::options::IntegrationMethod;

    let mut draft = fixture_draft(AnalysisKind::Pss);
    let AnalysisDraft::Pss(pss) = &mut draft else {
        panic!("the PSS kind carries a PSS draft");
    };
    pss.initialized = true;
    pss.tone_sources = "VSRC".to_owned();
    pss.fund_freq = "2.5Meg".to_owned();
    pss.tstab_periods = "7".to_owned();
    pss.points_per_period = "1024".to_owned();
    pss.tolerance = "1e-8".to_owned();
    pss.num_harmonics = "15".to_owned();
    pss.tstab = "3n".to_owned();
    pss.max_iterations = "250".to_owned();
    pss.abstol = "1e-15".to_owned();
    pss.damping = "0.75".to_owned();
    pss.max_period_change = "0.25".to_owned();
    pss.integration_method_idx = 1 + IntegrationMethod::all()
        .iter()
        .position(|method| *method == IntegrationMethod::Gear2)
        .expect("Gear-2 is an offered method");

    let state = engine_facing_state();
    let directive = SimulationController::new()
        .analysis_draft_directive(&state.model, &draft)
        .expect("a fully configured PSS draft emits a card");
    for keyword in [
        "fund=",
        "autonomous=",
        "tstabperiods=",
        "tstab=",
        "points=",
        "harms=",
        "tol=",
        "abstol=",
        "maxiter=",
        "damping=",
        "maxperiodchange=",
        "method=",
    ] {
        assert!(
            directive.contains(keyword),
            "the card drops {keyword}: {directive}"
        );
    }

    let deck = format!("{FIXTURE_DECK}{directive}\n.end\n");
    let netlist = Netlist::parse(&deck)
        .unwrap_or_else(|error| panic!("the engine reads `{directive}`: {error}"));
    let card = match netlist.analyses.into_iter().next() {
        Some(AnalysisCommand::Pss(card)) => *card,
        other => panic!("expected a .PSS card, got {other:?}"),
    };
    assert_eq!(card.fundamental_freq, 2.5e6);
    assert_eq!(card.tstab_periods, 7);
    assert_eq!(card.points_per_period, 1024);
    assert_eq!(card.num_harmonics, 15);
    assert_eq!(card.tolerance, 1.0e-8);
    assert_eq!(card.tstab, 3.0e-9);
    assert_eq!(card.max_iterations, 250);
    assert_eq!(card.abstol, 1.0e-15);
    assert_eq!(card.damping_factor, 0.75);
    assert_eq!(card.max_period_change, 0.25);
    assert_eq!(
        card.integration_method,
        Some(rspice_core::numerics::integration::IntegrationMethod::Gear2)
    );
    assert!(!card.auto_period, "this draft is driven");
    // The configuration the card converts to is what the solver takes, so the
    // assertions end there rather than at the card.
    let config = rspice_core::analysis::PssConfig::from(&card);
    // The engine's own resolution of the two stabilization fields: a positive
    // time is the window, and the cycle count is what a zero defers to.
    assert_eq!(config.effective_tstab(), 3.0e-9);
    assert!(
        config.validate().is_ok(),
        "the card the studio wrote must configure the solver it reaches: {:?}",
        config.validate()
    );
}

/// An autonomous PSS reaches the deck as autonomous, and reads back that way.
///
/// The second setting the parse walk cannot see. `parse_netlist` accepting a
/// `.pss` line proves the card is well formed and nothing more — the engine's
/// `PssCard` is not the studio's typed request, and the reader that turns the
/// line back into one is the studio's own `controller::manual_deck`, which is
/// what a hand-written deck goes through. That is where a dropped
/// `autonomous=` or a lost oscillator node would show up: an oscillator solved
/// as a driven circuit converges on the trivial answer and reports it
/// confidently.
///
/// So the round trip is closed against that reader. Driven is asserted beside
/// autonomous because a flag that is always true reads the same as one that is
/// carried.
#[test]
fn an_autonomous_pss_round_trips_through_the_deck_reader_as_autonomous() {
    use crate::simulation::plan::AnalysisDraft;

    let read_back = |osc_mode: bool| -> AnalysisSpec {
        let mut draft = fixture_draft(AnalysisKind::Pss);
        let AnalysisDraft::Pss(pss) = &mut draft else {
            panic!("the PSS kind carries a PSS draft");
        };
        pss.initialized = true;
        pss.osc_mode = osc_mode;
        // An autonomous run finds its own period and the editor refuses a tone
        // beside it, so the two modes are configured as the form allows them:
        // a node to watch, or a source to be driven by. `FIXTURE_DECK` places
        // `VSRC`, so the driven tone is a name the deck actually carries.
        if osc_mode {
            pss.osc_node = "n_out".to_owned();
            pss.tone_sources = String::new();
        } else {
            pss.osc_node = String::new();
            pss.tone_sources = "VSRC".to_owned();
        }
        let state = engine_facing_state();
        let directive = SimulationController::new()
            .analysis_draft_directive(&state.model, &draft)
            .expect("a PSS draft emits a card");
        assert_eq!(
            directive.contains("autonomous=yes"),
            osc_mode,
            "the card must state the mode it was configured in: {directive}"
        );

        let deck = format!("{FIXTURE_DECK}{directive}\n.end\n");
        let queue = super::manual_deck::build_manual_deck_queue(
            state.model.sim_setup.reference_pvt.temperature_celsius,
            &deck,
        )
        .unwrap_or_else(|errors| panic!("the deck reader refused: {}", errors.join("; ")));
        queue
            .into_iter()
            .map(|queued| queued.spec)
            .find(|spec| matches!(spec, AnalysisSpec::Pss { .. }))
            .expect("the deck reader recovers the PSS")
    };

    let AnalysisSpec::Pss {
        oscillator_mode,
        oscillator_node,
        tone_sources,
        max_iterations,
        abstol,
        damping,
        max_period_change,
        tstab,
        ..
    } = read_back(true)
    else {
        unreachable!("filtered to the PSS spec");
    };
    // The controls the draft left at their defaults come back as those
    // defaults rather than as the reader's own idea of them, which is the
    // property that makes the two default tables one table.
    assert_eq!(max_iterations, 100);
    assert_eq!(abstol, 1.0e-12);
    assert_eq!(damping, 1.0);
    assert_eq!(max_period_change, 0.1);
    assert_eq!(tstab, 0.0);
    assert!(
        oscillator_mode,
        "an autonomous PSS that reads back as driven would solve the trivial answer"
    );
    assert_eq!(oscillator_node.as_deref(), Some("n_out"));
    assert!(
        tone_sources.is_empty(),
        "an autonomous run has no driven tone: {tone_sources:?}"
    );

    let AnalysisSpec::Pss {
        oscillator_mode,
        oscillator_node,
        tone_sources,
        ..
    } = read_back(false)
    else {
        unreachable!("filtered to the PSS spec");
    };
    assert!(!oscillator_mode);
    assert_eq!(oscillator_node, None);
    assert_eq!(tone_sources, vec!["VSRC".to_owned()]);
}

/// The filter and the band the sensitivity form writes are the ones the
/// engine reads back off the card.
///
/// The card is the contract between the Studio and `rspice run`: a filter the
/// parser tokenizes differently, or a band it grades differently, would make
/// one deck two analyses. So this asserts against the parsed card rather than
/// against the emitted string.
#[test]
fn a_swept_sensitivity_card_carries_its_sweep() {
    use crate::simulation::plan::AnalysisDraft;
    use rspice_core::netlist::{AnalysisCommand, FreqVariation, parse_netlist};

    let card_of = |edit: &dyn Fn(&mut rspice_simulation_contract::sens_draft::SensDialogState)| {
        let mut draft = fixture_draft(AnalysisKind::Sensitivity);
        let AnalysisDraft::Sensitivity(sens) = &mut draft else {
            panic!("the sensitivity kind carries a sensitivity draft");
        };
        edit(sens);
        let state = engine_facing_state();
        let directive = SimulationController::new()
            .analysis_draft_directive(&state.model, &draft)
            .expect("a sensitivity draft emits a card");
        let deck = format!("{FIXTURE_DECK}{directive}\n.end\n");
        let netlist = parse_netlist(&deck)
            .unwrap_or_else(|error| panic!("the .SENS directive must parse: {error}\n{deck}"));
        let [
            AnalysisCommand::Sensitivity {
                filters, ac_sweep, ..
            },
        ] = netlist.analyses.as_slice()
        else {
            panic!(
                "a sensitivity plan writes exactly one .SENS card: {:?}",
                netlist.analyses
            );
        };
        (filters.clone(), *ac_sweep)
    };

    // A new analysis asks the engine's own default question and says so by
    // saying nothing: no filter tokens, no AC clause.
    let (filters, sweep) = card_of(&|_| {});
    assert!(filters.is_empty(), "{filters:?}");
    assert!(sweep.is_none());

    let (filters, _) = card_of(&|sens| sens.filter = "r1, param:gain".to_owned());
    assert_eq!(filters, ["R1".to_owned(), "PARAM:GAIN".to_owned()]);

    // One frequency is still the degenerate decade sweep it always was.
    let (_, sweep) = card_of(&|sens| {
        sens.sens_type_idx = 1;
        sens.ac_freq = "1Meg".to_owned();
    });
    let sweep = sweep.expect("an AC card carries a sweep clause");
    assert_eq!(sweep.variation, FreqVariation::Dec);
    assert_eq!(sweep.points, 1);
    assert_eq!(sweep.start_freq, 1.0e6);
    assert_eq!(sweep.stop_freq, 1.0e6);

    let (_, sweep) = card_of(&|sens| {
        sens.sens_type_idx = 1;
        sens.ac_freq = "10".to_owned();
        sens.ac_stop = "1Meg".to_owned();
        sens.ac_points = "7".to_owned();
        sens.ac_sweep_idx = 2;
    });
    let sweep = sweep.expect("a swept AC card carries its band");
    assert_eq!(sweep.variation, FreqVariation::Lin);
    assert_eq!(sweep.points, 7);
    assert_eq!(sweep.start_freq, 10.0);
    assert_eq!(sweep.stop_freq, 1.0e6);
}

#[test]
fn qpss_card_studio_and_manual_deck_resolve_the_same_complete_configuration() {
    use crate::simulation::plan::{AnalysisDraft, QpssDraft};
    let draft = AnalysisDraft::Qpss(QpssDraft {
        tones: "1k, 1414.213562373095".into(),
        harmonics: "1, 2".into(),
        max_iterations: "73".into(),
        relative_tolerance: "2e-8".into(),
        current_absolute_tolerance: "3e-13".into(),
        voltage_absolute_tolerance: "4e-10".into(),
        max_backtracks: "8".into(),
        max_mixing_order: "2".into(),
        collocation_points: "8, 16".into(),
        source_tones: "vDrive=2; vDrive=1; iDrive=2".into(),
        linear_method: rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod::Krylov,
        krylov_restart: "16".into(),
        krylov_cycles: "12".into(),
        linear_tolerance: "2e-11".into(),
        dc_initialization: true,
        ..Default::default()
    });
    let state = engine_facing_state();
    let controller = SimulationController::new();
    let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
        &analysis_inputs(&state.model),
        &draft,
    )
    .unwrap();
    let expected = spec.driven_qpss_config().unwrap();
    let directive = controller
        .analysis_draft_directive(&state.model, &draft)
        .unwrap();
    let deck = format!(
        "QPSS integration\nVDRIVE in 0 AC .1\nR1 in out 1k\nR2 out 0 1k\nIDRIVE 0 out AC 1u\n{directive}\n.end\n"
    );
    let queue = super::manual_deck::build_manual_deck_queue(
        state.model.sim_setup.reference_pvt.temperature_celsius,
        &deck,
    )
    .unwrap();
    assert_eq!(queue.len(), 2, "QPSS also needs an operating-point seed");
    assert_eq!(queue[0].spec.driven_qpss_config().unwrap(), expected);
    assert_eq!(queue[0].analysis_line, directive);
    assert!(matches!(
        queue[1].spec,
        AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. }
    ));
    assert_eq!(queue[1].analysis_line, ".op (implicit QPSS seed)");
}
