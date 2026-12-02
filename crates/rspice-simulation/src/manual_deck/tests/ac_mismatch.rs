//! What a hand-written `.ACMATCH` deck plans.
//!
//! As for `.DCMATCH`, a typed plan and a deck someone was handed must plan
//! the same AC mismatch analysis, or a deck exported from the Studio and
//! reopened is a different study under the same name.

use super::*;

/// A hand-written `.ACMATCH` card is read as an AC mismatch analysis: the
/// band as `.AC` reads it and the report as `.DCMATCH` reads it.
#[test]
fn a_manual_deck_with_an_acmatch_card_is_read_as_ac_mismatch() {
    let specs = specs_for(
        "ac mismatch deck\n\
             V1 in 0 DC 1 AC 1\n\
             R1 in out 10k\n\
             C1 out 0 1n\n\
             .ACMATCH OCT 4 1k 1meg OUT=V(out,in) MISMATCH=no PROCESS=yes CONTRIBUTORS=3 \
             THRESHOLD=0.25 SIGMA=6 MOMENT_RELTOL=2m MOMENT_MAX_POINTS=131072\n\
             .end\n",
    );
    let [
        AnalysisSpec::AcMismatch {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            moment_options,
            output_expression,
            sigma_multiplier,
            contributor_limit,
            include_process,
            include_mismatch,
            contribution_threshold,
        },
    ] = specs.as_slice()
    else {
        panic!("an .ACMATCH card plans one AC mismatch analysis: {specs:?}");
    };
    assert_eq!(*start_freq, 1.0e3);
    assert_eq!(*stop_freq, 1.0e6);
    assert_eq!(*points_per_unit, 4);
    assert_eq!(*sweep, FrequencySweep::Octave);
    // The parser canonicalizes the probe to upper case.
    assert_eq!(output_expression, "V(OUT,IN)");
    assert_eq!(*sigma_multiplier, 6.0);
    assert_eq!(*contributor_limit, 3);
    assert!(*include_process);
    assert!(!*include_mismatch);
    assert_eq!(*contribution_threshold, Some(0.25));
    assert_eq!(moment_options.relative_tolerance, 0.002);
    assert_eq!(moment_options.max_points, 131_072);
}

/// The card the Studio writes, read back by the deck reader, is the
/// specification it was written from, over every spacing.
#[test]
fn the_studio_acmatch_card_round_trips_through_the_manual_deck_reader() {
    let moments = rspice_core::netlist::StatisticalMomentOptions {
        relative_tolerance: 0.002,
        max_points: 131_072,
    };
    for (sweep, points, start, stop) in [
        (FrequencySweep::Decade, 10, 10.0, 1.0e9),
        (FrequencySweep::Octave, 3, 1.0e3, 64.0e3),
        (FrequencySweep::Linear, 21, 0.5e6, 2.5e6),
    ] {
        for probe in ["V(OUT,IN)", "V(OUT)", "I(V1)"] {
            for (threshold, moment_options) in [(None, Default::default()), (Some(0.25), moments)] {
                let authored = AnalysisSpec::AcMismatch {
                    start_freq: start,
                    stop_freq: stop,
                    points_per_unit: points,
                    sweep,
                    moment_options,
                    output_expression: probe.to_owned(),
                    sigma_multiplier: 3.0,
                    contributor_limit: 4,
                    include_process: false,
                    include_mismatch: true,
                    contribution_threshold: threshold,
                };
                let card = crate::analysis_preparation::build_ac_mismatch_command(&authored)
                    .expect("the plan writes its card");
                let specs = specs_for(&format!(
                    "round trip\n\
                         V1 in 0 DC 1 AC 1\n\
                         R1 in out 10k\n\
                         C1 out 0 1n\n\
                         {card}\n\
                         .end\n"
                ));
                assert_eq!(
                    specs.as_slice(),
                    &[authored],
                    "the card `{card}` read back as something else"
                );
            }
        }
    }
}
