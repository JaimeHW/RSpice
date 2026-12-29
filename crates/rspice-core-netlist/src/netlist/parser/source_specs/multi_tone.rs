//! `TONE(VA FREQ [PHASE])` groups after a `SIN(...)`: each adds a sinusoid to
//! the `SIN`, sharing its offset, delay and damping.

use super::*;
use crate::netlist::{MultiTone, SineTone};

/// The keyword of an added tone.
const TONE: &str = "TONE";

/// Whether the stream is at a `TONE(` group.
pub(super) fn at_added_tone(stream: &TokenStream) -> bool {
    matches!(&stream.peek().kind, TokenKind::Ident(keyword) if keyword.eq_ignore_ascii_case(TONE))
        && matches!(stream.peek_n(1).kind, TokenKind::LParen)
}

/// `sin` with every `TONE(...)` group written straight after it.
///
/// With none the `SIN` is returned unchanged. With any, the source is a
/// [`MultiTone`]: the `SIN` must then state its own frequency, and it may not
/// stop after `NCYCLES`, which counts the cycles of one frequency.
pub(super) fn with_added_tones(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    sin: SourceSpec,
) -> Result<SourceSpec, ParseError> {
    skip_commas(stream);
    if !at_added_tone(stream) {
        return Ok(sin);
    }
    let SourceSpec::Sin {
        offset,
        amplitude,
        frequency,
        delay,
        damping,
        phase,
        cycles,
        ..
    } = sin
    else {
        return Ok(sin);
    };
    let refuse = |message: String| ParseError::Syntax {
        line: line_num,
        message,
    };
    if frequency.is_nan() {
        return Err(refuse(
            "SIN needs its own FREQ when TONE adds tones to it".to_owned(),
        ));
    }
    if cycles.is_some() {
        return Err(refuse(
            "a SIN with added tones cannot stop after NCYCLES; remove NCYCLES".to_owned(),
        ));
    }
    let mut tones = vec![SineTone {
        amplitude,
        frequency,
        phase,
    }];
    while at_added_tone(stream) {
        stream.advance();
        stream.advance();
        let amplitude = source_optional_value(stream, line_num, params, TONE, "VA", true)?;
        let frequency = source_optional_value(stream, line_num, params, TONE, "FREQ", true)?;
        require_leading_source_values(
            line_num,
            TONE,
            &["VA", "FREQ"],
            leading_source_values(&[amplitude, frequency]),
        )?;
        let phase = source_value_or_default(stream, line_num, params, TONE, "PHASE", true, 0.0)?
            .to_radians();
        close_source_args(stream, line_num, TONE, true)?;
        tones.push(SineTone {
            amplitude: amplitude.unwrap_or_default(),
            frequency: frequency.unwrap_or_default(),
            phase,
        });
        skip_commas(stream);
    }
    MultiTone::new(offset, delay, damping, tones)
        .map(SourceSpec::MultiTone)
        .map_err(refuse)
}

/// The refusal for a `TONE` that does not follow a `SIN(...)` directly.
pub(super) fn misplaced_tone(line_num: usize) -> ParseError {
    ParseError::Syntax {
        line: line_num,
        message: "TONE adds a tone to the SIN before it; write it straight after SIN(...)"
            .to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(card: &str) -> Result<SourceSpec, String> {
        parse_source_spec_text(card, 1, &ParamContext::new()).map_err(|error| error.to_string())
    }

    fn multi_tone(card: &str) -> MultiTone {
        match parse(card).unwrap_or_else(|error| panic!("{card}: {error}")) {
            SourceSpec::MultiTone(source) => source,
            SourceSpec::DcAcTransient { transient, .. }
            | SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. } => match *transient {
                SourceSpec::MultiTone(source) => source,
                other => panic!("{card}: {other:?}"),
            },
            other => panic!("{card}: {other:?}"),
        }
    }

    #[test]
    fn each_tone_group_adds_a_sinusoid_to_the_sin_before_it() {
        let source = multi_tone("SIN(0.5 10m 1MEG 1u 2k 90) TONE(20m 1.2MEG 45) TONE(5m 1.5MEG)");
        assert_eq!(
            (source.offset, source.delay, source.damping),
            (0.5, 1e-6, 2e3)
        );
        let tones: Vec<_> = source
            .tones()
            .iter()
            .map(|tone| (tone.amplitude, tone.frequency, tone.phase.to_degrees()))
            .collect();
        let expected = [(10e-3, 1e6, 90.0), (20e-3, 1.2e6, 45.0), (5e-3, 1.5e6, 0.0)];
        assert_eq!(tones.len(), expected.len());
        for (tone, expected) in tones.iter().zip(expected) {
            assert!((tone.0 - expected.0).abs() < 1e-15, "{tone:?}");
            assert!((tone.1 - expected.1).abs() < 1e-6, "{tone:?}");
            assert!((tone.2 - expected.2).abs() < 1e-12, "{tone:?}");
        }
    }

    #[test]
    fn added_tones_keep_the_dc_and_ac_values_around_them() {
        let card = "DC 0.25 AC 1 SIN(0 0.1 1MEG) TONE(0.1 1.01MEG)";
        let SourceSpec::DcAcTransient {
            dc_value,
            ac_magnitude,
            ..
        } = parse(card).unwrap()
        else {
            panic!("{card}: not DC, AC and a waveform")
        };
        assert_eq!((dc_value, ac_magnitude), (0.25, 1.0));
        assert_eq!(multi_tone(card).tones().len(), 2);
        assert_eq!(
            multi_tone("SIN(0 0.1 1MEG), TONE(0.1, 2MEG) AC 1")
                .tones()
                .len(),
            2
        );
    }

    #[test]
    fn a_sin_without_tones_stays_a_sin() {
        assert!(matches!(
            parse("SIN(0 1 1MEG 0 0 30)").unwrap(),
            SourceSpec::Sin { .. }
        ));
    }

    #[test]
    fn a_tone_group_the_source_cannot_carry_is_refused() {
        for (card, refusal) in [
            (
                "SIN(0 1) TONE(1 2MEG)",
                "SIN needs its own FREQ when TONE adds tones to it",
            ),
            (
                "SIN(0 1 1MEG 0 0 0 3) TONE(1 2MEG)",
                "a SIN with added tones cannot stop after NCYCLES; remove NCYCLES",
            ),
            ("SIN(0 1 1MEG) TONE(1)", "TONE requires VA and FREQ"),
            (
                "SIN(0 1 1MEG) TONE(1 0)",
                "tone 2's frequency must be positive, not 0",
            ),
            ("SIN(0 1 1MEG) TONE(1 2MEG 0 4)", "TONE expected ')' before"),
            (
                "DC 1 TONE(1 1MEG)",
                "TONE adds a tone to the SIN before it; write it straight after SIN(...)",
            ),
            // A SIN without parentheses has no end before TONE.
            ("SIN 0 1 1MEG TONE(1 2MEG)", "found TONE"),
            (
                "PULSE(0 1 0 1n 1n 1u 2u) TONE(1 2MEG)",
                "TONE adds a tone to the SIN before it; write it straight after SIN(...)",
            ),
        ] {
            let error = parse(card).expect_err(card);
            assert!(error.contains(refusal), "{card}: {error}");
        }
    }
}
