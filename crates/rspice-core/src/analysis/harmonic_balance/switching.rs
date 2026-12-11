//! What harmonic balance says about a switch that changes state within the
//! period.
//!
//! Harmonic balance evaluates the circuit only at its collocation samples,
//! so an ideal switch can change state only at one of them: the duty cycle
//! it makes snaps to the grid, and every waveform it drives is wrong by up
//! to the input over the sample count. A switch whose resistance depends on
//! the state it was in before (hysteresis, an Xyce ON/OFF curve) has a law
//! harmonic balance cannot evolve at all. Shooting finds every switching
//! instant, so, as Spectre answers a hard-switched circuit with PSS rather
//! than HB, the refusal names `.PSS` with the line to write.

use crate::Value;

/// Why switches that change state within the period stop harmonic balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwitchingReason {
    /// Ideal switches, whose state can change only at one of
    /// `sample_points` samples.
    Sampled { sample_points: usize },
    /// Switches whose resistance depends on their past, which changed it.
    Remembered,
    /// Switches whose resistance depends on their past, and whose course
    /// over the period could not be found.
    Unfollowed,
}

/// The sentence that refuses `switches` for `reason`, and the line to write
/// instead: `.PSS FUND=` at the first of `tones` tones, with `HARMS=` when
/// the deck wrote `harmonics`; a transient analysis when several tones
/// drive the circuit, which one shooting period cannot hold.
pub(crate) fn switching_refusal(
    switches: &[String],
    reason: SwitchingReason,
    fundamental_hz: Value,
    tones: usize,
    harmonics: Option<usize>,
) -> (String, String) {
    let one = switches.len() == 1;
    let names = switch_list(switches);
    let cause = match reason {
        SwitchingReason::Sampled { sample_points } => {
            let (turns, cycle, drives) = if one {
                ("turns", "the duty cycle", "the switch drives")
            } else {
                ("turn", "the duty cycles", "the switches drive")
            };
            format!(
                "{names} {turns} on and off within each period, but harmonic balance evaluates \
                 the circuit at only {sample_points} points in each period and can change a \
                 switch's state only at one of them, so {cycle} and every waveform {drives} \
                 would be wrong"
            )
        }
        SwitchingReason::Remembered => {
            let (changes, depends) = if one {
                (
                    "changes",
                    "its resistance depends on the state it was in before",
                )
            } else {
                (
                    "change",
                    "the resistance of each depends on the state it was in before",
                )
            };
            format!(
                "{names} {changes} state within each period, and {depends}, which harmonic \
                 balance cannot represent"
            )
        }
        SwitchingReason::Unfollowed => {
            let (whose, keeps) = if one {
                ("the resistance of", "it keeps")
            } else {
                ("the resistance of each of", "they keep")
            };
            format!(
                "{whose} {names} depends on the state it was in before, and the one-period \
                 transient run that would show whether {keeps} one state did not finish"
            )
        }
    };
    let instead = if matches!(reason, SwitchingReason::Sampled { .. }) {
        "finds each switching instant exactly"
    } else {
        "follows each change of state exactly"
    };
    let card = instead_card(fundamental_hz, tones, harmonics);
    let sentence = if tones > 1 {
        format!(
            "Harmonic balance cannot solve this circuit: {cause}. Run a transient analysis \
             (.TRAN) instead: it {instead}."
        )
    } else {
        format!(
            "Harmonic balance cannot solve this circuit: {cause}. Use {card} instead: shooting \
             {instead}."
        )
    };
    (sentence, card)
}

/// The line to write instead of `.HB` for a switched circuit: `.PSS FUND=`
/// at the first of `tones` tones, with `HARMS=` when the deck wrote
/// `harmonics`, or `.TRAN` when several tones drive the circuit.
pub(crate) fn instead_card(
    fundamental_hz: Value,
    tones: usize,
    harmonics: Option<usize>,
) -> String {
    if tones > 1 {
        return ".TRAN".to_string();
    }
    let mut card = format!(".PSS FUND={}", spice_number(fundamental_hz));
    if let Some(harmonics) = harmonics {
        card.push_str(&format!(" HARMS={harmonics}"));
    }
    card
}

/// `switches` named in a sentence: "switch S1", "switches S1 and S2",
/// "switches S1, S2 and S3".
fn switch_list(switches: &[String]) -> String {
    match switches {
        [] => "a switch".to_string(),
        [only] => format!("switch {only}"),
        [rest @ .., last] => format!("switches {} and {last}", rest.join(", ")),
    }
}

/// `value` as a deck writes it: the largest SPICE scale suffix it reaches,
/// to six decimals with trailing zeros dropped (`100k`, `13.56Meg`).
fn spice_number(value: Value) -> String {
    const SCALES: [(Value, &str); 9] = [
        (1e12, "T"),
        (1e9, "G"),
        (1e6, "Meg"),
        (1e3, "k"),
        (1.0, ""),
        (1e-3, "m"),
        (1e-6, "u"),
        (1e-9, "n"),
        (1e-12, "p"),
    ];
    let (scale, suffix) = SCALES
        .into_iter()
        .find(|&(scale, _)| value.abs() >= scale)
        .unwrap_or((1.0, ""));
    let digits = format!("{:.6}", value / scale);
    let digits = digits.trim_end_matches('0').trim_end_matches('.');
    format!("{digits}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frequency_is_written_with_the_suffix_a_deck_would_use() {
        assert_eq!(spice_number(100e3), "100k");
        assert_eq!(spice_number(1e6), "1Meg");
        assert_eq!(spice_number(13.56e6), "13.56Meg");
        assert_eq!(spice_number(2.4e9), "2.4G");
        assert_eq!(spice_number(50.0), "50");
        assert_eq!(spice_number(0.5), "500m");
    }

    #[test]
    fn the_refusal_names_every_switch_and_the_card_to_write() {
        let switches = ["S1".to_string(), "S2".to_string(), "S3".to_string()];
        let (sentence, card) = switching_refusal(
            &switches,
            SwitchingReason::Sampled { sample_points: 33 },
            100e3,
            1,
            Some(50),
        );
        assert_eq!(card, ".PSS FUND=100k HARMS=50");
        assert!(sentence.contains("switches S1, S2 and S3 turn on and off"));
        assert!(sentence.contains("only 33 points"));
        assert!(sentence.ends_with(
            "Use .PSS FUND=100k HARMS=50 instead: shooting finds each switching instant exactly."
        ));
        let (sentence, card) =
            switching_refusal(&switches[..1], SwitchingReason::Remembered, 1e6, 2, None);
        assert_eq!(card, ".TRAN");
        assert!(sentence.contains("switch S1 changes state within each period"));
    }
}
